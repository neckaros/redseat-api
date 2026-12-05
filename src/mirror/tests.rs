//! The mirror against a fake server holding small libraries in memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use serde_json::{Value, json};

use super::*;
use crate::client::{ClientOptions, RedseatClient};
use crate::cloud::ServerToken;
use crate::transport::{EventRequest, RawEvent, RawEventStream, Request, Response, Transport};
use crate::types::deleted::RsDeleted;
use crate::types::element_type::ElementType;
use crate::types::media::{FileType, RsSort, SqlOrder};
use crate::types::{book::Book, episode::Episode, movie::Movie, person::Person, serie::Serie};

#[derive(Default, Clone)]
pub(crate) struct FakeLibrary {
    pub(crate) info: Value,
    pub(crate) medias: Vec<Value>,
    tags: Vec<Value>,
    people: Vec<Value>,
    series: Vec<Value>,
    movies: Vec<Value>,
    episodes: Vec<Value>,
    books: Vec<Value>,
    deleted: Vec<RsDeleted>,
    thumbs: HashMap<String, Vec<u8>>,
}

#[derive(Default)]
struct FakeState {
    libraries: Vec<FakeLibrary>,
    requests: Vec<Request>,
    events: Option<tokio::sync::mpsc::UnboundedSender<crate::Result<RawEvent>>>,
}

/// A server with libraries in memory. Requests of the `gate` library wait while the
/// gate is held.
#[derive(Default)]
pub(crate) struct FakeServer {
    state: Mutex<FakeState>,
    pub(crate) gate: tokio::sync::Mutex<()>,
    pub(crate) gated: Mutex<Option<String>>,
    /// Requests of this path are answered at once but returned once the gate opens:
    /// an answer that is old when it arrives.
    late: Mutex<Option<String>>,
    /// The next requests of a library that fail (library, how many).
    failing: Mutex<Option<(String, usize)>>,
    /// `subscribe` never answers.
    hang_subscribe: std::sync::atomic::AtomicBool,
    /// Before answering a page after the first of this list path, removes these
    /// series positions (once): items deleted on the server between two pages.
    shift_series: Mutex<Option<Vec<usize>>>,
    subscriptions: std::sync::atomic::AtomicUsize,
    /// Media files served by ranges (`GET /libraries/<id>/medias/<media>`), by media
    /// id: the data part of an encrypted library's.
    pub(crate) files: Mutex<HashMap<String, Vec<u8>>>,
    /// The ranges of files asked, in order.
    pub(crate) ranges: Mutex<Vec<String>>,
    /// The next file requests that fail as a lost network would.
    pub(crate) failing_files: Mutex<usize>,
    /// File requests carrying this bearer token are refused with 401.
    pub(crate) rejected_token: Mutex<Option<String>>,
    /// File requests wait on `gate` while this is true.
    pub(crate) gate_files: std::sync::atomic::AtomicBool,
    /// Answers the requests it knows (`Some`) before the libraries do: the plugins'
    /// routes a test needs. They wait on `gate` like their library's.
    pub(crate) plugins: Mutex<Option<PluginRoutes>>,
    /// The events of each search stream (`/searchstream`), sent as `results` events.
    pub(crate) search_events: Mutex<Vec<Value>>,
    /// Search streams stay open after their events, until [`Self::end_searches`].
    pub(crate) hold_searches: std::sync::atomic::AtomicBool,
    searches: Mutex<Vec<tokio::sync::mpsc::UnboundedSender<crate::Result<RawEvent>>>>,
}

/// See [`FakeServer::plugins`].
pub(crate) type PluginRoutes =
    Arc<dyn Fn(&Request) -> Option<crate::Result<Response>> + Send + Sync>;

fn param<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request
        .query
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

fn modified(value: &Value) -> i64 {
    value["modified"].as_i64().unwrap_or(0)
}

fn item_id(value: &Value) -> String {
    match value["id"].as_str() {
        Some(id) => id.to_owned(),
        // An episode.
        None => format!(
            "{}x{}x{}",
            value["serie"].as_str().unwrap_or_default(),
            value["season"],
            value["number"]
        ),
    }
}

/// `after`, `limit` and `offset` of a list, as the server applies them.
fn list(items: &[Value], request: &Request) -> Value {
    let after = param(request, "after").and_then(|v| v.parse::<i64>().ok());
    let mut items: Vec<&Value> = items
        .iter()
        .filter(|item| after.is_none_or(|after| modified(item) > after))
        .collect();
    items.sort_by_key(|item| (modified(item), item_id(item)));
    let offset = param(request, "offset").map_or(0, |v| v.parse().unwrap());
    let limit = param(request, "limit").map_or(usize::MAX, |v| v.parse().unwrap());
    Value::Array(
        items
            .into_iter()
            .skip(offset)
            .take(limit)
            .cloned()
            .collect(),
    )
}

/// Medias by modified date with the server's page keys, as the sync asks them.
fn medias(items: &[Value], query: &MediaQuery) -> Vec<Value> {
    assert_eq!(query.sort, RsSort::Modified);
    let mut items: Vec<&Value> = items
        .iter()
        .filter(|m| query.after.is_none_or(|after| modified(m) > after))
        .filter(
            |m| match query.page_key.as_deref().and_then(|k| k.split_once('|')) {
                Some((value, id)) => {
                    let value: i64 = value.parse().unwrap();
                    modified(m) > value || (modified(m) == value && item_id(m).as_str() > id)
                }
                None => true,
            },
        )
        .collect();
    items.sort_by_key(|m| (modified(m), item_id(m)));
    if query.order == SqlOrder::DESC {
        items.reverse();
    }
    items
        .into_iter()
        .take(query.limit.unwrap_or(usize::MAX))
        .cloned()
        .collect()
}

fn json_response(value: Value) -> Response {
    Response {
        status: 200,
        headers: Vec::new(),
        body: value.to_string().into_bytes(),
    }
}

impl FakeServer {
    pub(crate) fn new(libraries: Vec<FakeLibrary>) -> Arc<Self> {
        Arc::new(FakeServer {
            state: Mutex::new(FakeState {
                libraries,
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    pub(crate) fn edit(&self, library: &str, f: impl FnOnce(&mut FakeLibrary)) {
        let mut state = self.state.lock().unwrap();
        let library = state
            .libraries
            .iter_mut()
            .find(|l| l.info["id"] == library)
            .unwrap();
        f(library);
    }

    pub(crate) fn requests(&self) -> Vec<Request> {
        self.state.lock().unwrap().requests.clone()
    }

    /// Sends a `results` event to the search streams held open.
    pub(crate) fn send_search(&self, event: Value) {
        for search in self.searches.lock().unwrap().iter() {
            let _ = search.send(Ok(RawEvent {
                event: "results".to_owned(),
                data: event.to_string(),
                ..Default::default()
            }));
        }
    }

    /// Ends the search streams held open.
    pub(crate) fn end_searches(&self) {
        self.searches.lock().unwrap().clear();
    }

    /// A search stream: [`Self::search_events`], then its end unless held.
    fn search(&self) -> RawEventStream {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        for event in self.search_events.lock().unwrap().iter() {
            let _ = sender.send(Ok(RawEvent {
                event: "results".to_owned(),
                data: event.to_string(),
                ..Default::default()
            }));
        }
        if self.hold_searches.load(std::sync::atomic::Ordering::SeqCst) {
            self.searches.lock().unwrap().push(sender);
        }
        Box::pin(futures_util::stream::unfold(
            receiver,
            |mut receiver| async move { receiver.recv().await.map(|item| (item, receiver)) },
        ))
    }

    fn clear_requests(&self) {
        self.state.lock().unwrap().requests.clear();
    }

    /// Sends a live event, wrapped like the server does.
    pub(crate) fn send_event(&self, name: &str, wrapper: &str, payload: Value) {
        let state = self.state.lock().unwrap();
        let sender = state.events.as_ref().expect("no event stream");
        sender
            .send(Ok(RawEvent {
                event: name.to_owned(),
                data: json!({ wrapper: payload }).to_string(),
                ..Default::default()
            }))
            .unwrap();
    }

    pub(crate) fn has_event_stream(&self) -> bool {
        self.state.lock().unwrap().events.is_some()
    }

    /// A range of a file of [`Self::files`], as the server answers it.
    fn serve_file(&self, request: &Request) -> Option<crate::Result<Response>> {
        let path: Vec<&str> = request.path.trim_start_matches('/').split('/').collect();
        let [_, _, "medias", id] = path[..] else {
            return None;
        };
        let failing = {
            let mut failing = self.failing_files.lock().unwrap();
            let fails = *failing > 0;
            *failing = failing.saturating_sub(1);
            fails
        };
        if failing {
            return Some(Err(crate::Error::Network {
                message: "connection lost".to_owned(),
                path: Some(request.path.clone()),
            }));
        }
        let files = self.files.lock().unwrap();
        let data = files.get(id)?;
        if let Some(rejected) = self.rejected_token.lock().unwrap().as_deref() {
            let bearer = request
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                .and_then(|(_, value)| value.strip_prefix("Bearer "));
            if bearer == Some(rejected) {
                return Some(Err(crate::Error::from_status(
                    401,
                    Some(&request.path),
                    b"",
                )));
            }
        }
        let total = data.len() as u64;
        let Some((_, range)) = request.headers.iter().find(|(name, _)| name == "Range") else {
            return Some(Ok(Response {
                status: 200,
                headers: Vec::new(),
                body: data.clone(),
            }));
        };
        self.ranges.lock().unwrap().push(range.clone());
        let range = range.trim_start_matches("bytes=");
        let (start, end) = match range.split_once('-').unwrap() {
            ("", count) => (total.saturating_sub(count.parse().unwrap()), total - 1),
            (start, "") => (start.parse().unwrap(), total - 1),
            (start, end) => (
                start.parse().unwrap(),
                end.parse::<u64>().unwrap().min(total - 1),
            ),
        };
        if start >= total {
            return Some(Err(crate::Error::from_status(
                416,
                Some(&request.path),
                b"",
            )));
        }
        Some(Ok(Response {
            status: 206,
            headers: vec![(
                "content-range".to_owned(),
                format!("bytes {start}-{end}/{total}"),
            )],
            body: data[start as usize..=end as usize].to_vec(),
        }))
    }

    /// Closes the event stream: the mirror reconnects.
    fn close_events(&self) {
        self.state.lock().unwrap().events = None;
    }

    fn answer(&self, request: &Request) -> crate::Result<Response> {
        let mut state = self.state.lock().unwrap();
        state.requests.push(request.clone());
        let path: Vec<&str> = request.path.trim_start_matches('/').split('/').collect();
        if path == ["libraries"] {
            let infos: Vec<Value> = state.libraries.iter().map(|l| l.info.clone()).collect();
            return Ok(json_response(Value::Array(infos)));
        }
        if path == ["users", "me", "hidelibrary"] || path == ["users", "me", "unhidelibrary"] {
            return Ok(json_response(serde_json::json!({"ok": true})));
        }
        let filter = || -> MediaQuery {
            param(request, "filter")
                .map_or_else(MediaQuery::default, |f| serde_json::from_str(f).unwrap())
        };
        let offset = param(request, "offset").map_or(0, |v| v.parse::<usize>().unwrap());
        if path[2..] == ["series"]
            && offset > 0
            && let Some(positions) = self.shift_series.lock().unwrap().take()
        {
            let library = state
                .libraries
                .iter_mut()
                .find(|l| l.info["id"] == path[1])
                .unwrap();
            library
                .series
                .sort_by_key(|item| (modified(item), item_id(item)));
            // As on the server, a deletion is also listed at `/deleted`.
            for at in positions.into_iter().rev() {
                let removed = library.series.remove(at);
                library.deleted.push(RsDeleted::new(
                    ElementType::Serie,
                    item_id(&removed),
                    1_000_000,
                ));
            }
        }
        // What the user watched: stored on the item, its `modified` left alone, as
        // the server keeps it per user.
        if request.method == crate::transport::Method::Post
            && matches!(path.last(), Some(&"watched") | Some(&"progress"))
        {
            let Some(crate::transport::Body::Json(body)) = &request.body else {
                panic!("no body in {request:?}");
            };
            let library = (state.libraries.iter_mut())
                .find(|l| l.info["id"] == path[1])
                .unwrap();
            let (items, id) = match &path[2..] {
                ["movies", id, _] => (&mut library.movies, (*id).to_owned()),
                ["series", serie, "seasons", season, "episodes", number, _] => {
                    (&mut library.episodes, format!("{serie}x{season}x{number}"))
                }
                other => panic!("unexpected request {other:?}"),
            };
            let item = items.iter_mut().find(|i| item_id(i) == id).unwrap();
            match *path.last().unwrap() {
                "watched" => {
                    let date = body["date"].as_i64().unwrap();
                    item["watched"] = if date > 0 { json!(date) } else { Value::Null };
                }
                _ => item["progress"] = body["progress"].clone(),
            }
            return Ok(Response {
                status: 200,
                headers: Vec::new(),
                body: Vec::new(),
            });
        }
        let library = state
            .libraries
            .iter()
            .find(|l| l.info["id"] == path[1])
            .ok_or_else(|| crate::Error::from_status(404, Some(&request.path), b""))?;
        let value = match &path[2..] {
            ["tags"] => list(&library.tags, request),
            ["people"] => list(&library.people, request),
            ["series"] => list(&library.series, request),
            ["movies"] => list(&library.movies, request),
            ["series", "episodes"] => list(&library.episodes, request),
            ["books"] => list(&library.books, request),
            ["deleted"] => {
                let after = param(request, "after").and_then(|v| v.parse::<i64>().ok());
                let values: Vec<Value> = library
                    .deleted
                    .iter()
                    .filter(|d| after.is_none_or(|after| d.date > after))
                    .map(|d| serde_json::to_value(d).unwrap())
                    .collect();
                let offset = param(request, "offset").map_or(0, |v| v.parse().unwrap());
                let limit = param(request, "limit").map_or(usize::MAX, |v| v.parse().unwrap());
                Value::Array(values.into_iter().skip(offset).take(limit).collect())
            }
            ["medias"] => Value::Array(medias(&library.medias, &filter())),
            ["medias", "count"] => {
                let query = MediaQuery {
                    limit: None,
                    ..filter()
                };
                json!({"count": medias(&library.medias, &query).len()})
            }
            [
                kind @ ("medias" | "people" | "series" | "movies"),
                id,
                "image",
            ]
            | [kind @ "series", id, "seasons", _, "episodes", _, "image"] => {
                // A portrait or a poster is in `thumbs` as `person.<id>` or `serie.<id>`,
                // a movie's image as `movie.<id>.<type>`, an episode's still as
                // `episode.<serie>.<season>.<number>`.
                let key = match (*kind, &path[2..]) {
                    ("series", [_, _, "seasons", season, _, number, _]) => {
                        format!("episode.{id}.{season}.{number}")
                    }
                    ("people", _) => format!("person.{id}"),
                    ("series", _) => format!("serie.{id}"),
                    ("movies", _) => {
                        format!("movie.{id}.{}", param(request, "type").unwrap_or(""))
                    }
                    _ => (*id).to_owned(),
                };
                let data = library
                    .thumbs
                    .get(&key)
                    .cloned()
                    .ok_or_else(|| crate::Error::from_status(404, Some(&request.path), b""))?;
                return Ok(Response {
                    status: 200,
                    headers: Vec::new(),
                    body: data,
                });
            }
            other => panic!("unexpected request {other:?}"),
        };
        Ok(json_response(value))
    }
}

#[async_trait::async_trait]
impl Transport for FakeServer {
    /// Files and thumbnails have URLs, as over HTTP.
    fn http_base_url(&self) -> Option<String> {
        Some("http://fake.test".into())
    }

    async fn request(&self, request: Request) -> crate::Result<Response> {
        {
            let mut failing = self.failing.lock().unwrap();
            let library = request.path.split('/').nth(2);
            if let Some((id, left)) = failing.as_mut()
                && Some(id.as_str()) == library
                && *left > 0
            {
                *left -= 1;
                return Err(crate::Error::from_status(503, Some(&request.path), b""));
            }
        }
        let late = self.late.lock().unwrap().clone();
        if late.as_deref() == Some(request.path.as_str()) {
            let answer = self.answer(&request);
            let _open = self.gate.lock().await;
            return answer;
        }
        if self.gate_files.load(std::sync::atomic::Ordering::SeqCst)
            && request.path.contains("/medias/")
        {
            let _open = self.gate.lock().await;
        }
        if let Some(response) = self.serve_file(&request) {
            return response;
        }
        let gated = self.gated.lock().unwrap().clone();
        let library = request.path.split('/').nth(2).map(str::to_owned);
        if gated.is_some() && gated == library {
            let _open = self.gate.lock().await;
        }
        let plugins = self.plugins.lock().unwrap().clone();
        if let Some(answer) = plugins.and_then(|routes| routes(&request)) {
            self.state.lock().unwrap().requests.push(request);
            return answer;
        }
        self.answer(&request)
    }

    async fn subscribe(&self, request: EventRequest) -> crate::Result<RawEventStream> {
        if request.path.ends_with("/searchstream") {
            return Ok(self.search());
        }
        self.subscriptions
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self
            .hang_subscribe
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            std::future::pending::<()>().await;
        }
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        self.state.lock().unwrap().events = Some(sender);
        Ok(Box::pin(futures_util::stream::unfold(
            receiver,
            |mut receiver| async move { receiver.recv().await.map(|item| (item, receiver)) },
        )))
    }
}

pub(crate) fn server_api(fake: Arc<FakeServer>) -> ServerApi {
    let client = RedseatClient::new(ClientOptions::new(fake));
    client.set_token(ServerToken {
        token: "t".into(),
        expires: i64::MAX,
    });
    ServerApi::new(client)
}

pub(crate) fn library_info(id: &str, crypt: bool) -> Value {
    json!({"id": id, "name": format!("Library {id}"), "type": "photos", "crypt": crypt,
        "roles": ["admin"], "passwordProtected": false})
}

pub(crate) fn media(id: &str, modified: i64, relations: Value) -> Value {
    json!({"id": id, "name": format!("{id}.jpg"), "type": "photo", "mimetype": "image/jpeg",
        "added": modified, "created": modified, "modified": modified, "thumbsize": 10,
        "relations": relations})
}

fn tag(id: &str, parent: Option<&str>, modified: i64) -> Value {
    json!({"id": id, "name": id, "parent": parent, "alt": null, "modified": modified,
        "added": modified, "generated": false, "path": format!("/{id}")})
}

fn to_value(value: impl serde::Serialize) -> Value {
    serde_json::to_value(value).unwrap()
}

fn serie(id: &str, name: &str, modified: u64) -> Value {
    to_value(Serie {
        id: id.into(),
        name: name.into(),
        modified,
        ..Default::default()
    })
}

fn with_relations(mut item: Value, relations: Value) -> Value {
    item["relations"] = relations;
    item
}

/// A library with a bit of everything.
pub(crate) fn sample_library(id: &str) -> FakeLibrary {
    FakeLibrary {
        info: library_info(id, false),
        medias: vec![
            media(
                "m1",
                100,
                json!({"tags": [{"id": "animals"}], "people": [{"id": "alice"}]}),
            ),
            media("m2", 200, json!({"tags": [{"id": "cats", "conf": 40}]})),
            media(
                "m3",
                300,
                json!({"series": [{"id": "show", "season": 1, "episode": 2}], "movies": ["film"]}),
            ),
        ],
        tags: vec![tag("animals", None, 10), tag("cats", Some("animals"), 20)],
        people: vec![to_value(Person {
            id: "alice".into(),
            name: "Alice".into(),
            modified: 10,
            ..Default::default()
        })],
        series: vec![with_relations(
            serie("show", "Show", 10),
            json!({"tags": [{"id": "animals"}]}),
        )],
        movies: vec![to_value(Movie {
            id: "film".into(),
            name: "Film".into(),
            modified: 10,
            ..Default::default()
        })],
        episodes: vec![to_value(Episode {
            serie: "show".into(),
            season: 1,
            number: 2,
            name: Some("Two".into()),
            modified: 10,
            ..Default::default()
        })],
        books: vec![to_value(Book {
            id: "book".into(),
            name: "Book".into(),
            modified: 10,
            ..Default::default()
        })],
        deleted: Vec::new(),
        thumbs: (1..=3)
            .map(|i| (format!("m{i}"), vec![i as u8; 10]))
            .collect(),
    }
}

struct Setup {
    _dir: TempDir,
    path: PathBuf,
    fake: Arc<FakeServer>,
    mirror: Mirror,
}

/// A folder removed at the end of the test.
pub(crate) struct TempDir(pub(crate) PathBuf);

impl TempDir {
    pub(crate) fn new() -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "redseat-mirror-test-{}-{n}-{}",
            std::process::id(),
            crate::client::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn setup(libraries: Vec<FakeLibrary>, options: impl FnOnce(&mut MirrorOptions)) -> Setup {
    let dir = TempDir::new();
    let path = dir.0.join("server").join("mirror.db");
    let mut mirror_options = MirrorOptions::new(&path);
    options(&mut mirror_options);
    let mirror = Mirror::open(mirror_options).await.unwrap();
    Setup {
        _dir: dir,
        path,
        fake: FakeServer::new(libraries),
        mirror,
    }
}

/// Waits until `check` holds, for at most 10 seconds.
pub(crate) async fn until(what: &str, mut check: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !check().await {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn synced_at(mirror: &Mirror, library: &str) -> Option<i64> {
    match mirror.status().libraries.get(library) {
        Some(LibrarySyncState::Synced(at)) => Some(*at),
        _ => None,
    }
}

/// Waits until `library` synced (again, when it had before).
async fn synced(mirror: &Mirror, library: &str, before: Option<i64>) {
    let mut events = mirror.subscribe();
    if synced_at(mirror, library).is_some_and(|at| Some(at) != before) {
        return;
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Ok(MirrorEvent::Sync {
                    library: id,
                    state: LibrarySyncState::Synced(_),
                }) if id == library => return,
                Ok(MirrorEvent::Sync {
                    library: id,
                    state: LibrarySyncState::Failed(error),
                }) if id == library => panic!("sync of {library} failed: {error}"),
                Ok(_) => {}
                Err(error) => panic!("events: {error}"),
            }
        }
    })
    .await
    .expect("timed out waiting for a sync");
}

/// Syncs `library` once more and waits for it.
async fn sync_again(mirror: &Mirror, library: &str) {
    let before = synced_at(mirror, library);
    let mut events = mirror.subscribe();
    mirror.sync_library(library);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(MirrorEvent::Sync { library: id, state }) = events.recv().await
                && id == library
            {
                match state {
                    LibrarySyncState::Synced(at) if Some(at) != before || before.is_none() => {
                        return;
                    }
                    LibrarySyncState::Synced(_) => return,
                    LibrarySyncState::Failed(error) => panic!("sync failed: {error}"),
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("timed out waiting for a sync");
}

fn ids(medias: &[MediaItem]) -> Vec<&str> {
    medias.iter().map(|m| m.item.id.as_str()).collect()
}

fn media_requests(fake: &FakeServer, library: &str) -> Vec<MediaQuery> {
    fake.requests()
        .iter()
        .filter(|r| r.path == format!("/libraries/{library}/medias"))
        .map(|r| serde_json::from_str(param(r, "filter").unwrap()).unwrap())
        .collect()
}

#[tokio::test]
async fn items_read_by_id_and_a_media_names_what_it_is_linked_to() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    assert_eq!(
        mirror.person(lib(), "alice").await.unwrap().unwrap().name,
        "Alice"
    );
    let cats = mirror.tag(lib(), "cats").await.unwrap().unwrap();
    assert_eq!(cats.parent.as_deref(), Some("animals"));
    assert_eq!(
        mirror
            .serie(lib(), "show")
            .await
            .unwrap()
            .unwrap()
            .item
            .name,
        "Show"
    );
    assert_eq!(
        mirror
            .movie(lib(), "film")
            .await
            .unwrap()
            .unwrap()
            .item
            .name,
        "Film"
    );
    let episode = mirror.episode(lib(), "showx1x2").await.unwrap().unwrap();
    assert_eq!(episode.name.as_deref(), Some("Two"));
    assert_eq!(
        mirror.book(lib(), "book").await.unwrap().unwrap().item.name,
        "Book"
    );
    assert!(mirror.person(lib(), "bob").await.unwrap().is_none());
    // A library the item is not in.
    assert!(mirror.tag("other", "cats").await.unwrap().is_none());

    // In the order asked, the missing left out.
    let tags: Vec<Tag> = mirror
        .items_by_id(
            lib(),
            SyncKind::Tags,
            vec!["cats".into(), "nope".into(), "animals".into()],
        )
        .await
        .unwrap();
    let names: Vec<_> = tags.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(names, ["cats", "animals"]);

    let m1 = mirror.media(lib(), "m1").await.unwrap().unwrap();
    let related = mirror.related(lib(), &m1).await.unwrap();
    assert_eq!(related.people[0].name, "Alice");
    assert_eq!(related.tags[0].id, "animals");
    assert!(related.series.is_empty() && related.movies.is_empty());

    let m3 = mirror.media(lib(), "m3").await.unwrap().unwrap();
    let related = mirror.related(lib(), &m3).await.unwrap();
    assert_eq!(related.movies[0].item.name, "Film");
    let show = &related.series[0];
    assert_eq!(show.serie.item.name, "Show");
    assert_eq!((show.at.season, show.at.episode), (Some(1), Some(2)));
    assert_eq!(show.episode.as_ref().unwrap().name.as_deref(), Some("Two"));
    assert!(related.people.is_empty());
}

#[tokio::test]
async fn the_first_sync_mirrors_everything_and_reads_offline() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    assert_eq!(mirror.libraries().await.unwrap()[0].id, "lib");
    assert_eq!(mirror.count(lib(), SyncKind::Medias).await.unwrap(), 3);
    assert_eq!(mirror.tags(lib()).await.unwrap().len(), 2);
    assert_eq!(mirror.people(lib()).await.unwrap()[0].name, "Alice");
    let series = mirror.series(lib()).await.unwrap();
    assert!(series[0].relations.as_ref().unwrap().tags.is_some());
    assert_eq!(mirror.movies(lib()).await.unwrap()[0].item.name, "Film");
    assert_eq!(
        mirror.episodes(lib(), Some("show")).await.unwrap()[0].number,
        2
    );
    assert_eq!(mirror.books(lib()).await.unwrap()[0].item.name, "Book");
    let m3 = mirror.media(lib(), "m3").await.unwrap().unwrap();
    assert_eq!(m3.relations.unwrap().movies.unwrap(), ["film"]);

    // The first sync is full: no `after`.
    let tags = setup
        .fake
        .requests()
        .into_iter()
        .find(|r| r.path == "/libraries/lib/tags")
        .unwrap();
    assert_eq!(param(&tags, "after"), None);
    assert_eq!(param(&tags, "limit"), Some("1000"));
    assert_eq!(media_requests(&setup.fake, "lib")[0].page_key, None);

    // Offline, another mirror on the same file reads the same.
    mirror.disconnect();
    let offline = Mirror::open(MirrorOptions::new(&setup.path)).await.unwrap();
    assert!(!offline.is_connected());
    assert_eq!(offline.count(lib(), SyncKind::Medias).await.unwrap(), 3);
    let error = offline
        .thumb(lib(), &m3_media(&offline).await)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), crate::ErrorKind::Network);
}

#[tokio::test]
async fn hides_a_library_on_the_server_then_in_the_local_copy() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    // Offline, it cannot.
    let error = mirror.set_library_hidden(lib(), true).await.unwrap_err();
    assert_eq!(error.kind(), crate::ErrorKind::Network);

    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let mut events = mirror.subscribe();
    mirror.set_library_hidden(lib(), true).await.unwrap();

    let hide = setup
        .fake
        .requests()
        .into_iter()
        .rev()
        .find(|r| r.path.starts_with("/users/"));
    assert_eq!(hide.unwrap().path, "/users/me/hidelibrary");
    assert!(mirror.library(lib()).await.unwrap().unwrap().hidden);
    // Other events (sync statuses) may come first.
    tokio::time::timeout(Duration::from_secs(10), async {
        while !matches!(events.recv().await.unwrap(), MirrorEvent::Libraries) {}
    })
    .await
    .expect("a Libraries event");

    mirror.set_library_hidden(lib(), false).await.unwrap();
    assert!(!mirror.libraries().await.unwrap()[0].hidden);
    // Kept in the local copy.
    mirror.set_library_hidden(lib(), true).await.unwrap();
    mirror.disconnect();
    let offline = Mirror::open(MirrorOptions::new(&setup.path)).await.unwrap();
    assert!(offline.library(lib()).await.unwrap().unwrap().hidden);
}

fn lib() -> &'static str {
    "lib"
}

async fn m3_media(mirror: &Mirror) -> Media {
    mirror.media(lib(), "m3").await.unwrap().unwrap().item
}

#[tokio::test]
async fn incremental_syncs_overlap_the_watermark_by_one_millisecond() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    setup.fake.clear_requests();

    // Saved in the same millisecond as the watermark (300), but after the sync read
    // it: a strict `after = 300` would miss it.
    setup.fake.edit("lib", |l| {
        l.medias.push(media("m4", 300, json!({})));
        l.medias.push(media("m5", 400, json!({})));
        l.tags.push(tag("dogs", Some("animals"), 20));
    });
    sync_again(mirror, "lib").await;

    let queries = media_requests(&setup.fake, "lib");
    assert_eq!(queries[0].page_key.as_deref(), Some("299|"));
    let tags = setup
        .fake
        .requests()
        .into_iter()
        .find(|r| r.path == "/libraries/lib/tags")
        .unwrap();
    assert_eq!(param(&tags, "after"), Some("19"));
    assert!(mirror.media(lib(), "m4").await.unwrap().is_some());
    assert!(mirror.media(lib(), "m5").await.unwrap().is_some());
    assert_eq!(mirror.tags(lib()).await.unwrap().len(), 3);
}

#[tokio::test]
async fn applies_deletions_but_keeps_items_that_came_back() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let thumb_of_m2 = mirror
        .thumb(
            lib(),
            &mirror.media(lib(), "m2").await.unwrap().unwrap().item,
        )
        .await
        .unwrap();
    assert_eq!(thumb_of_m2, vec![2u8; 10]);

    setup.fake.edit("lib", |l| {
        l.medias.retain(|m| m["id"] != "m2");
        l.people.clear();
        l.deleted = vec![
            RsDeleted::new(ElementType::Media, "m2".into(), 500),
            RsDeleted::new(ElementType::Person, "alice".into(), 500),
            // Deleted long ago, then created again (modified 10): kept.
            RsDeleted::new(ElementType::Episode, "showx1x2".into(), 5),
        ];
    });
    sync_again(mirror, "lib").await;

    assert!(mirror.media(lib(), "m2").await.unwrap().is_none());
    assert!(mirror.people(lib()).await.unwrap().is_empty());
    assert_eq!(mirror.episodes(lib(), None).await.unwrap().len(), 1);
    assert_eq!(mirror.thumbs_size().await.unwrap(), 0);
    let deleted = setup
        .fake
        .requests()
        .into_iter()
        .rfind(|r| r.path == "/libraries/lib/deleted")
        .unwrap();
    assert_eq!(param(&deleted, "order"), Some("ASC"));

    // The next sync asks for deletions after the last one, minus the overlap.
    setup.fake.clear_requests();
    sync_again(mirror, "lib").await;
    let deleted = setup
        .fake
        .requests()
        .into_iter()
        .find(|r| r.path == "/libraries/lib/deleted")
        .unwrap();
    assert_eq!(param(&deleted, "after"), Some("499"));
}

#[tokio::test]
async fn applies_live_events_then_catches_up_after_a_reconnection() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let mut events = mirror.subscribe();

    setup.fake.send_event(
        "medias",
        "medias",
        json!({"library": "lib", "medias": [
            {"action": "added", "media": media("live", 1000, json!({"tags": [{"id": "cats"}]}))},
            {"action": "deleted", "media": media("m1", 1000, json!({}))}
        ]}),
    );
    until("the live media", async || {
        mirror.media(lib(), "live").await.unwrap().is_some()
    })
    .await;
    assert!(mirror.media(lib(), "m1").await.unwrap().is_none());
    loop {
        if let MirrorEvent::Changed { library, changes } = events.recv().await.unwrap() {
            assert_eq!(library, "lib");
            let medias = &changes[&SyncKind::Medias];
            assert_eq!(medias.added, ["live".to_owned()].into());
            assert_eq!(medias.removed, ["m1".to_owned()].into());
            break;
        }
    }
    // A live event without relations keeps the stored ones.
    setup.fake.send_event(
        "series",
        "series",
        json!({"library": "lib", "series": [{"action": "updated",
            "serie": serie("show", "Show renamed", 2000)}]}),
    );
    until("the renamed series", async || {
        mirror.series(lib()).await.unwrap()[0].item.name == "Show renamed"
    })
    .await;
    assert!(mirror.series(lib()).await.unwrap()[0].relations.is_some());

    // Missed while the stream is down: the reconnection catches up.
    let before = synced_at(mirror, "lib");
    setup.fake.close_events();
    setup
        .fake
        .edit("lib", |l| l.medias.push(media("missed", 3000, json!({}))));
    synced(mirror, "lib", before).await;
    until("the reconnection", async || setup.fake.has_event_stream()).await;
    assert!(mirror.media(lib(), "missed").await.unwrap().is_some());
    assert_eq!(mirror.status().connection, ConnectionState::Connected);
}

#[tokio::test]
async fn wait_idle_right_after_connect_waits_for_the_first_sync() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    // Nothing is queued yet: the connection is still fetching the libraries.
    tokio::time::timeout(Duration::from_secs(10), mirror.wait_idle())
        .await
        .expect("timed out waiting for idle");
    assert!(
        synced_at(mirror, "lib").is_some(),
        "idle before the first sync"
    );
    assert_eq!(mirror.count("lib", SyncKind::Medias).await.unwrap(), 3);
}

#[tokio::test]
async fn a_sync_running_when_its_library_is_removed_writes_nothing_back() {
    let setup = setup(vec![sample_library("lib"), sample_library("old")], |_| {}).await;
    let mirror = &setup.mirror;
    // Hold the requests of `old`, so its sync is waiting for a page.
    *setup.fake.gated.lock().unwrap() = Some("old".into());
    let gate = setup.fake.gate.lock().await;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    until("old syncing", async || {
        matches!(
            mirror.status().libraries.get("old"),
            Some(LibrarySyncState::Syncing(_))
        )
    })
    .await;
    until("the event stream", async || setup.fake.has_event_stream()).await;

    setup.fake.send_event(
        "library",
        "library",
        json!({"action": "deleted", "library": library_info("old", false)}),
    );
    until("the library removal", async || {
        mirror.libraries().await.unwrap().len() == 1
    })
    .await;

    // The held sync now gets its pages: none of it may come back.
    drop(gate);
    tokio::time::timeout(Duration::from_secs(10), mirror.wait_idle())
        .await
        .expect("timed out waiting for idle");
    assert_eq!(mirror.count("old", SyncKind::Medias).await.unwrap(), 0);
    assert_eq!(mirror.count("old", SyncKind::Tags).await.unwrap(), 0);
    assert!(mirror.media("old", "m1").await.unwrap().is_none());
    assert_eq!(mirror.count("lib", SyncKind::Medias).await.unwrap(), 3);
}

#[tokio::test]
async fn retries_a_failed_sync_while_the_event_stream_stays_connected() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    // The first list request of `lib` fails: its first sync fails.
    *setup.fake.failing.lock().unwrap() = Some(("lib".into(), 1));
    let mirror = &setup.mirror;
    let mut events = mirror.subscribe();
    mirror.connect(server_api(setup.fake.clone()));

    tokio::time::timeout(Duration::from_secs(10), async {
        let mut failed = false;
        loop {
            match events.recv().await.unwrap() {
                MirrorEvent::Sync {
                    state: LibrarySyncState::Failed(_),
                    ..
                } => failed = true,
                MirrorEvent::Sync {
                    state: LibrarySyncState::Synced(_),
                    ..
                } => {
                    assert!(failed, "synced without failing first");
                    return;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the failed sync was not retried");
    assert_eq!(mirror.count("lib", SyncKind::Medias).await.unwrap(), 3);
    // Retried without a reconnection of the event stream.
    assert_eq!(
        setup
            .fake
            .subscriptions
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
async fn syncs_even_when_the_event_stream_never_opens() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    setup
        .fake
        .hang_subscribe
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    until("the sync without events", async || {
        synced_at(mirror, "lib").is_some()
    })
    .await;
    assert_eq!(mirror.count("lib", SyncKind::Medias).await.unwrap(), 3);
}

#[tokio::test]
async fn a_media_update_without_relations_keeps_them_until_the_catch_up() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    until("the event stream", async || setup.fake.has_event_stream()).await;
    let by_person = MediaQuery {
        people: vec!["alice".into()],
        ..Default::default()
    };
    let by_tag = MediaQuery {
        tags: vec!["cats".into()],
        ..Default::default()
    };
    assert_eq!(
        ids(&mirror.medias(lib(), &by_person).await.unwrap().medias),
        ["m1"]
    );
    assert_eq!(
        ids(&mirror.medias(lib(), &by_tag).await.unwrap().medias),
        ["m2"]
    );

    // A rename sent without its relations, as the server's update of several medias
    // does: `m1` keeps its person, before and after the catch-up.
    let mut renamed = media("m1", 1000, json!({}));
    renamed["name"] = json!("renamed.jpg");
    renamed.as_object_mut().unwrap().remove("relations");
    let mut on_server = renamed.clone();
    on_server["relations"] = json!({"tags": [{"id": "animals"}], "people": [{"id": "alice"}]});
    setup.fake.edit("lib", |l| l.medias[0] = on_server);
    let before = synced_at(mirror, "lib");
    setup.fake.send_event(
        "medias",
        "medias",
        json!({"library": "lib", "medias": [{"action": "updated", "media": renamed}]}),
    );
    until("the rename", async || {
        mirror
            .media(lib(), "m1")
            .await
            .unwrap()
            .is_some_and(|m| m.item.name == "renamed.jpg")
    })
    .await;
    assert_eq!(
        ids(&mirror.medias(lib(), &by_person).await.unwrap().medias),
        ["m1"]
    );
    synced(mirror, "lib", before).await;
    assert_eq!(
        ids(&mirror.medias(lib(), &by_person).await.unwrap().medias),
        ["m1"]
    );

    // Its tag removed on the server, which then lists it without relations: the
    // catch-up drops the tag.
    let mut untagged = media("m2", 1100, json!({}));
    untagged.as_object_mut().unwrap().remove("relations");
    setup.fake.edit("lib", |l| l.medias[1] = untagged.clone());
    setup.fake.send_event(
        "medias",
        "medias",
        json!({"library": "lib", "medias": [{"action": "updated", "media": untagged}]}),
    );
    until("the tag removal", async || {
        mirror
            .medias(lib(), &by_tag)
            .await
            .unwrap()
            .medias
            .is_empty()
    })
    .await;
}

#[tokio::test]
async fn a_file_covering_several_episodes_matches_each_of_them() {
    let mut library = sample_library("lib");
    library.medias.push(media(
        "double",
        400,
        json!({"series": [{"id": "show", "season": 1, "episode": 2, "episodeTo": 3}]}),
    ));
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let episode = |key: &str| MediaQuery {
        series: vec![key.into()],
        ..Default::default()
    };
    assert_eq!(
        ids(&mirror
            .medias(lib(), &episode("show|1|2"))
            .await
            .unwrap()
            .medias),
        ["double", "m3"]
    );
    assert_eq!(
        ids(&mirror
            .medias(lib(), &episode("show|1|3"))
            .await
            .unwrap()
            .medias),
        ["double"]
    );
    assert!(
        mirror
            .medias(lib(), &episode("show|1|4"))
            .await
            .unwrap()
            .medias
            .is_empty()
    );
    assert_eq!(
        mirror
            .count_medias(lib(), &episode("show|1|3"))
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn a_bulk_update_without_relations_catches_up_a_first_relation() {
    let mut library = sample_library("lib");
    library.medias.push(
        media("plain", 400, json!({}))
            .as_object()
            .cloned()
            .map_or_else(
                || unreachable!(),
                |mut m| {
                    m.remove("relations");
                    Value::Object(m)
                },
            ),
    );
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    until("the event stream", async || setup.fake.has_event_stream()).await;
    let by_tag = MediaQuery {
        tags: vec!["animals".into()],
        ..Default::default()
    };
    // `animals` includes its child tag `cats` (m2).
    assert_eq!(
        ids(&mirror.medias(lib(), &by_tag).await.unwrap().medias),
        ["m2", "m1"]
    );

    // A bulk update gives `plain` its first tag, and its event leaves relations out.
    let mut tagged = media("plain", 1200, json!({"tags": [{"id": "animals"}]}));
    setup.fake.edit("lib", |l| l.medias[3] = tagged.clone());
    tagged.as_object_mut().unwrap().remove("relations");
    setup.fake.send_event(
        "medias",
        "medias",
        json!({"library": "lib", "medias": [{"action": "updated", "media": tagged}]}),
    );
    until("the new tag", async || {
        ids(&mirror.medias(lib(), &by_tag).await.unwrap().medias) == ["plain", "m2", "m1"]
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_thumbnail_record_always_describes_the_stored_bytes() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    // Records are only kept for a library in the mirror.
    setup.mirror.connect(server_api(setup.fake.clone()));
    synced(&setup.mirror, "lib", None).await;
    setup.mirror.disconnect();
    let inner = setup.mirror.inner.clone();
    // Overlapping publications of two versions, each with its own bytes.
    let publications: Vec<_> = (0..64)
        .map(|i| {
            let inner = inner.clone();
            tokio::spawn(async move {
                let version = format!("v{}", i % 2);
                let data = version.repeat(4096).into_bytes();
                inner.publish_thumb("lib", "m1", version, &data).await
            })
        })
        .collect();
    for publication in publications {
        publication.await.unwrap().unwrap();
    }
    let record = inner.store.thumb("lib", "m1").await.unwrap().unwrap();
    let data = inner.thumbs.read("lib", "m1").await.unwrap();
    assert_eq!(data, record.version.repeat(4096).into_bytes());
    assert_eq!(record.size, data.len() as u64);
}

fn many_series(count: usize) -> Vec<Value> {
    (0..count)
        .map(|i| serie(&format!("s{i:04}"), &format!("Serie {i}"), 10 + i as u64))
        .collect()
}

#[tokio::test]
async fn a_list_shifted_between_two_pages_skips_nothing() {
    let mut library = sample_library("lib");
    library.series = many_series(1001);
    let setup = setup(vec![library], |_| {}).await;
    // One series of the first page deleted on the server before the second.
    *setup.fake.shift_series.lock().unwrap() = Some(vec![10]);
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let series = mirror.series(lib()).await.unwrap();
    // The last one is not skipped, and the deleted list removed the deleted one.
    assert!(series.iter().any(|s| s.item.id == "s1000"));
    assert!(!series.iter().any(|s| s.item.id == "s0010"));
    assert_eq!(series.len(), 1000);
}

#[tokio::test]
async fn a_list_shifted_past_the_overlap_scans_again() {
    let mut library = sample_library("lib");
    library.series = many_series(1500);
    let setup = setup(vec![library], |_| {}).await;
    // 60 series of the first page deleted before the second: more than the overlap.
    *setup.fake.shift_series.lock().unwrap() = Some((100..160).collect());
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let series = mirror.series(lib()).await.unwrap();
    // The scan started again on the shifted list: nothing past it is missing, and the
    // deleted list removed the deleted ones.
    assert_eq!(series.len(), 1440);
    assert!(series.iter().any(|s| s.item.id == "s1499"));
    assert!(!series.iter().any(|s| s.item.id == "s0120"));
}

#[tokio::test]
async fn dropping_the_last_mirror_stops_its_tasks() {
    let Setup {
        _dir, fake, mirror, ..
    } = setup(vec![sample_library("lib")], |_| {}).await;
    mirror.connect(server_api(fake.clone()));
    synced(&mirror, "lib", None).await;
    let state = Arc::downgrade(&mirror.inner);

    // A clone keeps it connected.
    let clone = mirror.clone();
    drop(mirror);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(clone.is_connected());

    // The last one gone, the tasks stop and let go of everything.
    drop(clone);
    until("the tasks to stop", async || state.upgrade().is_none()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_connects_and_disconnects_leave_no_task_behind() {
    let Setup {
        _dir, fake, mirror, ..
    } = setup(vec![sample_library("lib")], |_| {}).await;
    let state = Arc::downgrade(&mirror.inner);
    let calls: Vec<_> = (0..50)
        .map(|i| {
            let mirror = mirror.clone();
            let server = server_api(fake.clone());
            tokio::spawn(async move {
                if i % 2 == 0 {
                    mirror.connect(server);
                } else {
                    mirror.disconnect();
                }
            })
        })
        .collect();
    for call in calls {
        call.await.unwrap();
    }
    // Whatever the interleaving, once the last handle goes nothing keeps running.
    drop(mirror);
    until("every task to stop", async || state.upgrade().is_none()).await;
}

#[tokio::test]
async fn the_priority_library_syncs_first() {
    let libraries = ["a", "b", "c", "d"]
        .into_iter()
        .map(|id| FakeLibrary {
            info: library_info(id, false),
            medias: vec![media(&format!("{id}1"), 10, json!({}))],
            ..Default::default()
        })
        .collect();
    let setup = setup(libraries, |o| o.concurrency = 1).await;
    let mirror = &setup.mirror;
    let mut events = mirror.subscribe();

    // `b` first, from the start.
    mirror.set_priority(Some("b"));
    // Hold `a` once it starts, to change the priority while it syncs.
    *setup.fake.gated.lock().unwrap() = Some("a".into());
    let gate = setup.fake.gate.lock().await;
    mirror.connect(server_api(setup.fake.clone()));

    let mut order = Vec::new();
    let mut gate = Some(gate);
    while order.len() < 4 {
        match tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .unwrap()
            .unwrap()
        {
            MirrorEvent::Sync {
                library,
                state: LibrarySyncState::Syncing(_),
            } if library == "a" && gate.is_some() => {
                // `a` runs, `c` and `d` wait: `d` becomes the priority, `a` finishes.
                mirror.set_priority(Some("d"));
                assert_eq!(mirror.priority().as_deref(), Some("d"));
                gate = None;
            }
            MirrorEvent::Sync {
                library,
                state: LibrarySyncState::Synced(_),
            } => order.push(library),
            _ => {}
        }
    }
    assert_eq!(order, ["b", "a", "d", "c"]);
}

#[tokio::test]
async fn a_lost_sync_state_makes_a_full_repair() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // Deleted on the server while its deletion was lost (no record), and the sync state
    // broken.
    setup.fake.edit("lib", |l| {
        l.medias.retain(|m| m["id"] != "m1");
        l.tags.retain(|t| t["id"] != "cats");
    });
    let conn = rusqlite::Connection::open(&setup.path).unwrap();
    conn.execute("UPDATE sync_state SET state = 'not json'", [])
        .unwrap();
    drop(conn);
    setup.fake.clear_requests();
    sync_again(mirror, "lib").await;

    assert_eq!(media_requests(&setup.fake, "lib")[0].page_key, None);
    assert!(mirror.media(lib(), "m1").await.unwrap().is_none());
    assert!(mirror.media(lib(), "m2").await.unwrap().is_some());
    assert_eq!(mirror.tags(lib()).await.unwrap().len(), 1);
}

#[tokio::test]
async fn reads_pages_sorts_and_filters_locally() {
    let mut library = sample_library("lib");
    for i in 0..22 {
        let mut item = media(&format!("p{i:02}"), 1000 + i, json!({}));
        item["name"] = json!(format!("z{:02}.mp4", 21 - i));
        item["type"] = json!("video");
        item["created"] = json!(5000 + i);
        library.medias.push(item);
    }
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();

    // All 25, newest first, in pages of 10.
    let mut query = MediaQuery {
        limit: Some(10),
        ..Default::default()
    };
    let mut all = Vec::new();
    loop {
        let page = mirror.medias(lib(), &query).await.unwrap();
        all.extend(page.medias);
        match page.next_page_key {
            Some(key) => query.page_key = Some(key),
            None => break,
        }
    }
    assert_eq!(all.len(), 25);
    assert_eq!(all[0].item.id, "p21");
    assert_eq!(all[24].item.id, "m1");

    // A server key works too.
    let query = MediaQuery {
        sort: RsSort::Modified,
        page_key: Some("1005|p05".into()),
        limit: Some(2),
        ..Default::default()
    };
    let first = mirror.medias(lib(), &query).await.unwrap();
    assert_eq!(ids(&first.medias), ["p04", "p03"]);
    // Its next page stays after that key, instead of starting again from the top.
    let next = MediaQuery {
        page_key: first.next_page_key.clone(),
        ..query.clone()
    };
    assert_eq!(
        ids(&mirror.medias(lib(), &next).await.unwrap().medias),
        ["p02", "p01"]
    );

    // By name, from a position.
    let by_name = MediaQuery {
        sort: RsSort::Name,
        order: SqlOrder::ASC,
        ..Default::default()
    };
    let window = mirror.medias_at(lib(), &by_name, 3, 2).await.unwrap();
    assert_eq!(ids(&window), ["p21", "p20"]);

    // Filters.
    let count =
        |query: MediaQuery| async move { mirror.count_medias(lib(), &query).await.unwrap() };
    assert_eq!(
        count(MediaQuery {
            types: vec![FileType::Video],
            ..Default::default()
        })
        .await,
        22
    );
    // A tag includes its child tags.
    let animals = MediaQuery {
        tags: vec!["animals".into()],
        ..Default::default()
    };
    assert_eq!(
        ids(&mirror.medias(lib(), &animals).await.unwrap().medias),
        ["m2", "m1"]
    );
    let confident = MediaQuery {
        tags_confidence: Some(50),
        ..animals
    };
    assert_eq!(
        ids(&mirror.medias(lib(), &confident).await.unwrap().medias),
        ["m1"]
    );
    assert_eq!(
        count(MediaQuery {
            people: vec!["alice".into()],
            ..Default::default()
        })
        .await,
        1
    );
    assert_eq!(
        count(MediaQuery {
            series: vec!["show|1|2".into()],
            ..Default::default()
        })
        .await,
        1
    );
    assert_eq!(
        count(MediaQuery {
            series: vec!["show|2".into()],
            ..Default::default()
        })
        .await,
        0
    );
    assert_eq!(
        count(MediaQuery {
            movie: Some("film".into()),
            ..Default::default()
        })
        .await,
        1
    );
    assert_eq!(
        count(MediaQuery {
            created_after: Some(5010),
            ..Default::default()
        })
        .await,
        11
    );
    assert_eq!(
        count(MediaQuery {
            sort: RsSort::Added,
            before: Some(1000),
            ..Default::default()
        })
        .await,
        3
    );
}

#[tokio::test]
async fn evicts_the_least_recently_used_thumbnails() {
    let setup = setup(vec![sample_library("lib")], |o| o.thumbs_limit = 25).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let media = async |id: &str| mirror.media(lib(), id).await.unwrap().unwrap().item;
    let thumb_requests = || {
        setup
            .fake
            .requests()
            .iter()
            .filter(|r| r.path.ends_with("/image"))
            .count()
    };

    let (m1, m2, m3) = (media("m1").await, media("m2").await, media("m3").await);
    assert_eq!(mirror.thumb(lib(), &m1).await.unwrap(), vec![1u8; 10]);
    assert_eq!(mirror.thumb(lib(), &m2).await.unwrap(), vec![2u8; 10]);
    // From the disk now: no request.
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(mirror.thumb(lib(), &m1).await.unwrap(), vec![1u8; 10]);
    assert_eq!(thumb_requests(), 2);
    tokio::time::sleep(Duration::from_millis(5)).await;
    // Past 25 bytes: m2, the least recently used, goes.
    assert_eq!(mirror.thumb(lib(), &m3).await.unwrap(), vec![3u8; 10]);
    assert_eq!(mirror.thumbs_size().await.unwrap(), 20);
    let thumbs = setup.path.parent().unwrap().join("thumbs").join("lib");
    assert!(thumbs.join("m1").exists());
    assert!(!thumbs.join("m2").exists());
    assert_eq!(mirror.thumb(lib(), &m2).await.unwrap(), vec![2u8; 10]);
    assert_eq!(thumb_requests(), 4);

    // A new thumbnail on the server (new version) is fetched again.
    let mut changed = m3.clone();
    changed.thumbv = Some(2);
    mirror.thumb(lib(), &changed).await.unwrap();
    assert_eq!(thumb_requests(), 5);
}

#[tokio::test]
async fn caches_portraits_and_posters_and_asks_once_for_a_missing_one() {
    let mut library = sample_library("lib");
    library.thumbs.insert("person.alice".into(), vec![7u8; 5]);
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let image_requests = || {
        (setup.fake.requests().iter())
            .filter(|r| r.path.ends_with("/image"))
            .count()
    };

    // posterv 0: the server may still make one (a face): asked once, then cached.
    let alice = mirror.person(lib(), "alice").await.unwrap().unwrap();
    assert_eq!(alice.posterv, 0);
    let portrait = ItemImage::Person(&alice);
    assert_eq!(
        mirror.item_image(lib(), portrait).await.unwrap(),
        Some(vec![7u8; 5])
    );
    assert_eq!(
        mirror.item_image(lib(), portrait).await.unwrap(),
        Some(vec![7u8; 5])
    );
    assert_eq!(image_requests(), 1);

    // None on the server: asked once, never again for that version.
    let show = mirror.serie(lib(), "show").await.unwrap().unwrap().item;
    assert_eq!(
        mirror
            .item_image(lib(), ItemImage::Serie(&show))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        mirror
            .item_image(lib(), ItemImage::Serie(&show))
            .await
            .unwrap(),
        None
    );
    assert_eq!(image_requests(), 2);

    // A new image raises posterv: asked again.
    let mut posted = show.clone();
    posted.posterv = 1;
    assert_eq!(
        mirror
            .item_image(lib(), ItemImage::Serie(&posted))
            .await
            .unwrap(),
        None
    );
    assert_eq!(image_requests(), 3);

    // Offline, the cached one is still read.
    mirror.disconnect();
    assert_eq!(
        mirror.item_image(lib(), portrait).await.unwrap(),
        Some(vec![7u8; 5])
    );
}

#[tokio::test]
async fn eviction_skips_the_empty_entries_of_items_without_an_image() {
    // One byte over the limit once the third thumbnail is cached.
    let setup = setup(vec![sample_library("lib")], |o| o.thumbs_limit = 29).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let image_requests = || {
        (setup.fake.requests().iter())
            .filter(|r| r.path.ends_with("/image"))
            .count()
    };

    // The least recently used: an empty entry, a series without a poster.
    let show = mirror.serie(lib(), "show").await.unwrap().unwrap().item;
    assert_eq!(
        mirror
            .item_image(lib(), ItemImage::Serie(&show))
            .await
            .unwrap(),
        None
    );
    for id in ["m1", "m2", "m3"] {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let media = mirror.media(lib(), id).await.unwrap().unwrap().item;
        mirror.thumb(lib(), &media).await.unwrap();
    }
    // It freed nothing: m1 went instead, and the cache fits.
    assert_eq!(mirror.thumbs_size().await.unwrap(), 20);
    let thumbs = setup.path.parent().unwrap().join("thumbs").join("lib");
    assert!(!thumbs.join("m1").exists());
    // And it still answers without asking.
    let asked = image_requests();
    assert_eq!(
        mirror
            .item_image(lib(), ItemImage::Serie(&show))
            .await
            .unwrap(),
        None
    );
    assert_eq!(image_requests(), asked);
}

#[tokio::test]
async fn keeps_encrypted_thumbnails_encrypted_and_decrypts_them_on_read() {
    let key = redseat_crypto::derive_key("secret");
    let iv = redseat_crypto::random_iv().unwrap();
    let plain = b"\xff\xd8 a jpeg thumbnail".to_vec();
    let encrypted = redseat_crypto::encrypt_buffer(&key, &iv, &plain);
    let mut item = media("e1", 10, json!({}));
    item["iv"] = json!(base64::engine::general_purpose::STANDARD.encode(iv));
    item["thumbsize"] = json!(encrypted.len());
    let library = FakeLibrary {
        info: library_info("lib", true),
        medias: vec![item],
        thumbs: HashMap::from([("e1".to_owned(), encrypted.clone())]),
        ..Default::default()
    };
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let e1 = mirror.media(lib(), "e1").await.unwrap().unwrap().item;

    let error = mirror.thumb(lib(), &e1).await.unwrap_err();
    assert_eq!(error.kind(), crate::ErrorKind::PassphraseRequired);
    // Checked with the server: nothing is cached yet.
    let error = mirror.set_passphrase(lib(), "wrong").await.unwrap_err();
    assert_eq!(error.kind(), crate::ErrorKind::InvalidPassphrase);
    mirror.set_passphrase(lib(), "secret").await.unwrap();
    assert!(mirror.library_api(lib()).unwrap().has_passphrase());
    assert_eq!(mirror.thumb(lib(), &e1).await.unwrap(), plain);
    let on_disk = std::fs::read(setup.path.parent().unwrap().join("thumbs/lib/e1")).unwrap();
    assert_eq!(on_disk, encrypted);

    // Offline, the passphrase is checked on the cached thumbnail.
    mirror.disconnect();
    let offline = Mirror::open(MirrorOptions::new(&setup.path)).await.unwrap();
    let error = offline.set_passphrase(lib(), "wrong").await.unwrap_err();
    assert_eq!(error.kind(), crate::ErrorKind::InvalidPassphrase);
    offline.set_passphrase(lib(), "secret").await.unwrap();
    assert_eq!(offline.thumb(lib(), &e1).await.unwrap(), plain);
}

#[tokio::test]
async fn removes_libraries_gone_from_the_server_and_local_data_on_request() {
    let setup = setup(vec![sample_library("lib"), sample_library("old")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "old", None).await;
    synced(mirror, "lib", None).await;
    assert_eq!(mirror.count("old", SyncKind::Medias).await.unwrap(), 3);

    setup.fake.send_event(
        "library",
        "library",
        json!({"action": "deleted", "library": library_info("old", false)}),
    );
    until("the library removal", async || {
        mirror.libraries().await.unwrap().len() == 1
    })
    .await;
    assert_eq!(mirror.count("old", SyncKind::Medias).await.unwrap(), 0);

    let Setup {
        _dir, path, mirror, ..
    } = setup;
    mirror.disconnect();
    drop(mirror);
    // The aborted tasks let go of the database.
    tokio::time::sleep(Duration::from_millis(200)).await;
    Mirror::delete_local_data(&path).await.unwrap();
    assert!(!path.exists());
    assert!(!path.parent().unwrap().join("thumbs").exists());
}

#[tokio::test]
async fn prefetches_thumbnails_of_the_priority_library() {
    let setup = setup(vec![sample_library("lib")], |o| o.prefetch_thumbs = 2).await;
    let mirror = &setup.mirror;
    mirror.set_priority(Some("lib"));
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    // The two most recently added medias.
    until("the prefetch", async || {
        mirror.thumbs_size().await.unwrap() == 20
    })
    .await;
    let fetched: Vec<String> = setup
        .fake
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("/image"))
        .map(|r| r.path.clone())
        .collect();
    assert_eq!(
        fetched,
        [
            "/libraries/lib/medias/m3/image",
            "/libraries/lib/medias/m2/image"
        ]
    );
}

/// Thumbnails in memory.
#[derive(Default)]
struct MemoryThumbs(Mutex<HashMap<(String, String), Vec<u8>>>);

#[async_trait::async_trait]
impl ThumbStore for MemoryThumbs {
    async fn read(&self, library: &str, media: &str) -> Option<Vec<u8>> {
        let key = (library.to_owned(), media.to_owned());
        self.0.lock().unwrap().get(&key).cloned()
    }

    async fn write(&self, library: &str, media: &str, data: &[u8]) -> crate::Result<()> {
        let key = (library.to_owned(), media.to_owned());
        self.0.lock().unwrap().insert(key, data.to_vec());
        Ok(())
    }

    async fn remove(&self, library: &str, media: &str) {
        let key = (library.to_owned(), media.to_owned());
        self.0.lock().unwrap().remove(&key);
    }

    async fn remove_library(&self, library: &str) {
        self.0.lock().unwrap().retain(|(l, _), _| l != library);
    }
}

/// Tokio, counting what the mirror asks of it.
#[derive(Default)]
struct CountingRuntime {
    tasks: std::sync::atomic::AtomicUsize,
    sleeps: std::sync::atomic::AtomicUsize,
}

impl Runtime for CountingRuntime {
    fn spawn(&self, future: BoxFuture<()>) {
        self.tasks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::spawn(future);
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<()> {
        self.sleeps
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        TokioRuntime.sleep(duration)
    }
}

#[tokio::test]
async fn runs_on_the_storage_and_the_runtime_it_is_given() {
    let dir = TempDir::new();
    let path = dir.0.join("server").join("mirror.db");
    let thumbs = Arc::new(MemoryThumbs::default());
    let runtime = Arc::new(CountingRuntime::default());
    let parts = MirrorParts {
        store: Arc::new(SqliteStore::open(&path).unwrap()),
        thumbs: thumbs.clone(),
        runtime: runtime.clone(),
    };
    let options = MirrorOptions::new(&path);
    let workers = options.concurrency;
    let mirror = Mirror::with_parts(parts, options).await.unwrap();
    let fake = FakeServer::new(vec![sample_library("lib")]);
    mirror.connect(server_api(fake.clone()));
    synced(&mirror, "lib", None).await;

    // Its tasks (the connection and the sync workers) and its timers (the limit on
    // opening the event stream) went through the given runtime.
    let count = |counter: &std::sync::atomic::AtomicUsize| {
        counter.load(std::sync::atomic::Ordering::SeqCst)
    };
    assert_eq!(count(&runtime.tasks), 1 + workers);
    assert!(count(&runtime.sleeps) >= 1);

    // Thumbnails go to the given store, and are read back from it offline.
    let m1 = mirror.media(lib(), "m1").await.unwrap().unwrap().item;
    assert_eq!(mirror.thumb(lib(), &m1).await.unwrap(), vec![1u8; 10]);
    let key = ("lib".to_owned(), "m1".to_owned());
    assert_eq!(thumbs.0.lock().unwrap().get(&key), Some(&vec![1u8; 10]));
    assert!(!path.parent().unwrap().join("thumbs").exists());
    mirror.disconnect();
    assert_eq!(mirror.thumb(lib(), &m1).await.unwrap(), vec![1u8; 10]);

    // A library removed from the server takes its thumbnails with it.
    fake.state.lock().unwrap().libraries.clear();
    mirror.connect(server_api(fake.clone()));
    until("the library removal", async || {
        mirror.libraries().await.unwrap().is_empty()
    })
    .await;
    until("its thumbnails to go", async || {
        thumbs.0.lock().unwrap().is_empty()
    })
    .await;
}

/// The library with a bit of everything, as a movies or shows library.
fn catalog_library(kind: &str) -> FakeLibrary {
    let mut library = sample_library("lib");
    library.info["type"] = json!(kind);
    library
}

#[tokio::test]
async fn caches_each_image_of_a_movie_or_an_episode_by_kind_and_size() {
    let mut library = catalog_library("movies");
    library
        .thumbs
        .insert("movie.film.background".into(), vec![1u8; 4]);
    library
        .thumbs
        .insert("episode.show.1.2".into(), vec![2u8; 4]);
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let image_requests = || {
        (setup.fake.requests().into_iter())
            .filter(|r| r.path.ends_with("/image"))
            .collect::<Vec<_>>()
    };

    let mut film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    film.backgroundv = 3;
    let backdrop = || mirror.artwork(lib(), ItemImage::Movie(&film), ImageType::Background, None);
    assert_eq!(backdrop().await.unwrap(), Some(vec![1u8; 4]));
    assert_eq!(backdrop().await.unwrap(), Some(vec![1u8; 4]));
    let asked = image_requests();
    assert_eq!(asked.len(), 1, "cached");
    let query: Vec<(&str, &str)> = (asked[0].query.iter())
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert!(query.contains(&("type", "background")), "{query:?}");
    assert!(
        !query.iter().any(|(k, _)| *k == "size"),
        "the original: {query:?}"
    );
    assert!(query.contains(&("defaulting", "true")), "{query:?}");
    // Another kind is another image: this one the server does not have.
    assert_eq!(
        mirror
            .item_image(lib(), ItemImage::Movie(&film))
            .await
            .unwrap(),
        None
    );
    assert_eq!(image_requests().len(), 2);

    let episode = mirror.episode(lib(), "showx1x2").await.unwrap().unwrap();
    let still = mirror
        .artwork(
            lib(),
            ItemImage::Episode(&episode),
            ImageType::Still,
            Some(ImageSize::Small),
        )
        .await
        .unwrap();
    assert_eq!(still, Some(vec![2u8; 4]));
    // Without a still of its own it is the series' card: a new card is a new image.
    let still = || {
        mirror.artwork(
            lib(),
            ItemImage::Episode(&episode),
            ImageType::Still,
            Some(ImageSize::Small),
        )
    };
    still().await.unwrap();
    let before = image_requests().len();
    setup.fake.edit("lib", |l| {
        l.series[0]["cardv"] = json!(5);
        l.series[0]["modified"] = json!(20);
    });
    sync_again(mirror, "lib").await;
    still().await.unwrap();
    assert_eq!(image_requests().len(), before + 1, "asked again");
    // Offline, the cache answers.
    mirror.disconnect();
    assert_eq!(backdrop().await.unwrap(), Some(vec![1u8; 4]));

    // The server gives another image for a missing one: a new poster may be the
    // background, which is asked again.
    mirror.connect(server_api(setup.fake.clone()));
    let before = image_requests().len();
    let mut with_poster = film.clone();
    with_poster.posterv = 1;
    let item = ItemImage::Movie(&with_poster);
    (mirror.artwork(lib(), item, ImageType::Background, None))
        .await
        .unwrap();
    assert_eq!(image_requests().len(), before + 1);
}

#[tokio::test]
async fn file_links_say_which_movies_and_episodes_have_a_file() {
    let mut library = catalog_library("shows");
    // m3, a photo, is linked to the film and to S1E2: no file of theirs. m4 is a video.
    let mut video = media(
        "m4",
        400,
        json!({"series": [{"id": "show", "season": 1, "episode": 1}]}),
    );
    video["type"] = json!("video");
    video["mimetype"] = json!("video/mp4");
    library.medias.push(video);
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let links = mirror.file_links(lib()).await.unwrap();
    assert!(links.movies.is_empty(), "only a photo: {:?}", links.movies);
    assert!(links.has_episode("show", 1, 1));
    assert!(!links.has_episode("show", 1, 2) && !links.has_episode("other", 1, 1));
}

#[tokio::test]
async fn a_write_never_lowers_a_rows_generation() {
    let setup = setup(vec![catalog_library("movies")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let generation = || {
        let conn = rusqlite::Connection::open(&setup.path).unwrap();
        conn.query_row("SELECT gen FROM movies WHERE id = 'film'", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
    };
    let synced_at = generation();
    assert!(synced_at > 0);

    // A refresh that read generation 0 before the sync: changed, then the same again
    // (only stamped). A full sweep of the sync's generation would remove the film.
    let mut film = mirror.movie(lib(), "film").await.unwrap().unwrap();
    film.item.progress = Some(1_000);
    for _ in 0..2 {
        (mirror.inner.write("lib", 0, Changes::movie(film.clone())))
            .await
            .unwrap();
        assert_eq!(generation(), synced_at);
    }
}

#[tokio::test]
async fn a_refresh_never_writes_over_a_change_made_meanwhile() {
    let setup = setup(vec![catalog_library("movies")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // The refresh reads the movies before the film is marked watched, and gets them
    // after.
    *setup.fake.late.lock().unwrap() = Some("/libraries/lib/movies".into());
    let gate = setup.fake.gate.lock().await;
    setup.fake.clear_requests();
    let refresh = tokio::spawn({
        let mirror = mirror.clone();
        async move { mirror.refresh_viewing("lib").await }
    });
    until("the refresh reads", async || {
        let requests = setup.fake.requests();
        requests.iter().any(|r| r.path == "/libraries/lib/movies")
    })
    .await;
    mirror.set_movie_watched(lib(), "film", true).await.unwrap();
    drop(gate);
    refresh.await.unwrap().unwrap();

    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    assert!(film.watched.is_some(), "the old page was read again");
    let reads = (setup.fake.requests().iter())
        .filter(|r| r.path == "/libraries/lib/movies")
        .count();
    assert_eq!(reads, 2);
}

#[tokio::test]
async fn a_sync_page_older_than_a_change_keeps_what_the_user_watched() {
    let setup = setup(vec![catalog_library("movies")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // The film changed on the server: the sync reads it before the user marks it
    // watched, and gets it after.
    setup
        .fake
        .edit("lib", |l| l.movies[0]["modified"] = json!(50));
    *setup.fake.late.lock().unwrap() = Some("/libraries/lib/movies".into());
    let gate = setup.fake.gate.lock().await;
    setup.fake.clear_requests();
    let sync = tokio::spawn({
        let mirror = mirror.clone();
        async move { sync_again(&mirror, "lib").await }
    });
    until("the sync reads the movies", async || {
        let requests = setup.fake.requests();
        requests.iter().any(|r| r.path == "/libraries/lib/movies")
    })
    .await;
    mirror.set_movie_watched(lib(), "film", true).await.unwrap();
    drop(gate);
    sync.await.unwrap();

    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    assert_eq!(film.modified, 50, "the server's change is in");
    assert!(film.watched.is_some(), "and the user's stays");
}

#[tokio::test]
async fn two_changes_of_one_title_at_once_both_stay() {
    let setup = setup(vec![catalog_library("shows")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    let (watched, progress) = tokio::join!(
        mirror.set_movie_watched(lib(), "film", true),
        mirror.set_movie_progress(lib(), "film", 90_000),
    );
    watched.unwrap();
    progress.unwrap();
    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    assert!(film.watched.is_some() && film.progress == Some(90_000));

    let episode = mirror.episode(lib(), "showx1x2").await.unwrap().unwrap();
    let (watched, progress) = tokio::join!(
        mirror.set_episode_progress(lib(), &episode, 60_000),
        mirror.set_episode_watched(lib(), &episode, true),
    );
    watched.unwrap();
    progress.unwrap();
    let episode = mirror.episode(lib(), "showx1x2").await.unwrap().unwrap();
    assert!(episode.watched.is_some() && episode.progress == Some(60_000));
}

#[tokio::test]
async fn what_the_user_watched_goes_to_the_server_then_the_copy() {
    let setup = setup(vec![catalog_library("movies")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let mut events = mirror.subscribe();

    mirror.set_movie_watched(lib(), "film", true).await.unwrap();
    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    assert!(film.watched.is_some_and(|date| date > 0));
    assert_eq!(film.modified, 10, "the item's own date stays");
    loop {
        if let MirrorEvent::Changed { changes, .. } = events.recv().await.unwrap() {
            assert!(changes[&SyncKind::Movies].updated.contains("film"));
            break;
        }
    }
    mirror
        .set_movie_watched(lib(), "film", false)
        .await
        .unwrap();
    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    assert_eq!(film.watched, None);
    mirror
        .set_movie_progress(lib(), "film", 90_000)
        .await
        .unwrap();
    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    assert_eq!(film.progress, Some(90_000));
    assert!(film.progress_modified.is_some());

    let episode = mirror.episode(lib(), "showx1x2").await.unwrap().unwrap();
    mirror
        .set_episode_progress(lib(), &episode, 60_000)
        .await
        .unwrap();
    mirror
        .set_episode_watched(lib(), &episode, true)
        .await
        .unwrap();
    let episode = mirror.episode(lib(), "showx1x2").await.unwrap().unwrap();
    assert_eq!(episode.progress, Some(60_000));
    assert!(episode.watched.is_some());

    // Offline: refused, the copy unchanged.
    mirror.disconnect();
    assert!(mirror.set_movie_watched(lib(), "film", true).await.is_err());
    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    assert_eq!(film.watched, None);
}

#[tokio::test]
async fn refreshing_what_was_watched_brings_what_a_sync_misses() {
    // A library of photos has nothing to refresh, offline too.
    let photos = setup(vec![sample_library("lib")], |_| {}).await;
    photos.mirror.refresh_viewing(lib()).await.unwrap();

    let setup = setup(vec![catalog_library("movies")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    // Watched on another device: the server keeps it per user, `modified` stays.
    setup.fake.edit("lib", |library| {
        library.movies[0]["watched"] = json!(1234);
        library.movies[0]["progress"] = json!(5000);
    });
    mirror.refresh_viewing(lib()).await.unwrap();
    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    assert_eq!((film.watched, film.progress), (Some(1234), Some(5000)));
}
