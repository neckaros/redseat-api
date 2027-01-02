//! The mirror against a fake server holding small libraries in memory.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use serde_json::{Value, json};

mod cache;
mod edits;
mod elsewhere;
pub(crate) mod lock;

use super::*;
use crate::client::{ClientOptions, RedseatClient};
use crate::cloud::ServerToken;
use crate::transport::{EventRequest, RawEvent, RawEventStream, Request, Response, Transport};
use crate::types::deleted::RsDeleted;
use crate::types::element_type::ElementType;
use crate::types::media::{FileType, MediaItemReference, RsSort, SqlOrder};
use crate::types::{book::Book, episode::Episode, movie::Movie, person::Person, serie::Serie};

#[derive(Default, Clone)]
pub(crate) struct FakeLibrary {
    pub(crate) info: Value,
    pub(crate) medias: Vec<Value>,
    pub(crate) tags: Vec<Value>,
    pub(crate) people: Vec<Value>,
    pub(crate) series: Vec<Value>,
    pub(crate) movies: Vec<Value>,
    pub(crate) episodes: Vec<Value>,
    pub(crate) books: Vec<Value>,
    pub(crate) deleted: Vec<RsDeleted>,
    pub(crate) thumbs: HashMap<String, Vec<u8>>,
    /// The user's ratings (`RsMediaRating`), as `GET /ratings` lists them.
    pub(crate) ratings: Vec<Value>,
    /// How far the user is in medias (`RsMediaProgress`), as `GET /progresses` lists
    /// them.
    pub(crate) progresses: Vec<Value>,
    /// A live TV library's channels, as `GET /channels` lists them.
    pub(crate) channels: Vec<Value>,
}

impl FakeLibrary {
    /// A library with nothing in it, described by `info`.
    pub(crate) fn empty(info: Value) -> Self {
        FakeLibrary {
            info,
            ..Default::default()
        }
    }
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
    /// The requests of the `gated` library that waited at the gate, as they came.
    pub(crate) waited: Mutex<Vec<Request>>,
    /// Reads of this path are answered at once but returned once the gate opens:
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
    /// The search streams asked, in order.
    pub(crate) searches_asked: Mutex<Vec<EventRequest>>,
    /// Search streams stay open after their events, until [`Self::end_searches`].
    pub(crate) hold_searches: std::sync::atomic::AtomicBool,
    searches: Mutex<Vec<tokio::sync::mpsc::UnboundedSender<crate::Result<RawEvent>>>>,
    /// The next requests of the user's changes (every method but GET) fail in turn
    /// with these statuses; 0 is a lost connection, 1 one lost after the server made
    /// the change, 200 goes through.
    pub(crate) action_errors: Mutex<VecDeque<u16>>,
    /// Changes (every method but GET, and pings) of this path wait on `gate`, then are
    /// answered.
    pub(crate) held: Mutex<Option<String>>,
    /// Every request and event stream is refused with 401, as a server refusing the
    /// token; counted in `refused`.
    pub(crate) refuse: std::sync::atomic::AtomicBool,
    pub(crate) refused: std::sync::atomic::AtomicUsize,
    /// Every request and event stream fails as a lost network would.
    pub(crate) down: std::sync::atomic::AtomicBool,
    /// The base URL it gives (`http_base_url`), instead of `http://fake.test`: another
    /// address of the same server.
    pub(crate) base_url: Mutex<Option<String>>,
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

    /// Fails a request of `path` while the server is [`Self::down`] or refuses the
    /// token ([`Self::refuse`]).
    fn reachable(&self, path: &str) -> crate::Result<()> {
        use std::sync::atomic::Ordering;
        if self.down.load(Ordering::SeqCst) {
            return Err(crate::Error::Network {
                message: "the server is down".into(),
                path: Some(path.to_owned()),
            });
        }
        if self.refuse.load(Ordering::SeqCst) {
            self.refused.fetch_add(1, Ordering::SeqCst);
            return Err(crate::Error::from_status(401, Some(path), b""));
        }
        Ok(())
    }

    /// Goes down: requests fail as a lost network would, and the event stream closes.
    pub(crate) fn go_down(&self) {
        self.down.store(true, std::sync::atomic::Ordering::SeqCst);
        self.state.lock().unwrap().events = None;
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
    pub(crate) fn close_events(&self) {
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
        // The people import queue: empty, its changes come as `person_queue` events.
        if path.len() == 4 && path[2..] == ["people", "queue"] {
            return Ok(json_response(serde_json::json!([])));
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
                ["books", id, _] => (&mut library.books, (*id).to_owned()),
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
        // A title's rating, as the server keeps it: dated now.
        if request.method == crate::transport::Method::Patch && path.last() == Some(&"rating") {
            let Some(crate::transport::Body::Json(body)) = &request.body else {
                panic!("no body in {request:?}");
            };
            let library = (state.libraries.iter_mut())
                .find(|l| l.info["id"] == path[1])
                .unwrap();
            let kind = match path[2] {
                "movies" => "movie",
                "series" => "serie",
                "books" => "book",
                other => panic!("unexpected rating of {other}"),
            };
            let rating = json!({
                "type": kind, "refId": path[3], "userRef": "me",
                "rating": body["rating"], "modified": crate::client::now_ms(),
            });
            library
                .ratings
                .retain(|r| !(r["type"] == kind && r["refId"] == path[3]));
            library.ratings.push(rating.clone());
            return Ok(json_response(rating));
        }
        // The user's changes of medias, as the server applies them.
        if matches!(
            request.method,
            crate::transport::Method::Delete | crate::transport::Method::Patch
        ) && path.get(2) == Some(&"medias")
        {
            let Some(crate::transport::Body::Json(body)) = &request.body else {
                panic!("no body in {request:?}");
            };
            let library = (state.libraries.iter_mut())
                .find(|l| l.info["id"] == path[1])
                .unwrap();
            let ids: Vec<String> = serde_json::from_value(body["ids"].clone()).unwrap_or_default();
            let answer = match (&request.method, &path[3..]) {
                (crate::transport::Method::Delete, []) => {
                    let (removed, kept) = std::mem::take(&mut library.medias)
                        .into_iter()
                        .partition(|m| ids.contains(&item_id(m)));
                    library.medias = kept;
                    for media in &removed {
                        library.deleted.push(RsDeleted::new(
                            ElementType::Media,
                            item_id(media),
                            crate::client::now_ms(),
                        ));
                    }
                    Value::Array(removed)
                }
                (crate::transport::Method::Patch, []) => {
                    let update: crate::types::media::MediaForUpdate =
                        serde_json::from_value(body["update"].clone()).unwrap();
                    let next = library.medias.iter().map(modified).max().unwrap_or(0) + 1;
                    let mut updated = Vec::new();
                    for media in (library.medias.iter_mut()).filter(|m| ids.contains(&item_id(m))) {
                        update_media(media, &update);
                        media["modified"] = json!(next);
                        let mut answer = media.clone();
                        answer.as_object_mut().unwrap().remove("relations");
                        updated.push(answer);
                    }
                    Value::Array(updated)
                }
                (crate::transport::Method::Patch, [id, "progress"]) => {
                    let media = (library.medias.iter_mut())
                        .find(|m| item_id(m) == *id)
                        .ok_or_else(|| crate::Error::from_status(404, Some(&request.path), b""))?;
                    media["progress"] = body["progress"].clone();
                    json!({"mediaRef": id, "userRef": "u", "progress": body["progress"],
                        "modified": 1})
                }
                other => panic!("unexpected request {other:?}"),
            };
            return Ok(json_response(answer));
        }
        // A movie, a show, a tag or a channel changed, a title deleted.
        if request.method != crate::transport::Method::Get
            && let Some(library) = (state.libraries.iter_mut()).find(|l| l.info["id"] == path[1])
            && let Some(answer) = edits::change(library, request, &path[2..])
        {
            return answer.map(json_response);
        }
        // A book's update (`PATCH /books/:id`), as the server applies it: answered
        // with its relations. An empty series takes it out of its series.
        if request.method == crate::transport::Method::Patch
            && let ["books", id] = &path[2..]
        {
            let Some(crate::transport::Body::Json(body)) = &request.body else {
                panic!("no body in {request:?}");
            };
            let update: crate::types::book::BookForUpdate =
                serde_json::from_value(body.clone()).unwrap();
            let library = (state.libraries.iter_mut())
                .find(|l| l.info["id"] == path[1])
                .unwrap();
            let next = library.books.iter().map(modified).max().unwrap_or(0) + 1;
            let book = (library.books.iter_mut())
                .find(|b| item_id(b) == *id)
                .ok_or_else(|| crate::Error::from_status(404, Some(&request.path), b""))?;
            match update.serie_ref.as_deref() {
                Some("") => {
                    for field in ["serieRef", "volume", "chapter"] {
                        book.as_object_mut().unwrap().remove(field);
                    }
                }
                Some(serie) => {
                    book["serieRef"] = json!(serie);
                    if let Some(volume) = update.volume {
                        book["volume"] = json!(volume);
                    }
                }
                None => {}
            }
            // Its values, as the server sets them.
            let values = serde_json::to_value(crate::types::book::BookForUpdate {
                name: update.name.clone(),
                kind: update.kind.clone(),
                chapter: update.chapter,
                year: update.year,
                overview: update.overview.clone(),
                lang: update.lang.clone(),
                isbn13: update.isbn13.clone(),
                airdate: update.airdate,
                pages: update.pages,
                original: update.original.clone(),
                openlibrary_edition_id: update.openlibrary_edition_id.clone(),
                openlibrary_work_id: update.openlibrary_work_id.clone(),
                google_books_volume_id: update.google_books_volume_id.clone(),
                asin: update.asin.clone(),
                otherids: update.otherids.clone(),
                volume: update.volume.filter(|_| update.serie_ref.is_none()),
                ..Default::default()
            })
            .unwrap();
            for (field, value) in values.as_object().unwrap() {
                if !value.is_null() && !field.ends_with("Lookup") {
                    book[field] = value.clone();
                }
            }
            update_media(
                book,
                &crate::types::media::MediaForUpdate {
                    add_tags: update.add_tags.clone(),
                    remove_tags: update.remove_tags.clone(),
                    add_people: update.add_people.clone(),
                    remove_people: update.remove_people.clone(),
                    ..Default::default()
                },
            );
            book["modified"] = json!(next);
            return Ok(json_response(book.clone()));
        }
        // A person's update (`PATCH /people/:id`), as the server applies it: answered
        // with the person.
        if request.method == crate::transport::Method::Patch
            && let ["people", id] = &path[2..]
        {
            let Some(crate::transport::Body::Json(body)) = &request.body else {
                panic!("no body in {request:?}");
            };
            let update: crate::types::person::PersonForUpdate =
                serde_json::from_value(body.clone()).unwrap();
            let library = (state.libraries.iter_mut())
                .find(|l| l.info["id"] == path[1])
                .unwrap();
            let next = library.people.iter().map(modified).max().unwrap_or(0) + 1;
            let stored = (library.people.iter_mut())
                .find(|p| item_id(p) == *id)
                .ok_or_else(|| crate::Error::from_status(404, Some(&request.path), b""))?;
            let mut person: Person = serde_json::from_value(stored.clone()).unwrap();
            update_person(&mut person, update);
            person.modified = next as u64;
            *stored = to_value(&person);
            return Ok(json_response(stored.clone()));
        }
        // A URL read into a link: none of the fake's plugins knows one, so a `link`.
        if path.get(2..) == Some(&["plugins", "url", "parse"][..]) {
            let url = param(request, "url").unwrap_or_default();
            return Ok(json_response(
                json!({"platform": "link", "type": null, "id": url}),
            ));
        }
        // A person, tag, series, movie or book created: kept with a new id.
        if request.method == crate::transport::Method::Post
            && let [kind @ ("people" | "tags" | "series" | "movies" | "books")] = &path[2..]
        {
            let Some(crate::transport::Body::Json(body)) = &request.body else {
                panic!("no body in {request:?}");
            };
            let library = (state.libraries.iter_mut())
                .find(|l| l.info["id"] == path[1])
                .unwrap();
            let name = body["name"].as_str().unwrap().to_owned();
            let id = format!("new-{kind}-{}", name.len());
            let (items, item) = match *kind {
                "people" => (
                    &mut library.people,
                    to_value(Person {
                        id: id.clone(),
                        name,
                        modified: 50,
                        ..Default::default()
                    }),
                ),
                "tags" => {
                    let mut item = tag(&id, None, 50);
                    item["name"] = json!(name);
                    (&mut library.tags, item)
                }
                "series" => (&mut library.series, serie(&id, &name, 50)),
                "movies" => (
                    &mut library.movies,
                    to_value(Movie {
                        id: id.clone(),
                        name,
                        modified: 50,
                        ..Default::default()
                    }),
                ),
                _ => (
                    &mut library.books,
                    to_value(Book {
                        id: id.clone(),
                        name,
                        modified: 50,
                        ..Default::default()
                    }),
                ),
            };
            items.push(item.clone());
            return Ok(json_response(item));
        }
        let library = state
            .libraries
            .iter()
            .find(|l| l.info["id"] == path[1])
            .ok_or_else(|| crate::Error::from_status(404, Some(&request.path), b""))?;
        let value = match &path[2..] {
            ["tags"] => list(&library.tags, request),
            ["tags", id] => (library.tags.iter())
                .find(|t| item_id(t) == *id)
                .cloned()
                .unwrap_or(Value::Null),
            ["channels", id] => (library.channels.iter())
                .find(|c| item_id(c) == *id)
                .cloned()
                .ok_or_else(|| crate::Error::from_status(404, Some(&request.path), b""))?,
            ["people"] => list(&library.people, request),
            ["people", id] => (library.people.iter())
                .find(|p| item_id(p) == *id)
                .cloned()
                .ok_or_else(|| crate::Error::from_status(404, Some(&request.path), b""))?,
            ["series"] => list(&library.series, request),
            ["movies"] => list(&library.movies, request),
            ["series", "episodes"] => list(&library.episodes, request),
            ["books"] => list(&library.books, request),
            ["channels"] => list(&library.channels, request),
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
            // All at once, by date, the newest first unless asked, as the server lists them.
            [kind @ ("ratings" | "progresses")] => {
                let after = param(request, "after").and_then(|v| v.parse::<i64>().ok());
                let values = match *kind {
                    "ratings" => &library.ratings,
                    _ => &library.progresses,
                };
                let mut values: Vec<Value> = (values.iter())
                    .filter(|r| param(request, "type").is_none_or(|kind| r["type"] == kind))
                    .filter(|r| after.is_none_or(|after| r["modified"].as_i64() > Some(after)))
                    .cloned()
                    .collect();
                values.sort_by_key(|r| r["modified"].as_i64());
                if param(request, "order") != Some("ASC") {
                    values.reverse();
                }
                Value::Array(values)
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
                kind @ ("medias" | "people" | "series" | "movies" | "books" | "channels"),
                id,
                "image",
            ]
            | [kind @ "series", id, "seasons", _, "episodes", _, "image"] => {
                // A portrait or a poster is in `thumbs` as `person.<id>` or `serie.<id>`,
                // a movie's image as `movie.<id>.<type>`, a book's cover as `book.<id>`, an episode's still as
                // `episode.<serie>.<season>.<number>`.
                let key = match (*kind, &path[2..]) {
                    ("series", [_, _, "seasons", season, _, number, _]) => {
                        format!("episode.{id}.{season}.{number}")
                    }
                    ("people", _) => format!("person.{id}"),
                    ("series", _) => format!("serie.{id}"),
                    ("books", _) => format!("book.{id}"),
                    ("channels", _) => format!("channel.{id}"),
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
        let base = self.base_url.lock().unwrap().clone();
        Some(base.unwrap_or_else(|| "http://fake.test".into()))
    }

    /// A streamed body (a file sent) is read whole, then answered as a request with
    /// it as its bytes.
    async fn send_stream(
        &self,
        mut request: Request,
        body: crate::transport::StreamBody,
    ) -> crate::Result<Response> {
        use futures_util::StreamExt as _;
        let mut data = Vec::new();
        let mut chunks = body.chunks;
        while let Some(chunk) = chunks.next().await {
            data.extend(chunk?);
        }
        assert_eq!(data.len() as u64, body.length, "the length sent");
        request.body = Some(crate::transport::Body::Bytes {
            content_type: body.content_type,
            data,
        });
        self.request(request).await
    }

    async fn request(&self, request: Request) -> crate::Result<Response> {
        self.reachable(&request.path)?;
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
        if request.method != crate::transport::Method::Get
            && !request.path.starts_with("/users/")
            && let Some(status) =
                (self.action_errors.lock().unwrap().pop_front()).filter(|status| *status != 200)
        {
            if status == 1 {
                let _ = self.answer(&request);
            } else {
                self.state.lock().unwrap().requests.push(request.clone());
            }
            return Err(match status {
                0 | 1 => crate::Error::Network {
                    message: "connection lost".into(),
                    path: Some(request.path.clone()),
                },
                status => crate::Error::from_status(
                    status,
                    Some(&request.path),
                    br#"{"message": "refused"}"#,
                ),
            });
        }
        let held = self.held.lock().unwrap().clone();
        if (request.method != crate::transport::Method::Get || request.path == "/ping")
            && held.as_deref() == Some(request.path.as_str())
        {
            let _open = self.gate.lock().await;
        }
        let late = self.late.lock().unwrap().clone();
        if request.method == crate::transport::Method::Get
            && late.as_deref() == Some(request.path.as_str())
        {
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
            self.waited.lock().unwrap().push(request.clone());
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
        self.reachable(&request.path)?;
        if request.path.ends_with("/searchstream") {
            self.searches_asked.lock().unwrap().push(request);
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

/// Applies a person's update as the server does: all the other names (or links)
/// replaced, then those added (once), then those removed; a pasted URL becomes a
/// `link`.
fn update_person(person: &mut Person, mut update: crate::types::person::PersonForUpdate) {
    fn lists<T: PartialEq>(
        list: &mut Option<Vec<T>>,
        replace: Option<Vec<T>>,
        add: Option<Vec<T>>,
        remove: Option<Vec<T>>,
    ) {
        if replace.is_some() {
            *list = replace;
        }
        if let Some(add) = add {
            let list = list.get_or_insert_with(Vec::new);
            for value in add {
                if !list.contains(&value) {
                    list.push(value);
                }
            }
        }
        if let (Some(remove), Some(list)) = (remove, list.as_mut()) {
            list.retain(|value| !remove.contains(value));
        }
    }
    if let Some(name) = update.name {
        person.name = name;
    }
    person.kind = update.kind.or(person.kind.take());
    person.bio = update.bio.or(person.bio.take());
    person.birthday = update.birthday.or(person.birthday);
    person.death = update.death.or(person.death);
    person.gender = update.gender.or(person.gender.take());
    person.country = update.country.or(person.country.take());
    person.imdb = update.imdb.or(person.imdb.take());
    person.slug = update.slug.or(person.slug.take());
    person.tmdb = update.tmdb.or(person.tmdb);
    person.trakt = update.trakt.or(person.trakt);
    person.otherids = update.otherids.or(person.otherids.take());
    lists(&mut person.tags, None, update.add_tags, update.remove_tags);
    lists(
        &mut person.alt,
        update.alt,
        update.add_alts,
        update.remove_alts,
    );
    if let Some(url) = update.add_social_url.take() {
        let link = rs_plugin_common_interfaces::url::RsLink {
            platform: "link".into(),
            id: url,
            ..Default::default()
        };
        update.add_socials.get_or_insert_with(Vec::new).push(link);
    }
    lists(
        &mut person.socials,
        update.socials,
        update.add_socials,
        update.remove_socials,
    );
}

/// Applies a media update to a media of the fake server, as the server does.
fn update_media(media: &mut Value, update: &crate::types::media::MediaForUpdate) {
    if let Some(name) = &update.name {
        media["name"] = json!(name);
    }
    if let Some(rating) = update.rating {
        media["rating"] = json!(rating);
    }
    if let Some(description) = &update.description {
        media["description"] = json!(description);
    }
    if let Some(created) = update.created {
        media["created"] = json!(created);
    }
    if let (Some(lat), Some(long)) = (update.lat, update.long) {
        (media["lat"], media["long"]) = (json!(lat), json!(long));
    }
    if !media["relations"].is_object() {
        media["relations"] = json!({});
    }
    let relations = &mut media["relations"];
    if let Some(movie) = &update.movie {
        relations["movies"] = json!([movie]);
    }
    if let Some(book) = &update.book {
        relations["books"] = json!([book]);
    }
    let mut references = |field: &str,
                          add: &Option<Vec<crate::types::media::MediaItemReference>>,
                          remove: &Option<Vec<String>>| {
        let mut list: Vec<Value> = relations[field].as_array().cloned().unwrap_or_default();
        for reference in add.iter().flatten() {
            if !list.iter().any(|r| r["id"] == reference.id.as_str()) {
                list.push(to_value(reference));
            }
        }
        list.retain(|r| !remove.iter().flatten().any(|id| r["id"] == id.as_str()));
        relations[field] = Value::Array(list);
    };
    references("tags", &update.add_tags, &update.remove_tags);
    references("people", &update.add_people, &update.remove_people);
    let mut series: Vec<Value> = relations["series"].as_array().cloned().unwrap_or_default();
    for serie in update.add_series.iter().flatten() {
        series.push(to_value(serie));
    }
    series.retain(|s| {
        !update
            .remove_series
            .iter()
            .flatten()
            .any(|r| s["id"] == r.id.as_str())
    });
    relations["series"] = Value::Array(series);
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

pub(crate) fn serie(id: &str, name: &str, modified: u64) -> Value {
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
        ratings: Vec::new(),
        progresses: Vec::new(),
        channels: Vec::new(),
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
pub(crate) async fn sync_again(mirror: &Mirror, library: &str) {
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
    // And reads the server's in a sync, over before the next step.
    mirror.wait_idle().await;

    // Missed while the stream is down: the reconnection catches up.
    let before = synced_at(mirror, "lib");
    setup.fake.close_events();
    setup
        .fake
        .edit("lib", |l| l.medias.push(media("missed", 3000, json!({}))));
    synced(mirror, "lib", before).await;
    until("the reconnection", async || setup.fake.has_event_stream()).await;
    assert!(mirror.media(lib(), "missed").await.unwrap().is_some());
    until("connected", async || {
        mirror.status().connection == ConnectionState::Connected
    })
    .await;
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
    let data = inner
        .thumbs
        .read("lib", "m1", &record.version)
        .await
        .unwrap();
    assert_eq!(data, record.version.repeat(4096).into_bytes());
    assert_eq!(record.size, data.len() as u64);
    // The other version's file went with its record.
    let folder = setup.path.parent().unwrap().join("thumbs").join("lib");
    assert_eq!(files_in(&folder), [format!("m1-{}", record.version)]);
}

/// The names of the files in a folder, sorted.
fn files_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .map(|entries| {
            (entries.flatten())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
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
    // Where a media is: the position it is read at.
    let position = |query: MediaQuery, id: &'static str| async move {
        mirror.media_position(lib(), &query, id).await.unwrap()
    };
    assert_eq!(position(by_name.clone(), "p21").await, Some(3));
    assert_eq!(position(by_name.clone(), "p20").await, Some(4));
    assert_eq!(position(MediaQuery::default(), "p21").await, Some(0));
    assert_eq!(position(MediaQuery::default(), "m1").await, Some(24));
    assert_eq!(position(MediaQuery::default(), "missing").await, None);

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
    // One the filters leave out has no position.
    assert_eq!(position(confident.clone(), "m1").await, Some(0));
    assert_eq!(position(confident.clone(), "m2").await, None);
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
    assert!(thumbs.join("m1-0_10").exists());
    assert!(!thumbs.join("m2-0_10").exists());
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
    let portrait = ItemImage::from(&alice);
    assert_eq!(
        mirror.item_image(lib(), &portrait).await.unwrap(),
        Some(vec![7u8; 5])
    );
    assert_eq!(
        mirror.item_image(lib(), &portrait).await.unwrap(),
        Some(vec![7u8; 5])
    );
    assert_eq!(image_requests(), 1);
    // A person has one portrait: asked without a kind, as the web app does.
    let asked = setup.fake.requests();
    let asked = (asked.iter().find(|r| r.path.ends_with("/image"))).unwrap();
    assert!(
        !asked.query.iter().any(|(k, _)| k == "type"),
        "{:?}",
        asked.query
    );

    // None on the server: asked once, never again for that version.
    let show = mirror.serie(lib(), "show").await.unwrap().unwrap().item;
    assert_eq!(
        mirror
            .item_image(lib(), &ItemImage::from(&show))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        mirror
            .item_image(lib(), &ItemImage::from(&show))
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
            .item_image(lib(), &ItemImage::from(&posted))
            .await
            .unwrap(),
        None
    );
    assert_eq!(image_requests(), 3);

    // Offline, the cached one is still read.
    mirror.disconnect();
    assert_eq!(
        mirror.item_image(lib(), &portrait).await.unwrap(),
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
            .item_image(lib(), &ItemImage::from(&show))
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
    assert!(!thumbs.join("m1-0_10").exists());
    // And it still answers without asking.
    let asked = image_requests();
    assert_eq!(
        mirror
            .item_image(lib(), &ItemImage::from(&show))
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
    let name = format!("thumbs/lib/e1-0_{}", encrypted.len());
    let on_disk = std::fs::read(setup.path.parent().unwrap().join(name)).unwrap();
    assert_eq!(on_disk, encrypted);
    // Its file holds the encrypted bytes: no path for it.
    assert_eq!(mirror.thumb_file(lib(), &e1).await.unwrap(), None);
    assert_eq!(
        mirror
            .cached_thumb_files(lib(), std::slice::from_ref(&e1))
            .await
            .unwrap(),
        [None]
    );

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

fn image_requests(fake: &FakeServer) -> usize {
    (fake.requests().iter())
        .filter(|r| r.path.ends_with("/image"))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_thumbnail_version_is_a_new_file_and_the_old_one_goes() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let m1 = mirror.media(lib(), "m1").await.unwrap().unwrap().item;

    // Asked at once by several callers: downloaded once.
    let asked = (0..8).map(|_| mirror.thumb_file(lib(), &m1));
    let files = futures_util::future::join_all(asked).await;
    let first = files[0].as_ref().unwrap().clone().unwrap();
    assert!(
        files
            .iter()
            .all(|f| f.as_ref().unwrap().as_ref() == Some(&first))
    );
    assert_eq!(image_requests(&setup.fake), 1);
    assert!(first.ends_with("thumbs/lib/m1-0_10"), "{first:?}");
    assert_eq!(std::fs::read(&first).unwrap(), vec![1u8; 10]);
    // From the cache now, bytes too.
    assert_eq!(
        mirror.thumb_file(lib(), &m1).await.unwrap(),
        Some(first.clone())
    );
    assert_eq!(mirror.thumb(lib(), &m1).await.unwrap(), vec![1u8; 10]);
    assert_eq!(image_requests(&setup.fake), 1);

    // A new thumbnail: a new file, the older one removed.
    let mut changed = m1.clone();
    changed.thumbv = Some(2);
    let second = mirror.thumb_file(lib(), &changed).await.unwrap().unwrap();
    assert_eq!(image_requests(&setup.fake), 2);
    assert!(second.ends_with("thumbs/lib/m1-2_10"), "{second:?}");
    assert!(second.exists());
    assert!(!first.exists());
    assert_eq!(mirror.thumb(lib(), &changed).await.unwrap(), vec![1u8; 10]);
    assert_eq!(image_requests(&setup.fake), 2);
    assert_eq!(mirror.thumbs_size().await.unwrap(), 10);

    // A file removed behind the mirror's back is fetched again.
    std::fs::remove_file(&second).unwrap();
    assert_eq!(
        mirror
            .cached_thumb_files(lib(), std::slice::from_ref(&changed))
            .await
            .unwrap(),
        [None]
    );
    let again = mirror.thumb_file(lib(), &changed).await.unwrap();
    assert_eq!(again, Some(second));
    assert_eq!(image_requests(&setup.fake), 3);
}

#[tokio::test]
async fn cached_thumb_files_reads_a_page_without_fetching() {
    let setup = setup(vec![sample_library("lib")], |o| o.thumbs_limit = 25).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let media = async |id: &str| mirror.media(lib(), id).await.unwrap().unwrap().item;
    let (m1, m2, m3) = (media("m1").await, media("m2").await, media("m3").await);

    mirror.thumb(lib(), &m1).await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let p2 = mirror.thumb_file(lib(), &m2).await.unwrap().unwrap();
    let p1 = p2.with_file_name("m1-0_10");
    let mut stale = m2.clone();
    stale.thumbv = Some(5);
    let page = [m1.clone(), stale, m3.clone(), m2.clone()];
    assert_eq!(
        mirror.cached_thumb_files(lib(), &page).await.unwrap(),
        [Some(p1.clone()), None, None, Some(p2.clone())]
    );
    assert_eq!(mirror.cached_thumb_files(lib(), &[]).await.unwrap(), []);
    // Nothing fetched.
    assert_eq!(image_requests(&setup.fake), 2);

    // A read marks them used: m1, read last, stays past the limit; m2 goes.
    tokio::time::sleep(Duration::from_millis(5)).await;
    mirror
        .cached_thumb_files(lib(), std::slice::from_ref(&m1))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    mirror.thumb(lib(), &m3).await.unwrap();
    assert!(p1.exists());
    assert!(!p2.exists());
    assert_eq!(
        mirror.cached_thumb_files(lib(), &[m2, m1]).await.unwrap(),
        [None, Some(p1)]
    );
}

#[tokio::test]
async fn clears_the_thumbnails_of_an_open_mirror() {
    let mut library = sample_library("lib");
    library.thumbs.insert("person.alice".into(), vec![7u8; 5]);
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let m1 = mirror.media(lib(), "m1").await.unwrap().unwrap().item;
    let alice = mirror.person(lib(), "alice").await.unwrap().unwrap();
    let file = mirror.thumb_file(lib(), &m1).await.unwrap().unwrap();
    (mirror.item_image(lib(), &ItemImage::from(&alice)))
        .await
        .unwrap();
    assert_eq!(mirror.thumbs_size().await.unwrap(), 15);

    mirror.clear_thumbs().await.unwrap();
    assert_eq!(mirror.thumbs_size().await.unwrap(), 0);
    assert!(!file.exists());
    assert_eq!(
        files_in(&setup.path.parent().unwrap().join("thumbs/lib")),
        Vec::<String>::new()
    );
    assert_eq!(
        mirror
            .cached_thumb_files(lib(), std::slice::from_ref(&m1))
            .await
            .unwrap(),
        [None]
    );
    // Asked again, fetched again.
    assert_eq!(mirror.thumb_file(lib(), &m1).await.unwrap(), Some(file));
    assert_eq!(
        (mirror.item_image(lib(), &ItemImage::from(&alice)))
            .await
            .unwrap(),
        Some(vec![7u8; 5])
    );
    assert_eq!(image_requests(&setup.fake), 4);
}

#[tokio::test]
async fn removes_the_unversioned_thumbnails_of_an_older_mirror_at_open() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    setup.mirror.connect(server_api(setup.fake.clone()));
    synced(&setup.mirror, "lib", None).await;
    let m1 = setup.mirror.media(lib(), "m1").await.unwrap().unwrap().item;
    setup.mirror.thumb(lib(), &m1).await.unwrap();
    let Setup {
        _dir,
        path,
        fake,
        mirror,
    } = setup;
    mirror.disconnect();
    drop(mirror);
    // The aborted tasks let go of the database.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // As an older mirror left it: schema 4, a file named by the media alone, and its
    // record.
    let folder = path.parent().unwrap().join("thumbs").join("lib");
    std::fs::rename(folder.join("m1-0_10"), folder.join("m1")).unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(super::sqlite::UNDO_MIGRATIONS_6_TO_13)
        .unwrap();
    conn.pragma_update(None, "user_version", 4).unwrap();
    drop(conn);

    let mirror = Mirror::open(MirrorOptions::new(&path)).await.unwrap();
    assert_eq!(mirror.thumbs_size().await.unwrap(), 0);
    assert!(!folder.join("m1").exists());
    // Fetched again under its versioned name.
    mirror.connect(server_api(fake.clone()));
    synced(&mirror, "lib", None).await;
    let file = mirror.thumb_file(lib(), &m1).await.unwrap().unwrap();
    assert_eq!(files_in(&folder), ["m1-0_10"]);
    assert_eq!(std::fs::read(file).unwrap(), vec![1u8; 10]);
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

    async fn clear(&self) {
        self.0.lock().unwrap().clear();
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
    let key = ("lib".to_owned(), "m1-0_10".to_owned());
    assert_eq!(thumbs.0.lock().unwrap().get(&key), Some(&vec![1u8; 10]));
    // Without files, no paths.
    assert_eq!(mirror.thumb_file(lib(), &m1).await.unwrap(), None);
    assert_eq!(
        mirror
            .cached_thumb_files(lib(), std::slice::from_ref(&m1))
            .await
            .unwrap(),
        [None]
    );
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
pub(crate) fn catalog_library(kind: &str) -> FakeLibrary {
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
    let film_image = ItemImage::from(&film);
    let backdrop = || mirror.artwork(lib(), &film_image, ImageType::Background, None);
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
            .item_image(lib(), &ItemImage::from(&film))
            .await
            .unwrap(),
        None
    );
    assert_eq!(image_requests().len(), 2);

    let episode = mirror.episode(lib(), "showx1x2").await.unwrap().unwrap();
    let still = mirror
        .artwork(
            lib(),
            &ItemImage::from(&episode),
            ImageType::Still,
            Some(ImageSize::Small),
        )
        .await
        .unwrap();
    assert_eq!(still, Some(vec![2u8; 4]));
    // Without a still of its own it is the series' card: a new card is a new image.
    let episode_image = ItemImage::from(&episode);
    let still = || {
        mirror.artwork(
            lib(),
            &episode_image,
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
    let item = ItemImage::from(&with_poster);
    (mirror.artwork(lib(), &item, ImageType::Background, None))
        .await
        .unwrap();
    assert_eq!(image_requests().len(), before + 1);
}

#[tokio::test]
async fn artwork_files_are_the_cached_images_by_path() {
    let mut library = catalog_library("shows");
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
    let fake = &setup.fake;

    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    let image = ItemImage::from(&film);
    let backdrop = ArtworkRequest {
        item: image.clone(),
        kind: ImageType::Background,
        size: None,
    };
    let poster = ArtworkRequest {
        item: image.clone(),
        kind: ImageType::Poster,
        size: Some(ImageSize::Thumb),
    };
    let both = [backdrop.clone(), poster.clone()];
    assert_eq!(
        mirror.cached_artwork_files(lib(), &both).await.unwrap(),
        [None, None]
    );
    assert_eq!(image_requests(fake), 0, "nothing fetched");

    let file = (mirror.artwork_file(lib(), &image, ImageType::Background, None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), [1u8; 4]);
    let again = mirror.artwork_file(lib(), &image, ImageType::Background, None);
    assert_eq!(again.await.unwrap(), Some(file.clone()));
    assert_eq!(image_requests(fake), 1, "cached");
    // The server has no poster: none, and not asked again.
    for _ in 0..2 {
        let none = mirror.artwork_file(lib(), &image, ImageType::Poster, Some(ImageSize::Thumb));
        assert_eq!(none.await.unwrap(), None);
    }
    assert_eq!(image_requests(fake), 2);
    assert_eq!(
        mirror.cached_artwork_files(lib(), &both).await.unwrap(),
        [Some(file.clone()), None]
    );
    // The bytes' cache and the files' are one.
    let bytes = mirror.artwork(lib(), &image, ImageType::Background, None);
    assert_eq!(bytes.await.unwrap(), Some(vec![1u8; 4]));
    assert_eq!(image_requests(fake), 2);

    // A new image on the server: the cached one is outdated.
    let mut newer = film.clone();
    newer.backgroundv = 4;
    let outdated = ArtworkRequest {
        item: ItemImage::from(&newer),
        ..backdrop.clone()
    };
    assert_eq!(
        mirror
            .cached_artwork_files(lib(), &[outdated])
            .await
            .unwrap(),
        [None]
    );

    // An episode's still is versioned with its series' card, read with the request.
    let episode = mirror.episode(lib(), "showx1x2").await.unwrap().unwrap();
    let still = ArtworkRequest {
        item: ItemImage::from(&episode),
        kind: ImageType::Still,
        size: Some(ImageSize::Small),
    };
    let fetched = mirror.artwork_file(lib(), &still.item, ImageType::Still, Some(ImageSize::Small));
    let fetched = fetched.await.unwrap().unwrap();
    assert_eq!(std::fs::read(&fetched).unwrap(), [2u8; 4]);
    assert_eq!(
        (mirror.cached_artwork_files(lib(), &[still.clone(), backdrop.clone()]))
            .await
            .unwrap(),
        [Some(fetched), Some(file.clone())]
    );
    setup.fake.edit("lib", |l| {
        l.series[0]["cardv"] = json!(5);
        l.series[0]["modified"] = json!(20);
    });
    sync_again(mirror, "lib").await;
    assert_eq!(
        mirror.cached_artwork_files(lib(), &[still]).await.unwrap(),
        [None],
        "a new card of its series"
    );

    // Its file gone: none.
    std::fs::remove_file(&file).unwrap();
    assert_eq!(
        mirror
            .cached_artwork_files(lib(), &[backdrop])
            .await
            .unwrap(),
        [None]
    );
}

#[tokio::test]
async fn artwork_files_are_none_in_an_encrypted_library() {
    let mut library = catalog_library("movies");
    library.info["crypt"] = json!(true);
    library
        .thumbs
        .insert("movie.film.background".into(), vec![1u8; 4]);
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    let image = ItemImage::from(&film);
    let file = mirror.artwork_file(lib(), &image, ImageType::Background, None);
    assert_eq!(file.await.unwrap(), None);
    // Cached for its bytes, it still has no file to show.
    let bytes = mirror.artwork(lib(), &image, ImageType::Background, None);
    assert_eq!(bytes.await.unwrap(), Some(vec![1u8; 4]));
    let request = ArtworkRequest {
        item: image,
        kind: ImageType::Background,
        size: None,
    };
    assert_eq!(
        mirror
            .cached_artwork_files(lib(), &[request])
            .await
            .unwrap(),
        [None]
    );
}

#[tokio::test]
async fn file_links_say_which_movies_and_episodes_have_a_file() {
    // m3, a photo, is linked to the film and to S1E2: no file of theirs. m4 is a video
    // of S1E1, m5 one of the film.
    let with_videos = |kind: &str| {
        let mut library = catalog_library(kind);
        let mut video = media(
            "m4",
            400,
            json!({"series": [{"id": "show", "season": 1, "episode": 1}]}),
        );
        video["type"] = json!("video");
        video["mimetype"] = json!("video/mp4");
        library.medias.push(video);
        let mut video = media("m5", 500, json!({"movies": ["film"]}));
        video["type"] = json!("video");
        library.medias.push(video);
        library
    };
    let setup = setup(vec![with_videos("other")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let links = mirror.file_links(lib()).await.unwrap();
    assert_eq!(links.movies, HashSet::from(["film".to_owned()]));
    assert!(links.has_episode("show", 1, 1));
    assert!(!links.has_episode("show", 1, 2) && !links.has_episode("other", 1, 1));

    // A shows library reads only its episodes' links, a movies library its movies'.
    for (kind, movies, episodes) in [("shows", false, true), ("movies", true, false)] {
        let setup = self::setup(vec![with_videos(kind)], |_| {}).await;
        let mirror = &setup.mirror;
        mirror.connect(server_api(setup.fake.clone()));
        synced(mirror, "lib", None).await;
        let links = mirror.file_links(lib()).await.unwrap();
        assert_eq!(links.movies.contains("film"), movies, "{kind}");
        assert_eq!(links.has_episode("show", 1, 1), episodes, "{kind}");
    }
}

#[tokio::test]
async fn file_links_give_each_book_its_files_and_how_far_the_user_read() {
    let mut library = catalog_library("books");
    library
        .medias
        .push(media("m4", 400, json!({"books": ["book"]})));
    library.medias[3]["progress"] = json!(42);
    library.medias[3]["pages"] = json!(310);
    library
        .medias
        .push(media("m5", 500, json!({"books": ["book"]})));
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let links = mirror.file_links(lib()).await.unwrap();
    let mut files = links.books["book"].clone();
    files.sort_by(|a, b| a.media.cmp(&b.media));
    assert_eq!(files.len(), 2, "{files:?}");
    assert_eq!(
        (files[0].media.as_str(), files[0].progress, files[0].pages),
        ("m4", Some(42), Some(310))
    );
    assert_eq!((files[1].progress, files[1].pages), (None, None));
    assert_eq!(links.books.len(), 1, "only books with a file");
}

#[tokio::test]
async fn a_books_cover_is_cached_until_the_book_changes() {
    let mut library = catalog_library("books");
    library.thumbs.insert("book.book".into(), vec![7u8; 4]);
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let covers = || {
        (setup.fake.requests().into_iter())
            .filter(|r| r.path == "/libraries/lib/books/book/image")
            .count()
    };
    let mut book = mirror.book(lib(), "book").await.unwrap().unwrap().item;
    for _ in 0..2 {
        let cover = mirror.item_image(lib(), &ItemImage::from(&book)).await;
        assert_eq!(cover.unwrap(), Some(vec![7u8; 4]));
    }
    assert_eq!(covers(), 1, "cached");
    book.modified += 1;
    (mirror.item_image(lib(), &ItemImage::from(&book)).await).unwrap();
    assert_eq!(covers(), 2, "a changed book is asked again");
}

#[tokio::test]
async fn a_book_marked_read_goes_to_the_server_then_the_copy() {
    let setup = setup(vec![catalog_library("books")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    mirror.set_book_watched(lib(), "book", true).await.unwrap();
    let book = mirror.book(lib(), "book").await.unwrap().unwrap().item;
    let date = book.watched.unwrap();
    assert!(date > 0);
    assert_eq!(book.modified, 10, "the item's own date stays");
    until("the change is sent", async || {
        mirror.pending(None).total() == 0
    })
    .await;
    setup.fake.edit("lib", |library| {
        assert_eq!(library.books[0]["watched"], date);
    });

    // Discarded while offline: the copy has it unread again.
    mirror.disconnect();
    mirror.set_book_watched(lib(), "book", false).await.unwrap();
    let book = mirror.book(lib(), "book").await.unwrap().unwrap().item;
    assert_eq!(book.watched, None);
    let action = mirror.actions(None).pop().unwrap();
    assert_eq!(action.action.describe(), "Mark book as unread");
    mirror.discard(action.id).await.unwrap();
    let book = mirror.book(lib(), "book").await.unwrap().unwrap().item;
    assert_eq!(book.watched, Some(date), "put back");
}

#[tokio::test]
async fn a_book_s_tags_people_and_series_change_in_the_copy_then_on_the_server() {
    let setup = setup(vec![catalog_library("books")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let reference = |id: &str| MediaItemReference {
        id: id.into(),
        conf: None,
        model: None,
    };
    let book = "book".to_owned();
    let ids = |list: &Option<Vec<MediaItemReference>>| -> Vec<String> {
        list.iter().flatten().map(|r| r.id.clone()).collect()
    };

    mirror
        .queue(
            lib(),
            vec![
                Action::BookAddTags {
                    book: book.clone(),
                    tags: vec![reference("cats"), reference("dogs")],
                },
                Action::BookAddPeople {
                    book: book.clone(),
                    people: vec![reference("alice")],
                },
                Action::BookSerie {
                    book: book.clone(),
                    serie: Some("show".into()),
                    volume: Some(2.0),
                },
            ],
        )
        .await
        .unwrap();
    // In the copy at once.
    let copy = mirror.book(lib(), "book").await.unwrap().unwrap();
    let relations = copy.relations.clone().unwrap();
    assert_eq!(ids(&relations.tags), ["cats", "dogs"]);
    assert_eq!(ids(&relations.people), ["alice"]);
    assert_eq!(copy.item.serie_ref.as_deref(), Some("show"));
    assert_eq!(copy.item.volume, Some(2.0));
    // Then on the server, one update each.
    until("the changes are sent", async || {
        mirror.pending(None).total() == 0
    })
    .await;
    setup.fake.edit("lib", |library| {
        let stored = &library.books[0];
        assert_eq!(stored["serieRef"], "show");
        assert_eq!(stored["volume"], 2.0);
        assert_eq!(stored["relations"]["tags"].as_array().unwrap().len(), 2);
        assert_eq!(stored["relations"]["people"][0]["id"], "alice");
    });
    // The server's answer is in the copy, with its date: a sync page read before the
    // change cannot undo it once its action is gone.
    let mut answered = 0;
    setup.fake.edit("lib", |library| {
        answered = library.books[0]["modified"].as_u64().unwrap();
    });
    let copy = mirror.book(lib(), "book").await.unwrap().unwrap();
    assert_eq!(copy.item.modified, answered, "the answer written");
    assert_eq!(ids(&copy.relations.unwrap().tags), ["cats", "dogs"]);

    // The server's event after an update has no relations: the copy keeps its own,
    // with a change of the user's still waiting made again.
    *setup.fake.held.lock().unwrap() = Some("/libraries/lib/books/book".into());
    let gate = setup.fake.gate.lock().await;
    mirror
        .queue(
            lib(),
            vec![Action::BookRemoveTags {
                book: book.clone(),
                tags: vec!["dogs".into()],
            }],
        )
        .await
        .unwrap();
    until("the removal is sent", async || {
        mirror.actions(None)[0].status == ActionStatus::Sending
    })
    .await;
    let mut renamed = setup.fake.state.lock().unwrap().libraries[0].books[0].clone();
    renamed.as_object_mut().unwrap().remove("relations");
    renamed["name"] = json!("Book renamed");
    renamed["modified"] = json!(1000);
    setup.fake.send_event(
        "books",
        "books",
        json!({"library": "lib", "books": [{"action": "updated", "book": renamed}]}),
    );
    until("the renamed book", async || {
        let book = mirror.book(lib(), "book").await.unwrap().unwrap();
        book.item.name == "Book renamed"
    })
    .await;
    let copy = mirror.book(lib(), "book").await.unwrap().unwrap();
    let relations = copy.relations.clone().unwrap();
    assert_eq!(ids(&relations.people), ["alice"], "kept");
    assert_eq!(
        ids(&relations.tags),
        ["cats"],
        "the removal waiting made again"
    );
    drop(gate);
    until("the removal is done", async || {
        mirror.pending(None).total() == 0
    })
    .await;
    let copy = mirror.book(lib(), "book").await.unwrap().unwrap();
    assert_eq!(ids(&copy.relations.unwrap().tags), ["cats"]);

    // Out of its series offline, discarded: back in it.
    mirror.disconnect();
    let leave = Action::BookSerie {
        book: book.clone(),
        serie: None,
        volume: None,
    };
    assert_eq!(leave.describe(), "Remove book from its series");
    mirror.queue(lib(), vec![leave]).await.unwrap();
    let copy = mirror.book(lib(), "book").await.unwrap().unwrap().item;
    assert_eq!((copy.serie_ref, copy.volume), (None, None));
    let action = mirror.actions(None).pop().unwrap();
    mirror.discard(action.id).await.unwrap();
    let copy = mirror.book(lib(), "book").await.unwrap().unwrap().item;
    assert_eq!(copy.serie_ref.as_deref(), Some("show"), "put back");
    assert_eq!(copy.volume, Some(2.0));
}

#[tokio::test]
async fn a_book_s_values_change_in_the_copy_then_on_the_server() {
    use crate::mirror::BookChange;
    use crate::types::book::BookType;
    let setup = setup(vec![catalog_library("books")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let update = |change: BookChange| Action::BookUpdate {
        book: "book".into(),
        data: Box::new(change),
    };
    let before = mirror.book(lib(), "book").await.unwrap().unwrap().item;

    // A manga read left to right: Comic.
    let comic = update(BookChange {
        kind: Some(BookType::Comic),
        year: Some(2001),
        ..Default::default()
    });
    assert_eq!(comic.describe(), "Update book");
    mirror.queue(lib(), vec![comic]).await.unwrap();
    let copy = mirror.book(lib(), "book").await.unwrap().unwrap().item;
    assert_eq!(copy.kind, Some(BookType::Comic), "in the copy at once");
    assert_eq!(copy.year, Some(2001));
    until("the change is sent", async || {
        mirror.pending(None).total() == 0
    })
    .await;
    setup.fake.edit("lib", |library| {
        assert_eq!(library.books[0]["type"], "comic");
        assert_eq!(library.books[0]["year"], 2001);
    });

    // Offline, a newer change of the same values replaces the older; discarded, the
    // book is as it was.
    mirror.disconnect();
    let renamed = |name: &str| {
        update(BookChange {
            name: Some(name.into()),
            ..Default::default()
        })
    };
    mirror.queue(lib(), vec![renamed("One")]).await.unwrap();
    mirror.queue(lib(), vec![renamed("Two")]).await.unwrap();
    assert_eq!(mirror.actions(None).len(), 1, "replaced");
    let copy = mirror.book(lib(), "book").await.unwrap().unwrap().item;
    assert_eq!(copy.name, "Two");
    let action = mirror.actions(None).pop().unwrap();
    mirror.discard(action.id).await.unwrap();
    let copy = mirror.book(lib(), "book").await.unwrap().unwrap().item;
    assert_eq!(copy.name, before.name, "put back");
    assert_eq!(copy.kind, Some(BookType::Comic), "the change sent stays");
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
        (mirror
            .inner
            .write_rebased("lib", 0, Changes::movie(film.clone())))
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
async fn a_sync_page_older_than_a_book_marked_read_keeps_it() {
    let setup = setup(vec![catalog_library("books")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // The book changed on the server: the sync reads it before the user marks it
    // read, and gets it after the mark reached the server.
    setup
        .fake
        .edit("lib", |l| l.books[0]["modified"] = json!(50));
    *setup.fake.late.lock().unwrap() = Some("/libraries/lib/books".into());
    let gate = setup.fake.gate.lock().await;
    setup.fake.clear_requests();
    let sync = tokio::spawn({
        let mirror = mirror.clone();
        async move { sync_again(&mirror, "lib").await }
    });
    until("the sync reads the books", async || {
        let requests = setup.fake.requests();
        requests.iter().any(|r| r.path == "/libraries/lib/books")
    })
    .await;
    mirror.set_book_watched(lib(), "book", true).await.unwrap();
    sent(mirror).await;
    drop(gate);
    sync.await.unwrap();

    let book = mirror.book(lib(), "book").await.unwrap().unwrap().item;
    assert_eq!(book.modified, 50, "the server's change is in");
    assert!(book.watched.is_some(), "and the user's stays");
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
async fn a_full_repair_keeps_a_rating_not_sent_yet() {
    use crate::types::element_type::ElementType;
    let setup = setup(vec![catalog_library("movies")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // A first rating of a show, held on its way to the server.
    *setup.fake.held.lock().unwrap() = Some("/libraries/lib/series/show/rating".into());
    let gate = setup.fake.gate.lock().await;
    let action = Action::TitleRating {
        kind: ElementType::Serie,
        id: "show".to_owned(),
        rating: 9,
    };
    mirror.queue(lib(), vec![action]).await.unwrap();

    // A full repair: the server lists no rating of the show yet.
    let conn = rusqlite::Connection::open(&setup.path).unwrap();
    conn.execute("UPDATE sync_state SET state = 'not json'", [])
        .unwrap();
    drop(conn);
    sync_again(mirror, "lib").await;
    let rating = async || {
        (mirror.title_rating(lib(), &ElementType::Serie, "show"))
            .await
            .unwrap()
    };
    assert_eq!(rating().await, Some(9.0), "kept while its action waits");

    // Then sent.
    drop(gate);
    until("the rating is sent", async || {
        mirror.pending(None).total() == 0
    })
    .await;
    assert_eq!(rating().await, Some(9.0));
}

#[tokio::test]
async fn a_title_s_rating_syncs_changes_at_once_and_goes_to_the_server() {
    use crate::types::element_type::ElementType;
    let mut library = catalog_library("movies");
    library.ratings = vec![
        json!({"type": "movie", "refId": "film", "userRef": "me", "rating": 7.0, "modified": 50}),
        // A media's own rating is the media's: written there, not kept here.
        json!({"type": "media", "refId": "m1", "userRef": "me", "rating": 3.0, "modified": 60}),
    ];
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let rating =
        async |kind: ElementType, id: &str| mirror.title_rating(lib(), &kind, id).await.unwrap();
    assert_eq!(rating(ElementType::Movie, "film").await, Some(7.0));
    assert_eq!(mirror.count(lib(), SyncKind::Ratings).await.unwrap(), 1);
    mirror.wait_idle().await;
    let media = mirror.media(lib(), "m1").await.unwrap().unwrap();
    assert_eq!(media.item.rating, Some(3.0));

    // Rated: in the copy at once, told as a change of the show.
    let mut events = mirror.subscribe();
    let rate = |kind: ElementType, id: &str, rating: u16| Action::TitleRating {
        kind,
        id: id.to_owned(),
        rating,
    };
    mirror
        .queue(lib(), vec![rate(ElementType::Serie, "show", 9)])
        .await
        .unwrap();
    assert_eq!(rating(ElementType::Serie, "show").await, Some(9.0));
    loop {
        if let MirrorEvent::Changed { changes, .. } = events.recv().await.unwrap() {
            assert!(changes[&SyncKind::Series].updated.contains("show"));
            break;
        }
    }
    until("the rating is sent", async || {
        mirror.pending(None).total() == 0
    })
    .await;
    setup.fake.edit("lib", |library| {
        let sent = (library.ratings.iter())
            .find(|r| r["refId"] == "show")
            .unwrap();
        assert_eq!(sent["rating"], 9.0);
    });
    // The server's answer is in the copy, with its date: a sync page read before the
    // change cannot undo it once its action is gone.
    let mut answered = 0;
    setup.fake.edit("lib", |library| {
        let sent = (library.ratings.iter())
            .find(|r| r["refId"] == "show")
            .unwrap();
        answered = sent["modified"].as_i64().unwrap();
    });
    let stored = (mirror.inner)
        .stored::<TitleRating>(
            "lib",
            SyncKind::Ratings,
            vec![TitleRating::key(&ElementType::Serie, "show")],
        )
        .await
        .unwrap();
    assert_eq!(stored[0].modified, answered, "the answer written");

    // Told by another app.
    setup.fake.send_event(
        "media_rating",
        "mediaRating",
        json!({"library": "lib", "rating": {
            "type": "movie", "refId": "film", "userRef": "me", "rating": 4.0,
            "modified": 999_999_999_999_i64
        }}),
    );
    until("the event is applied", async || {
        rating(ElementType::Movie, "film").await == Some(4.0)
    })
    .await;

    // Offline, then discarded: what was before comes back, none for a new one.
    mirror.disconnect();
    mirror
        .queue(
            lib(),
            vec![
                rate(ElementType::Movie, "film", 10),
                rate(ElementType::Book, "novel", 6),
            ],
        )
        .await
        .unwrap();
    assert_eq!(rating(ElementType::Movie, "film").await, Some(10.0));
    assert_eq!(rating(ElementType::Book, "novel").await, Some(6.0));
    for action in mirror.actions(None) {
        mirror.discard(action.id).await.unwrap();
    }
    assert_eq!(rating(ElementType::Movie, "film").await, Some(4.0));
    assert_eq!(rating(ElementType::Book, "novel").await, None);
}

#[tokio::test]
async fn a_person_s_tag_finds_their_medias_at_once_offline_and_live() {
    use super::edits::PersonChange;
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let found = async || {
        let query = MediaQuery {
            tags: vec!["animals".into()],
            tags_confidence: Some(90),
            people: vec!["alice".into()],
            ..Default::default()
        };
        let page = mirror.medias(lib(), &query).await.unwrap();
        ids(&page.medias)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<String>>()
    };
    let update = |add: Option<&str>, remove: Option<&str>| Action::PersonUpdate {
        person: "alice".into(),
        data: Box::new(PersonChange {
            add_tags: add.map(|tag| vec![tag.to_owned()]),
            remove_tags: remove.map(|tag| vec![tag.to_owned()]),
            ..Default::default()
        }),
    };
    // Off the media itself: only the person's tag can find it.
    let own = Action::MediaRemoveTags {
        media: "m1".into(),
        tags: vec!["animals".into()],
    };
    mirror.queue(lib(), vec![own]).await.unwrap();
    sent(mirror).await;
    assert!(found().await.is_empty());

    // Offline, a tag under the one searched: found at once, and no more once discarded.
    mirror.disconnect();
    let tagged = update(Some("cats"), None);
    mirror.queue(lib(), vec![tagged.clone()]).await.unwrap();
    assert_eq!(found().await, ["m1"]);
    let waiting = mirror.actions(None)[0].id;
    mirror.discard(waiting).await.unwrap();
    assert!(found().await.is_empty());
    let person = mirror.person(lib(), "alice").await.unwrap().unwrap();
    assert_eq!(person.tags, None, "as it was");

    // Queued again, then sent: the server has it.
    mirror.queue(lib(), vec![tagged]).await.unwrap();
    let before = synced_at(mirror, "lib");
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", before).await;
    sent(mirror).await;
    assert_eq!(found().await, ["m1"]);
    setup.fake.edit("lib", |library| {
        assert_eq!(library.people[0]["tags"], json!(["cats"]));
    });

    // Taken off on another device: the person's event alone is enough.
    until("the event stream", async || setup.fake.has_event_stream()).await;
    let mut live = mirror.person(lib(), "alice").await.unwrap().unwrap();
    (live.tags, live.modified) = (None, live.modified + 1);
    setup.fake.send_event(
        "people",
        "people",
        json!({"library": "lib", "people": [{"action": "updated", "person": live}]}),
    );
    until("the medias are found no more", async || {
        found().await.is_empty()
    })
    .await;
}

#[tokio::test]
async fn a_person_s_update_syncs_changes_at_once_and_goes_to_the_server() {
    use super::edits::PersonChange;
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let person = async || mirror.person(lib(), "alice").await.unwrap().unwrap();
    let update = |data: PersonChange| Action::PersonUpdate {
        person: "alice".into(),
        data: Box::new(data),
    };

    // Offline: in the copy at once, told as a change of the person.
    mirror.disconnect();
    let mut events = mirror.subscribe();
    let edit = update(PersonChange {
        name: Some("Alicia".into()),
        add_alts: Some(vec!["Al".into()]),
        add_social_url: Some("https://example.com/alicia".into()),
        ..Default::default()
    });
    mirror.queue(lib(), vec![edit]).await.unwrap();
    let edited = person().await;
    assert_eq!(edited.name, "Alicia");
    assert_eq!(edited.alt, Some(vec!["Al".into()]));
    assert_eq!(edited.socials, None, "a pasted URL waits for the server");
    loop {
        if let MirrorEvent::Changed { changes, .. } = events.recv().await.unwrap() {
            assert!(changes[&SyncKind::People].updated.contains("alice"));
            break;
        }
    }

    // A newer value of the same fields only: the older one goes, its undo kept.
    let bio = |bio: &str| {
        update(PersonChange {
            bio: Some(bio.into()),
            ..Default::default()
        })
    };
    mirror.queue(lib(), vec![bio("First")]).await.unwrap();
    mirror.queue(lib(), vec![bio("Second")]).await.unwrap();
    assert_eq!(mirror.actions(None).len(), 2, "the edit and the last bio");
    assert_eq!(person().await.bio.as_deref(), Some("Second"));

    // Discarded: the person as before.
    for action in mirror.actions(None) {
        mirror.discard(action.id).await.unwrap();
    }
    let back = person().await;
    assert_eq!(
        (back.name.as_str(), back.alt, back.bio),
        ("Alice", None, None)
    );

    // Connected, queued again and held on its way, then the server's person changes
    // meanwhile (a live event, then a sync): the edit stays on top of it.
    let before = synced_at(mirror, "lib");
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", before).await;
    *setup.fake.held.lock().unwrap() = Some("/libraries/lib/people/alice".into());
    let gate = setup.fake.gate.lock().await;
    let edit = update(PersonChange {
        name: Some("Alicia".into()),
        country: Some("FR".into()),
        add_social_url: Some("https://example.com/alicia".into()),
        ..Default::default()
    });
    mirror.queue(lib(), vec![edit]).await.unwrap();
    let mut live = person().await;
    (live.name, live.bio, live.modified) = ("Alice B.".into(), Some("Live".into()), 20);
    setup.fake.send_event(
        "people",
        "people",
        json!({"library": "lib", "people": [{"action": "updated", "person": live}]}),
    );
    until("the event is applied", async || {
        person().await.bio.as_deref() == Some("Live")
    })
    .await;
    let rebased = person().await;
    assert_eq!(
        (rebased.name.as_str(), rebased.country.as_deref()),
        ("Alicia", Some("FR"))
    );
    setup.fake.edit("lib", |library| {
        library.people[0]["modified"] = json!(30);
        library.people[0]["gender"] = json!("female");
    });
    sync_again(mirror, "lib").await;
    let rebased = person().await;
    assert_eq!(rebased.modified, 30, "the server's change is in");
    assert_eq!(rebased.name, "Alicia", "and the user's stays");

    // Then sent: the server's answer is written.
    drop(gate);
    sent(mirror).await;
    let patch = (changes_sent(&setup.fake).into_iter())
        .find(|(_, path, _)| path == "/libraries/lib/people/alice")
        .unwrap();
    assert_eq!(patch.0, crate::transport::Method::Patch);
    let set: Vec<(&String, &Value)> = (patch.2.as_object().unwrap().iter())
        .filter(|(_, value)| !value.is_null())
        .collect();
    assert_eq!(
        set,
        [
            (
                &"addSocialUrl".to_owned(),
                &json!("https://example.com/alicia")
            ),
            (&"country".to_owned(), &json!("FR")),
            (&"name".to_owned(), &json!("Alicia")),
        ]
    );
    let answered = person().await;
    assert_eq!(answered.modified, 31);
    assert_eq!(
        (answered.name.as_str(), answered.bio.as_deref()),
        ("Alicia", None)
    );
    let socials = answered.socials.unwrap();
    assert_eq!(
        socials[0].id, "https://example.com/alicia",
        "read by the server"
    );
}

#[tokio::test]
async fn a_replaced_person_s_update_leaves_the_others_undo_right() {
    use super::edits::PersonChange;
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();
    let person = async || mirror.person(lib(), "alice").await.unwrap().unwrap();
    let update = |name: Option<&str>, bio: Option<&str>| Action::PersonUpdate {
        person: "alice".into(),
        data: Box::new(PersonChange {
            name: name.map(Into::into),
            bio: bio.map(Into::into),
            ..Default::default()
        }),
    };
    let is_name = |action: &QueuedAction| match &action.action {
        Action::PersonUpdate { data, .. } => data.name.is_some(),
        _ => false,
    };

    // A name, a bio, then another name: the first name goes.
    for edit in [
        update(Some("Alicia"), None),
        update(None, Some("Bio")),
        update(Some("Ally"), None),
    ] {
        mirror.queue(lib(), vec![edit]).await.unwrap();
    }
    assert_eq!(mirror.actions(None).len(), 2, "the bio and the last name");
    let name = (mirror.actions(None).into_iter()).find(is_name).unwrap();
    mirror.discard(name.id).await.unwrap();
    let back = person().await;
    assert_eq!(
        (back.name.as_str(), back.bio.as_deref()),
        ("Alice", Some("Bio"))
    );
    for action in mirror.actions(None) {
        mirror.discard(action.id).await.unwrap();
    }
    let back = person().await;
    assert_eq!((back.name.as_str(), back.bio), ("Alice", None));

    // Again, the bio discarded first.
    for edit in [
        update(Some("Alicia"), None),
        update(None, Some("Bio")),
        update(Some("Ally"), None),
    ] {
        mirror.queue(lib(), vec![edit]).await.unwrap();
    }
    let bio = (mirror.actions(None).into_iter())
        .find(|action| !is_name(action))
        .unwrap();
    mirror.discard(bio.id).await.unwrap();
    let back = person().await;
    assert_eq!((back.name.as_str(), back.bio.as_deref()), ("Ally", None));
    for action in mirror.actions(None) {
        mirror.discard(action.id).await.unwrap();
    }
    assert_eq!(person().await.name, "Alice");

    // A name replaced by a name and a bio: both put back.
    mirror
        .queue(lib(), vec![update(Some("Alicia"), None)])
        .await
        .unwrap();
    mirror
        .queue(lib(), vec![update(Some("Ally"), Some("Bio"))])
        .await
        .unwrap();
    assert_eq!(mirror.actions(None).len(), 1);
    for action in mirror.actions(None) {
        mirror.discard(action.id).await.unwrap();
    }
    let back = person().await;
    assert_eq!((back.name.as_str(), back.bio), ("Alice", None));
}

#[tokio::test]
async fn an_encrypted_person_s_names_go_encrypted() {
    use super::edits::PersonChange;
    use rs_plugin_common_interfaces::url::RsLink;
    let text_key = redseat_crypto::derive_text_key("secret");
    let encrypt = |text: &str| redseat_crypto::encrypt_text(&text_key, text).unwrap();
    let decrypt = |text: &str| redseat_crypto::decrypt_text(&text_key, text).unwrap();
    let library = FakeLibrary {
        info: library_info("lib", true),
        people: vec![to_value(Person {
            id: "alice".into(),
            name: encrypt("Alice"),
            alt: Some(vec![encrypt("Ally"), encrypt("Al")]),
            socials: Some(vec![RsLink {
                platform: encrypt("instagram"),
                id: encrypt("alice"),
                ..Default::default()
            }]),
            modified: 10,
            ..Default::default()
        })],
        ..Default::default()
    };
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.set_passphrase(lib(), "secret").await.unwrap();

    let edit = Action::PersonUpdate {
        person: "alice".into(),
        data: Box::new(PersonChange {
            name: Some("Alicia".into()),
            add_alts: Some(vec!["Al".into(), "Lissa".into()]),
            remove_alts: Some(vec!["Ally".into()]),
            remove_socials: Some(vec![RsLink {
                platform: "instagram".into(),
                id: "alice".into(),
                ..Default::default()
            }]),
            add_social_url: Some("https://example.com/alicia".into()),
            ..Default::default()
        }),
    };
    mirror.queue(lib(), vec![edit]).await.unwrap();
    sent(mirror).await;
    setup.fake.edit("lib", |library| {
        let person: Person = serde_json::from_value(library.people[0].clone()).unwrap();
        assert_ne!(person.name, "Alicia");
        assert_eq!(decrypt(&person.name), "Alicia");
        let alts: Vec<String> = person.alt.unwrap().iter().map(|a| decrypt(a)).collect();
        assert_eq!(alts, ["Al", "Lissa"], "removed as stored, not added twice");
        let socials = person.socials.unwrap();
        assert_eq!(socials.len(), 1, "removed as stored");
        assert_eq!(decrypt(&socials[0].platform), "link");
        assert_eq!(decrypt(&socials[0].id), "https://example.com/alicia");
    });
}

#[tokio::test]
async fn an_encrypted_person_s_names_go_replaced_added_then_removed() {
    use super::edits::PersonChange;
    let text_key = redseat_crypto::derive_text_key("secret");
    let encrypt = |text: &str| redseat_crypto::encrypt_text(&text_key, text).unwrap();
    let decrypt = |text: &str| redseat_crypto::decrypt_text(&text_key, text).unwrap();
    let library = FakeLibrary {
        info: library_info("lib", true),
        people: vec![to_value(Person {
            id: "alice".into(),
            name: encrypt("Alice"),
            alt: Some(vec![encrypt("Ally"), encrypt("Al")]),
            modified: 10,
            ..Default::default()
        })],
        ..Default::default()
    };
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.set_passphrase(lib(), "secret").await.unwrap();
    let server_alts = || {
        let mut alts = Vec::new();
        setup.fake.edit("lib", |library| {
            let person: Person = serde_json::from_value(library.people[0].clone()).unwrap();
            alts = person
                .alt
                .unwrap_or_default()
                .iter()
                .map(|a| decrypt(a))
                .collect();
        });
        alts
    };
    let update = |data: PersonChange| Action::PersonUpdate {
        person: "alice".into(),
        data: Box::new(data),
    };

    // All replaced, then one it had added again: it stays.
    let edit = update(PersonChange {
        alt: Some(Vec::new()),
        add_alts: Some(vec!["Al".into()]),
        ..Default::default()
    });
    mirror.queue(lib(), vec![edit]).await.unwrap();
    sent(mirror).await;
    assert_eq!(server_alts(), ["Al"]);

    // Added then removed: not there.
    let edit = update(PersonChange {
        add_alts: Some(vec!["Lissa".into(), "Bo".into(), "Bo".into()]),
        remove_alts: Some(vec!["Lissa".into()]),
        ..Default::default()
    });
    mirror.queue(lib(), vec![edit]).await.unwrap();
    sent(mirror).await;
    assert_eq!(server_alts(), ["Al", "Bo"]);
}

#[tokio::test]
async fn an_encrypted_person_s_update_sent_again_adds_nothing_twice() {
    use super::edits::PersonChange;
    let text_key = redseat_crypto::derive_text_key("secret");
    let encrypt = |text: &str| redseat_crypto::encrypt_text(&text_key, text).unwrap();
    let decrypt = |text: &str| redseat_crypto::decrypt_text(&text_key, text).unwrap();
    let library = FakeLibrary {
        info: library_info("lib", true),
        people: vec![to_value(Person {
            id: "alice".into(),
            name: encrypt("Alice"),
            alt: Some(vec![encrypt("Ally")]),
            modified: 10,
            ..Default::default()
        })],
        ..Default::default()
    };
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.set_passphrase(lib(), "secret").await.unwrap();

    // The server makes the change, its answer is lost: the action is sent again.
    setup.fake.action_errors.lock().unwrap().push_back(1);
    let edit = Action::PersonUpdate {
        person: "alice".into(),
        data: Box::new(PersonChange {
            add_alts: Some(vec!["Al".into()]),
            add_social_url: Some("https://example.com/alicia".into()),
            ..Default::default()
        }),
    };
    mirror.queue(lib(), vec![edit]).await.unwrap();
    until("sent again", async || {
        let patches = (changes_sent(&setup.fake).into_iter())
            .filter(|(_, path, _)| path == "/libraries/lib/people/alice")
            .count();
        patches == 2 && mirror.actions(None).is_empty()
    })
    .await;
    setup.fake.edit("lib", |library| {
        let person: Person = serde_json::from_value(library.people[0].clone()).unwrap();
        let alts: Vec<String> = person.alt.unwrap().iter().map(|a| decrypt(a)).collect();
        assert_eq!(alts, ["Ally", "Al"], "added once");
        let socials = person.socials.unwrap();
        assert_eq!(socials.len(), 1, "added once");
        assert_eq!(decrypt(&socials[0].id), "https://example.com/alicia");
    });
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

    until("the changes are sent", async || {
        mirror.pending(None).total() == 0
    })
    .await;
    setup.fake.edit("lib", |library| {
        assert!(library.movies[0]["watched"].is_null());
        assert_eq!(library.movies[0]["progress"], 90_000);
        assert_eq!(library.episodes[0]["progress"], 60_000);
        assert!(library.episodes[0]["watched"].as_i64().is_some());
    });

    // Offline: in the copy at once, on the server once connected.
    mirror.disconnect();
    mirror.set_movie_watched(lib(), "film", true).await.unwrap();
    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    let date = film.watched.unwrap();
    assert_eq!(mirror.pending(None).pending, 1);
    mirror.connect(server_api(setup.fake.clone()));
    until("the change made offline is sent", async || {
        mirror.pending(None).total() == 0
    })
    .await;
    setup.fake.edit("lib", |library| {
        assert_eq!(library.movies[0]["watched"], date, "the date of the change");
    });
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

// --- The action queue

fn reference(id: &str) -> crate::types::media::MediaItemReference {
    crate::types::media::MediaItemReference {
        id: id.into(),
        conf: None,
        model: None,
    }
}

/// Validating a model's score makes the tag a person's at once (offline too); the
/// action discarded, the model's score is back.
#[test]
fn a_validated_score_becomes_a_person_s_until_discarded() {
    use crate::types::media::MediaItemReference;

    let scored = MediaItemReference {
        id: "cat".into(),
        conf: Some(85),
        model: Some("wd-v3".into()),
    };
    let mut media: MediaItem = serde_json::from_value(json!({
        "id": "m1", "name": "photo", "type": "photo", "mimetype": "image/png",
        "relations": {"tags": [scored, {"id": "dog"}]},
    }))
    .unwrap();
    let validate = Action::MediaAddTags {
        media: "m1".into(),
        tags: vec![reference("cat"), reference("sky")],
    };
    let undo = validate.apply_media(&mut media).unwrap();
    let tags = media.relations.as_ref().unwrap().tags.clone().unwrap();
    assert_eq!(tags, [reference("cat"), reference("dog"), reference("sky")]);
    // Kept as the queue keeps it.
    let undo = super::actions::Undo::from_json(&undo.to_json().unwrap()).unwrap();
    undo.undo_media(&mut media);
    let tags = media.relations.as_ref().unwrap().tags.clone().unwrap();
    assert_eq!(tags, [scored, reference("dog")]);
    // A person's tag already there stays as it is.
    let again = Action::MediaAddTags {
        media: "m1".into(),
        tags: vec![reference("dog")],
    };
    let undo = again.apply_media(&mut media).unwrap();
    undo.undo_media(&mut media);
    let tags = media.relations.as_ref().unwrap().tags.clone().unwrap();
    assert_eq!(tags[1], reference("dog"));
}

fn tag_ids(media: &MediaItem) -> Vec<String> {
    let tags = media.relations.as_ref().and_then(|r| r.tags.clone());
    tags.unwrap_or_default().into_iter().map(|t| t.id).collect()
}

/// The user's changes the fake server received: method and path, in order.
fn changes_sent(fake: &FakeServer) -> Vec<(crate::transport::Method, String, Value)> {
    (fake.requests().into_iter())
        .filter(|r| r.method != crate::transport::Method::Get && !r.path.starts_with("/users/"))
        .map(|r| {
            let body = match r.body {
                Some(crate::transport::Body::Json(body)) => body,
                _ => Value::Null,
            };
            (r.method, r.path, body)
        })
        .collect()
}

async fn sent(mirror: &Mirror) {
    until("the changes are sent", async || {
        mirror.pending(None).total() == 0
    })
    .await;
}

#[tokio::test]
async fn changes_made_offline_show_at_once_and_reach_the_server_once_connected() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();

    let mut events = mirror.subscribe();
    mirror.remove_medias(lib(), &["m1".into()]).await.unwrap();
    let actions = vec![
        Action::MediaAddTags {
            media: "m3".into(),
            tags: vec![reference("cats")],
        },
        Action::MediaRename {
            media: "m2".into(),
            name: "Renamed".into(),
        },
        Action::MediaRating {
            media: "m2".into(),
            rating: 8,
        },
        Action::MediaRemoveTags {
            media: "m2".into(),
            tags: vec!["cats".into()],
        },
        Action::MediaProgress {
            media: "m3".into(),
            progress: 42,
        },
    ];
    mirror.queue(lib(), actions).await.unwrap();

    // In the copy at once, and told.
    assert!(mirror.media(lib(), "m1").await.unwrap().is_none());
    let m2 = mirror.media(lib(), "m2").await.unwrap().unwrap();
    assert_eq!(
        (m2.item.name.as_str(), m2.item.rating),
        ("Renamed", Some(8.0))
    );
    assert!(tag_ids(&m2).is_empty());
    let m3 = mirror.media(lib(), "m3").await.unwrap().unwrap();
    assert_eq!(
        (tag_ids(&m3), m3.item.progress),
        (vec!["cats".to_owned()], Some(42))
    );
    let mut told = ItemIds::default();
    let mut queue_told = false;
    while let Ok(event) = events.try_recv() {
        match event {
            MirrorEvent::Changed { changes, .. } => told.merge(changes[&SyncKind::Medias].clone()),
            MirrorEvent::Actions { library } => queue_told |= library == "lib",
            _ => {}
        }
    }
    assert!(told.removed.contains("m1") && told.updated.contains("m2"));
    assert!(queue_told);
    assert_eq!(
        mirror.pending(Some(lib())),
        ActionCounts {
            pending: 6,
            failed: 0
        }
    );
    let status = |id: &str| mirror.item_status(lib(), SyncKind::Medias, id);
    assert_eq!(
        (status("m2"), status("m4")),
        (Some(ActionStatus::Pending), None)
    );
    assert_eq!(mirror.actions(None)[0].action.describe(), "Delete media");

    setup.fake.clear_requests();
    mirror.connect(server_api(setup.fake.clone()));
    sent(mirror).await;
    let paths: Vec<String> = (changes_sent(&setup.fake).into_iter())
        .map(|(method, path, _)| format!("{method:?} {path}"))
        .collect();
    assert_eq!(
        paths,
        [
            "Delete /libraries/lib/medias",
            "Patch /libraries/lib/medias",
            "Patch /libraries/lib/medias",
            "Patch /libraries/lib/medias",
            "Patch /libraries/lib/medias",
            "Patch /libraries/lib/medias/m3/progress",
        ],
        "in the order they were made"
    );
    setup.fake.edit("lib", |library| {
        let ids: Vec<String> = library.medias.iter().map(item_id).collect();
        assert_eq!(ids, ["m2", "m3"]);
        assert_eq!(library.medias[0]["name"], "Renamed");
        assert_eq!(library.medias[0]["rating"], 8);
        assert_eq!(library.medias[0]["relations"]["tags"], json!([]));
        assert_eq!(library.medias[1]["relations"]["tags"][0]["id"], "cats");
    });

    // A sync after brings nothing back and undoes nothing.
    mirror.wait_idle().await;
    sync_again(mirror, "lib").await;
    assert!(mirror.media(lib(), "m1").await.unwrap().is_none());
    let m2 = mirror.media(lib(), "m2").await.unwrap().unwrap();
    assert_eq!(m2.item.name, "Renamed");
    let m3 = mirror.media(lib(), "m3").await.unwrap().unwrap();
    assert_eq!(tag_ids(&m3), ["cats"]);
}

/// The details panel's changes of `m1`: description, date, place, movie and book.
fn detail_changes(description: &str) -> Vec<Action> {
    vec![
        Action::MediaDescription {
            media: "m1".into(),
            description: description.into(),
        },
        Action::MediaCreated {
            media: "m1".into(),
            created: 1_700_000_000_000,
        },
        Action::MediaLocation {
            media: "m1".into(),
            lat: 48.8566,
            long: 2.3522,
        },
        Action::MediaMovie {
            media: "m1".into(),
            movie: "film".into(),
        },
        Action::MediaBook {
            media: "m1".into(),
            book: "book".into(),
        },
    ]
}

#[tokio::test]
async fn detail_changes_show_at_once_and_reach_the_server() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();

    mirror.queue(lib(), detail_changes("first")).await.unwrap();
    // A newer description replaces the one waiting; the others stay.
    mirror
        .queue(lib(), detail_changes("At the beach"))
        .await
        .unwrap();
    let names: Vec<&str> = (mirror.actions(None).iter())
        .map(|a| a.action.name())
        .collect();
    assert_eq!(
        names,
        [
            "media.description",
            "media.created",
            "media.location",
            "media.movie",
            "media.book"
        ]
    );
    let described: Vec<String> = (mirror.actions(None).iter())
        .map(|a| a.action.describe())
        .collect();
    assert_eq!(described[0], "Change media description");
    let check = |m1: MediaItem| {
        let relations = m1.relations.unwrap();
        assert_eq!(m1.item.description.as_deref(), Some("At the beach"));
        assert_eq!(m1.item.created, Some(1_700_000_000_000));
        assert_eq!((m1.item.lat, m1.item.long), (Some(48.8566), Some(2.3522)));
        assert_eq!(relations.movies, Some(vec!["film".to_owned()]));
        assert_eq!(relations.books, Some(vec!["book".to_owned()]));
        assert_eq!(relations.tags.unwrap()[0].id, "animals");
    };
    check(mirror.media(lib(), "m1").await.unwrap().unwrap());
    let in_movie = MediaQuery {
        movie: Some("film".into()),
        ..Default::default()
    };
    let medias = mirror.medias(lib(), &in_movie).await.unwrap().medias;
    assert!(ids(&medias).contains(&"m1"), "the copy's links follow");

    setup.fake.clear_requests();
    mirror.connect(server_api(setup.fake.clone()));
    sent(mirror).await;
    let bodies: Vec<Value> = (changes_sent(&setup.fake).into_iter())
        .map(|(_, _, body)| body["update"].clone())
        .collect();
    assert_eq!(bodies[0]["description"], "At the beach");
    assert_eq!(bodies[1]["created"], 1_700_000_000_000_i64);
    assert_eq!(
        (&bodies[2]["lat"], &bodies[2]["long"]),
        (&json!(48.8566), &json!(2.3522))
    );
    assert_eq!(bodies[3]["movie"], "film");
    assert_eq!(bodies[4]["book"], "book");
    setup.fake.edit("lib", |library| {
        assert_eq!(library.medias[0]["description"], "At the beach");
        assert_eq!(library.medias[0]["relations"]["movies"], json!(["film"]));
    });
    mirror.wait_idle().await;
    sync_again(mirror, "lib").await;
    check(mirror.media(lib(), "m1").await.unwrap().unwrap());
}

#[tokio::test]
async fn discarding_detail_changes_puts_the_media_back() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();
    let before = mirror.media(lib(), "m1").await.unwrap().unwrap();

    mirror.queue(lib(), detail_changes("a")).await.unwrap();
    mirror.queue(lib(), detail_changes("b")).await.unwrap();
    for action in mirror.actions(None) {
        mirror.discard(action.id).await.unwrap();
    }
    assert_eq!(mirror.pending(None).total(), 0);
    let after = mirror.media(lib(), "m1").await.unwrap().unwrap();
    assert_eq!(after.item, before.item);
    let relations = after.relations.unwrap();
    assert_eq!((relations.movies, relations.books), (None, None));
}

#[tokio::test]
async fn a_newer_value_replaces_the_one_waiting_and_alike_changes_go_together() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();

    let rename = |name: &str| Action::MediaRename {
        media: "m1".into(),
        name: name.into(),
    };
    mirror.queue(lib(), vec![rename("a")]).await.unwrap();
    mirror.queue(lib(), vec![rename("b")]).await.unwrap();
    let tag = |media: &str| Action::MediaAddTags {
        media: media.into(),
        tags: vec![reference("new")],
    };
    mirror
        .queue(lib(), vec![tag("m1"), tag("m2"), tag("m3")])
        .await
        .unwrap();
    // The deletion drops what waits for its media.
    mirror.remove_medias(lib(), &["m2".into()]).await.unwrap();
    let names: Vec<String> = (mirror.actions(None).into_iter())
        .map(|a| format!("{} {}", a.action.name(), a.action.target().1))
        .collect();
    assert_eq!(
        names,
        [
            "media.rename m1",
            "media.addTags m1",
            "media.addTags m3",
            "media.delete m2"
        ]
    );

    setup.fake.clear_requests();
    mirror.connect(server_api(setup.fake.clone()));
    sent(mirror).await;
    let sent: Vec<(String, Value)> = (changes_sent(&setup.fake).into_iter())
        .map(|(method, _, body)| (format!("{method:?}"), body["ids"].clone()))
        .collect();
    assert_eq!(
        sent,
        [
            ("Patch".to_owned(), json!(["m1"])),
            ("Patch".to_owned(), json!(["m1", "m3"])),
            ("Delete".to_owned(), json!(["m2"])),
        ]
    );
    setup.fake.edit("lib", |library| {
        assert_eq!(library.medias[0]["name"], "b");
    });
}

#[tokio::test]
async fn a_refused_change_stays_until_retried_or_discarded() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    setup.fake.action_errors.lock().unwrap().extend([403, 403]);
    mirror.remove_medias(lib(), &["m1".into()]).await.unwrap();
    until("the deletion is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;
    let tag = Action::MediaAddTags {
        media: "m3".into(),
        tags: vec![reference("cats")],
    };
    mirror.queue(lib(), vec![tag]).await.unwrap();
    until("the tag is refused", async || {
        mirror.pending(None).failed == 2
    })
    .await;
    let failed = mirror.actions(None);
    assert_eq!(failed[0].status, ActionStatus::Failed);
    assert_eq!(failed[0].error.as_deref(), Some("refused"));
    assert_eq!(failed[0].attempts, 1);

    // The server changes both: the sync brings them, the user's changes stay.
    setup.fake.edit("lib", |library| {
        library.medias[0]["modified"] = json!(1000);
        library.medias[0]["name"] = json!("newer");
        library.medias[2]["modified"] = json!(1001);
        library.medias[2]["name"] = json!("server name");
    });
    sync_again(mirror, "lib").await;
    assert!(mirror.media(lib(), "m1").await.unwrap().is_none());
    let m3 = mirror.media(lib(), "m3").await.unwrap().unwrap();
    assert_eq!(
        (m3.item.name.as_str(), tag_ids(&m3)),
        ("server name", vec!["cats".to_owned()])
    );

    // Discarded: the media comes back, as the server last sent it.
    let delete = failed
        .iter()
        .find(|a| a.action.name() == "media.delete")
        .unwrap();
    mirror.discard(delete.id).await.unwrap();
    let m1 = mirror.media(lib(), "m1").await.unwrap().unwrap();
    assert_eq!(m1.item.name, "newer");
    assert_eq!(mirror.pending(None).failed, 1);

    // Retried: sent.
    mirror.retry_failed(None).await.unwrap();
    sent(mirror).await;
    setup.fake.edit("lib", |library| {
        assert_eq!(library.medias[2]["relations"]["tags"][0]["id"], "cats");
        assert_eq!(
            library.medias.len(),
            3,
            "the discarded deletion was not sent"
        );
    });
    let m3 = mirror.media(lib(), "m3").await.unwrap().unwrap();
    assert_eq!(tag_ids(&m3), ["cats"]);
}

#[tokio::test]
async fn discarding_puts_back_what_a_change_did() {
    let setup = setup(vec![catalog_library("movies")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();

    let actions = vec![
        Action::MediaAddTags {
            media: "m1".into(),
            tags: vec![reference("animals"), reference("new")],
        },
        Action::MediaRemovePeople {
            media: "m1".into(),
            people: vec!["alice".into()],
        },
        Action::MediaRename {
            media: "m1".into(),
            name: "x".into(),
        },
        Action::MovieWatched {
            movie: "film".into(),
            date: Some(5),
        },
    ];
    mirror.queue(lib(), actions).await.unwrap();
    for action in mirror.actions(None) {
        mirror.discard(action.id).await.unwrap();
    }
    assert_eq!(mirror.pending(None).total(), 0);
    let m1 = mirror.media(lib(), "m1").await.unwrap().unwrap();
    assert_eq!(m1.item.name, "m1.jpg");
    assert_eq!(tag_ids(&m1), ["animals"]);
    let people = m1.relations.unwrap().people.unwrap();
    assert_eq!(people[0].id, "alice");
    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    assert_eq!(film.watched, None);
}

#[tokio::test]
async fn a_change_replacing_another_is_discarded_back_to_before_both() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();

    let rename = |media: &str, name: &str| Action::MediaRename {
        media: media.into(),
        name: name.into(),
    };
    mirror.queue(lib(), vec![rename("m2", "a")]).await.unwrap();
    mirror.queue(lib(), vec![rename("m2", "b")]).await.unwrap();
    // The deletion replaces the rename and the tag.
    let tag = Action::MediaAddTags {
        media: "m1".into(),
        tags: vec![reference("cats")],
    };
    mirror
        .queue(lib(), vec![rename("m1", "x"), tag])
        .await
        .unwrap();
    mirror.remove_medias(lib(), &["m1".into()]).await.unwrap();
    assert_eq!(mirror.actions(None).len(), 2);

    for action in mirror.actions(None) {
        mirror.discard(action.id).await.unwrap();
    }
    let m2 = mirror.media(lib(), "m2").await.unwrap().unwrap();
    assert_eq!(m2.item.name, "m2.jpg");
    let m1 = mirror.media(lib(), "m1").await.unwrap().unwrap();
    assert_eq!(
        (m1.item.name.as_str(), tag_ids(&m1)),
        ("m1.jpg", vec!["animals".to_owned()])
    );
}

#[tokio::test]
async fn discarding_a_change_keeps_the_undo_of_the_next_ones_right() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();

    // m3 has no tag: one added, then removed.
    let actions = vec![
        Action::MediaAddTags {
            media: "m3".into(),
            tags: vec![reference("cats")],
        },
        Action::MediaRemoveTags {
            media: "m3".into(),
            tags: vec!["cats".into()],
        },
    ];
    mirror.queue(lib(), actions).await.unwrap();
    for action in mirror.actions(None) {
        mirror.discard(action.id).await.unwrap();
    }
    let m3 = mirror.media(lib(), "m3").await.unwrap().unwrap();
    assert!(tag_ids(&m3).is_empty());
}

#[tokio::test]
async fn discarding_a_refused_change_sends_the_next_of_its_item() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // The tag is refused: the rename waits behind it, and the runner stops.
    setup.fake.action_errors.lock().unwrap().extend([403]);
    let actions = vec![
        Action::MediaAddTags {
            media: "m1".into(),
            tags: vec![reference("cats")],
        },
        Action::MediaRename {
            media: "m1".into(),
            name: "x".into(),
        },
    ];
    mirror.queue(lib(), actions).await.unwrap();
    until("the tag is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(mirror.pending(None).pending, 1);
    let refused = mirror.actions(None)[0].id;
    mirror.discard(refused).await.unwrap();
    sent(mirror).await;
    setup
        .fake
        .edit("lib", |library| assert_eq!(library.medias[0]["name"], "x"));
}

#[tokio::test]
async fn discarding_after_a_sync_puts_back_what_the_server_last_sent() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    setup.fake.action_errors.lock().unwrap().extend([403]);
    let rename = Action::MediaRename {
        media: "m2".into(),
        name: "local".into(),
    };
    mirror.queue(lib(), vec![rename]).await.unwrap();
    until("the rename is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;
    // Renamed on the server meanwhile: the user's name stays while it waits.
    setup.fake.edit("lib", |library| {
        library.medias[1]["modified"] = json!(1000);
        library.medias[1]["name"] = json!("remote");
    });
    sync_again(mirror, "lib").await;
    let m2 = mirror.media(lib(), "m2").await.unwrap().unwrap();
    assert_eq!(m2.item.name, "local");

    let refused = mirror.actions(None)[0].id;
    mirror.discard(refused).await.unwrap();
    let m2 = mirror.media(lib(), "m2").await.unwrap().unwrap();
    assert_eq!(m2.item.name, "remote");
}

#[tokio::test]
async fn a_sync_page_older_than_a_media_progress_keeps_it() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // The media changed on the server: the sync reads it before the progress reaches
    // the server, and gets it after.
    setup
        .fake
        .edit("lib", |l| l.medias[0]["modified"] = json!(1000));
    *setup.fake.late.lock().unwrap() = Some("/libraries/lib/medias".into());
    let gate = setup.fake.gate.lock().await;
    setup.fake.clear_requests();
    let sync = tokio::spawn({
        let mirror = mirror.clone();
        async move { sync_again(&mirror, "lib").await }
    });
    until("the sync reads the medias", async || {
        let requests = setup.fake.requests();
        requests.iter().any(|r| r.path == "/libraries/lib/medias")
    })
    .await;
    let progress = Action::MediaProgress {
        media: "m1".into(),
        progress: 42,
    };
    mirror.queue(lib(), vec![progress]).await.unwrap();
    sent(mirror).await;
    drop(gate);
    sync.await.unwrap();

    let m1 = mirror.media(lib(), "m1").await.unwrap().unwrap().item;
    assert_eq!(m1.modified, Some(1000), "the server's change is in");
    assert_eq!(m1.progress, Some(42), "and the user's progress stays");
}

#[tokio::test]
async fn a_change_sent_keeps_the_undo_of_the_next_ones_of_its_media() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // The rename goes, the tag after it is refused: discarding the tag takes it away.
    // Connected all along: no sync reads the media again meanwhile.
    setup.fake.action_errors.lock().unwrap().extend([200, 403]);
    let actions = vec![
        Action::MediaRename {
            media: "m3".into(),
            name: "x".into(),
        },
        Action::MediaAddTags {
            media: "m3".into(),
            tags: vec![reference("cats")],
        },
    ];
    mirror.queue(lib(), actions).await.unwrap();
    until("the tag is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;
    let m3 = mirror.media(lib(), "m3").await.unwrap().unwrap();
    assert_eq!(
        (m3.item.name.as_str(), tag_ids(&m3)),
        ("x", vec!["cats".to_owned()])
    );

    let refused = mirror.actions(None)[0].id;
    mirror.discard(refused).await.unwrap();
    let m3 = mirror.media(lib(), "m3").await.unwrap().unwrap();
    assert_eq!((m3.item.name.as_str(), tag_ids(&m3)), ("x", vec![]));
}

#[tokio::test]
async fn a_refused_progress_kept_from_an_older_page_is_discarded_back() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // The sync reads the media before the progress, which the server refuses, and
    // gets it after.
    setup
        .fake
        .edit("lib", |l| l.medias[0]["modified"] = json!(1000));
    *setup.fake.late.lock().unwrap() = Some("/libraries/lib/medias".into());
    let gate = setup.fake.gate.lock().await;
    setup.fake.clear_requests();
    let sync = tokio::spawn({
        let mirror = mirror.clone();
        async move { sync_again(&mirror, "lib").await }
    });
    until("the sync reads the medias", async || {
        let requests = setup.fake.requests();
        requests.iter().any(|r| r.path == "/libraries/lib/medias")
    })
    .await;
    setup.fake.action_errors.lock().unwrap().extend([403]);
    let progress = Action::MediaProgress {
        media: "m1".into(),
        progress: 42,
    };
    mirror.queue(lib(), vec![progress]).await.unwrap();
    until("the progress is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;
    drop(gate);
    sync.await.unwrap();
    let m1 = mirror.media(lib(), "m1").await.unwrap().unwrap().item;
    assert_eq!((m1.modified, m1.progress), (Some(1000), Some(42)));

    let refused = mirror.actions(None)[0].id;
    mirror.discard(refused).await.unwrap();
    let m1 = mirror.media(lib(), "m1").await.unwrap().unwrap().item;
    assert_eq!(m1.progress, None);
}

#[tokio::test]
async fn a_live_event_without_relations_keeps_a_waiting_tags_undo() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    until("the event stream", async || setup.fake.has_event_stream()).await;

    setup.fake.action_errors.lock().unwrap().extend([403]);
    let tag = Action::MediaAddTags {
        media: "m3".into(),
        tags: vec![reference("cats")],
    };
    mirror.queue(lib(), vec![tag]).await.unwrap();
    until("the tag is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;

    // Renamed on the server, told without relations; the catch-up sync waits.
    *setup.fake.gated.lock().unwrap() = Some("lib".into());
    let gate = setup.fake.gate.lock().await;
    let mut renamed = media("m3", 1000, json!({}));
    renamed["name"] = json!("renamed.jpg");
    renamed.as_object_mut().unwrap().remove("relations");
    setup.fake.send_event(
        "medias",
        "medias",
        json!({"library": "lib", "medias": [{"action": "updated", "media": renamed}]}),
    );
    until("the rename", async || {
        (mirror.media(lib(), "m3").await.unwrap()).is_some_and(|m| m.item.name == "renamed.jpg")
    })
    .await;
    let m3 = mirror.media(lib(), "m3").await.unwrap().unwrap();
    assert_eq!(tag_ids(&m3), ["cats"]);

    let refused = mirror.actions(None)[0].id;
    mirror.discard(refused).await.unwrap();
    let m3 = mirror.media(lib(), "m3").await.unwrap().unwrap();
    assert!(tag_ids(&m3).is_empty());
    drop(gate);
}

#[tokio::test]
async fn a_refused_progress_is_discarded_back_to_the_servers_latest() {
    let setup = setup(vec![catalog_library("movies")], |_| {}).await;
    let mirror = &setup.mirror;
    setup
        .fake
        .edit("lib", |l| l.movies[0]["progress"] = json!(10));
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    setup.fake.action_errors.lock().unwrap().extend([403]);
    mirror.set_movie_progress(lib(), "film", 50).await.unwrap();
    until("the progress is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;
    // Another device saves 30: the refresh reads it, the user's 50 stays while it
    // waits, and the copy's film is the same as before.
    setup
        .fake
        .edit("lib", |l| l.movies[0]["progress"] = json!(30));
    mirror.refresh_viewing("lib").await.unwrap();
    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    assert_eq!(film.progress, Some(50));

    let refused = mirror.actions(None)[0].id;
    mirror.discard(refused).await.unwrap();
    let film = mirror.movie(lib(), "film").await.unwrap().unwrap().item;
    assert_eq!(film.progress, Some(30));
}

#[tokio::test]
async fn a_deletion_queued_while_a_rename_goes_keeps_the_rename() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // The rename waits for the server; the deletion comes meanwhile.
    *setup.fake.held.lock().unwrap() = Some("/libraries/lib/medias".into());
    let gate = setup.fake.gate.lock().await;
    let rename = Action::MediaRename {
        media: "m2".into(),
        name: "x".into(),
    };
    mirror.queue(lib(), vec![rename]).await.unwrap();
    until("the rename is sent", async || {
        mirror.actions(None)[0].status == ActionStatus::Sending
    })
    .await;
    setup.fake.action_errors.lock().unwrap().extend([403]);
    mirror.remove_medias(lib(), &["m2".into()]).await.unwrap();
    // A sync brings the media before the rename: what discarding the deletion puts back.
    setup
        .fake
        .edit("lib", |l| l.medias[1]["modified"] = json!(1000));
    sync_again(mirror, "lib").await;
    drop(gate);
    until("the deletion is refused", async || {
        mirror.pending(None).failed == 1 && mirror.actions(None).len() == 1
    })
    .await;

    let refused = mirror.actions(None)[0].id;
    mirror.discard(refused).await.unwrap();
    let m2 = mirror.media(lib(), "m2").await.unwrap().unwrap();
    assert_eq!(m2.item.name, "x");
}

#[tokio::test]
async fn a_live_event_without_relations_keeps_a_waiting_deletions_relations() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    until("the event stream", async || setup.fake.has_event_stream()).await;

    setup.fake.action_errors.lock().unwrap().extend([403]);
    mirror.remove_medias(lib(), &["m1".into()]).await.unwrap();
    until("the deletion is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;

    // Renamed on the server, told without relations; the catch-up sync waits.
    *setup.fake.gated.lock().unwrap() = Some("lib".into());
    let gate = setup.fake.gate.lock().await;
    let mut renamed = media("m1", 1000, json!({}));
    renamed["name"] = json!("renamed.jpg");
    renamed.as_object_mut().unwrap().remove("relations");
    setup.fake.send_event(
        "medias",
        "medias",
        json!({"library": "lib", "medias": [{"action": "updated", "media": renamed}]}),
    );
    until("the deletion keeps the renamed media", async || {
        let undo = mirror.actions(None)[0].undo.clone();
        undo.is_some_and(|undo| undo.to_string().contains("renamed.jpg"))
    })
    .await;

    let refused = mirror.actions(None)[0].id;
    mirror.discard(refused).await.unwrap();
    let m1 = mirror.media(lib(), "m1").await.unwrap().unwrap();
    assert_eq!(
        (m1.item.name.as_str(), tag_ids(&m1)),
        ("renamed.jpg", vec!["animals".to_owned()])
    );
    drop(gate);
}

#[tokio::test]
async fn a_refused_deletion_of_a_media_deleted_elsewhere_is_dropped() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    until("the event stream", async || setup.fake.has_event_stream()).await;

    setup.fake.action_errors.lock().unwrap().extend([403]);
    mirror.remove_medias(lib(), &["m1".into()]).await.unwrap();
    until("the deletion is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;
    // Another device deletes it: nothing is left to discard.
    setup.fake.send_event(
        "medias",
        "medias",
        json!({"library": "lib", "medias": [
            {"action": "deleted", "media": media("m1", 1000, json!({}))}
        ]}),
    );
    until("the deletion is dropped", async || {
        mirror.actions(None).is_empty()
    })
    .await;
    assert!(mirror.media(lib(), "m1").await.unwrap().is_none());
}

#[tokio::test]
async fn a_removal_older_than_the_item_keeps_its_waiting_changes() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    setup.fake.action_errors.lock().unwrap().extend([403]);
    let rename = Action::MediaRename {
        media: "m2".into(),
        name: "x".into(),
    };
    mirror.queue(lib(), vec![rename]).await.unwrap();
    until("the rename is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;
    // The deletions list has m2, deleted before it came back (modified 200).
    setup.fake.edit("lib", |l| {
        l.deleted
            .push(RsDeleted::new(ElementType::Media, "m2".into(), 150));
    });
    sync_again(mirror, "lib").await;
    assert!(mirror.media(lib(), "m2").await.unwrap().is_some());
    assert_eq!(mirror.actions(None).len(), 1);

    // Deleted after it: the rename is moot.
    setup.fake.edit("lib", |l| {
        l.medias.retain(|m| m["id"] != "m2");
        l.deleted
            .push(RsDeleted::new(ElementType::Media, "m2".into(), 5000));
    });
    sync_again(mirror, "lib").await;
    assert!(mirror.media(lib(), "m2").await.unwrap().is_none());
    assert!(mirror.actions(None).is_empty());
}

#[tokio::test]
async fn an_items_changes_reach_the_server_in_order() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    setup.fake.clear_requests();

    // The tag is left for later: its removal waits for it, another media's change
    // goes.
    setup.fake.action_errors.lock().unwrap().extend([503]);
    let actions = vec![
        Action::MediaAddTags {
            media: "m1".into(),
            tags: vec![reference("cats")],
        },
        Action::MediaRemoveTags {
            media: "m1".into(),
            tags: vec!["cats".into()],
        },
        Action::MediaRename {
            media: "m2".into(),
            name: "x".into(),
        },
    ];
    mirror.queue(lib(), actions).await.unwrap();
    sent(mirror).await;
    let changes: Vec<(Value, Vec<String>)> = (changes_sent(&setup.fake).into_iter())
        .map(|(_, _, body)| {
            let keys = (body["update"].as_object().unwrap().iter())
                .filter(|(key, value)| !value.is_null() && *key != "ignoreOriginDuplicate")
                .map(|(key, _)| key.clone())
                .collect();
            (body["ids"].clone(), keys)
        })
        .collect();
    assert_eq!(
        changes,
        [
            (json!(["m1"]), vec!["addTags".to_owned()]),
            (json!(["m2"]), vec!["name".to_owned()]),
            (json!(["m1"]), vec!["addTags".to_owned()]),
            (json!(["m1"]), vec!["removeTags".to_owned()]),
        ]
    );
    setup.fake.edit("lib", |library| {
        assert_eq!(
            library.medias[0]["relations"]["tags"],
            json!([{"id": "animals"}])
        );
    });
}

#[tokio::test]
async fn a_sync_page_read_before_a_deletion_never_brings_the_media_back() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // The media changed on the server: the sync reads it before the deletion reaches
    // the server, and gets it after.
    setup
        .fake
        .edit("lib", |l| l.medias[0]["modified"] = json!(1000));
    *setup.fake.late.lock().unwrap() = Some("/libraries/lib/medias".into());
    let gate = setup.fake.gate.lock().await;
    setup.fake.clear_requests();
    let sync = tokio::spawn({
        let mirror = mirror.clone();
        async move { sync_again(&mirror, "lib").await }
    });
    until("the sync reads the medias", async || {
        let requests = setup.fake.requests();
        requests.iter().any(|r| r.path == "/libraries/lib/medias")
    })
    .await;
    mirror.remove_medias(lib(), &["m1".into()]).await.unwrap();
    sent(mirror).await;
    // Nor does the list of deletions tell it: the page alone must not write it.
    setup.fake.edit("lib", |l| l.deleted.clear());
    drop(gate);
    sync.await.unwrap();

    assert!(mirror.media(lib(), "m1").await.unwrap().is_none());
}

#[tokio::test]
async fn a_lost_connection_never_counts_and_server_errors_fail_the_change_at_last() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // More losses than the attempts a change has: it is sent in the end.
    setup
        .fake
        .action_errors
        .lock()
        .unwrap()
        .extend([0; MAX_ATTEMPTS as usize]);
    let rename = |name: &str| Action::MediaRename {
        media: "m2".into(),
        name: name.into(),
    };
    mirror.queue(lib(), vec![rename("A")]).await.unwrap();
    sent(mirror).await;
    setup
        .fake
        .edit("lib", |library| assert_eq!(library.medias[1]["name"], "A"));

    setup
        .fake
        .action_errors
        .lock()
        .unwrap()
        .extend([503; MAX_ATTEMPTS as usize]);
    mirror.queue(lib(), vec![rename("B")]).await.unwrap();
    until("failed", async || mirror.pending(None).failed == 1).await;
    let action = &mirror.actions(None)[0];
    assert_eq!(action.attempts, MAX_ATTEMPTS);
    assert!(action.error.is_some());
    // A failed change is tried again at the next connection.
    mirror.connect(server_api(setup.fake.clone()));
    sent(mirror).await;
    setup
        .fake
        .edit("lib", |library| assert_eq!(library.medias[1]["name"], "B"));
}

#[tokio::test]
async fn a_change_of_an_item_gone_from_the_server_is_dropped() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();

    let actions = vec![
        Action::MediaRename {
            media: "m2".into(),
            name: "x".into(),
        },
        Action::MediaProgress {
            media: "m2".into(),
            progress: 3,
        },
    ];
    mirror.queue(lib(), actions).await.unwrap();
    setup
        .fake
        .edit("lib", |library| library.medias.retain(|m| m["id"] != "m2"));
    mirror.connect(server_api(setup.fake.clone()));
    sent(mirror).await;
    assert_eq!(mirror.pending(None).failed, 0);
}

#[tokio::test]
async fn waiting_changes_survive_a_restart() {
    let Setup {
        _dir,
        path,
        fake,
        mirror,
    } = setup(vec![sample_library("lib")], |_| {}).await;
    mirror.connect(server_api(fake.clone()));
    synced(&mirror, "lib", None).await;
    mirror.disconnect();
    mirror.remove_medias(lib(), &["m1".into()]).await.unwrap();
    drop(mirror);

    let mirror = Mirror::open(MirrorOptions::new(&path)).await.unwrap();
    let actions = mirror.actions(None);
    assert_eq!(actions.len(), 1);
    assert_eq!(
        actions[0].action,
        Action::MediaDelete { media: "m1".into() }
    );
    assert!(mirror.media(lib(), "m1").await.unwrap().is_none());
    mirror.connect(server_api(fake.clone()));
    sent(&mirror).await;
    fake.edit("lib", |library| assert_eq!(library.medias.len(), 2));
}

#[tokio::test]
async fn an_encrypted_librarys_changes_wait_for_its_passphrase() {
    let key = redseat_crypto::derive_key("secret");
    let iv = redseat_crypto::random_iv().unwrap();
    let encrypted = redseat_crypto::encrypt_buffer(&key, &iv, b"\xff\xd8 a jpeg thumbnail");
    let mut item = media("e1", 10, json!({}));
    item["iv"] = json!(base64::engine::general_purpose::STANDARD.encode(iv));
    item["thumbsize"] = json!(encrypted.len());
    let library = FakeLibrary {
        info: library_info("lib", true),
        medias: vec![item],
        thumbs: HashMap::from([("e1".to_owned(), encrypted)]),
        ..Default::default()
    };
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    let rename = Action::MediaRename {
        media: "e1".into(),
        name: "Holidays".into(),
    };
    let describe = Action::MediaDescription {
        media: "e1".into(),
        description: "At the beach".into(),
    };
    mirror.queue(lib(), vec![rename, describe]).await.unwrap();
    // Kept as typed in the copy meanwhile.
    let e1 = mirror.media(lib(), "e1").await.unwrap().unwrap();
    assert_eq!(e1.item.name, "Holidays");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(mirror.pending(None).pending, 2, "waits for the passphrase");
    assert!(changes_sent(&setup.fake).is_empty());

    mirror.set_passphrase(lib(), "secret").await.unwrap();
    sent(mirror).await;
    let text_key = redseat_crypto::derive_text_key("secret");
    setup.fake.edit("lib", |library| {
        let stored = library.medias[0]["name"].as_str().unwrap();
        assert_ne!(stored, "Holidays");
        assert_eq!(
            redseat_crypto::decrypt_text(&text_key, stored).unwrap(),
            "Holidays"
        );
        let stored = library.medias[0]["description"].as_str().unwrap();
        assert_eq!(
            redseat_crypto::decrypt_text(&text_key, stored).unwrap(),
            "At the beach"
        );
    });

    // A description cleared goes empty, not encrypted: read back, it stays empty.
    let clear = Action::MediaDescription {
        media: "e1".into(),
        description: String::new(),
    };
    mirror.queue(lib(), vec![clear]).await.unwrap();
    sent(mirror).await;
    setup.fake.edit("lib", |library| {
        assert_eq!(library.medias[0]["description"], "");
    });
}

#[tokio::test]
async fn hands_on_library_status_embedding_and_tagging_progress() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let mut events = mirror.subscribe();

    setup.fake.send_event(
        "library-status",
        "libraryStatus",
        json!({"library": "lib", "message": "encryption-running"}),
    );
    setup.fake.send_event(
        "embedding_progress",
        "embeddingProgress",
        json!({"library": "lib", "state": "running", "embedder": "e",
            "processed": 1, "embedded": 1, "total": 2}),
    );
    setup.fake.send_event(
        "person_follows",
        "personFollows",
        json!({"library": "lib", "follows": [{"action": "updated", "added": ["m1"],
            "follow": {"id": "f1", "person": "p1", "plugin": "ig", "created": 1}}]}),
    );
    setup.fake.send_event(
        "tagging_progress",
        "taggingProgress",
        json!({"library": "lib", "model": "tagger:wd-v3", "state": "running",
            "processed": 4, "tagged": 3, "total": 9}),
    );
    let (mut status, mut progress, mut follows, mut tagging) = (None, None, None, None);
    while status.is_none() || progress.is_none() || follows.is_none() || tagging.is_none() {
        match events.recv().await.unwrap() {
            MirrorEvent::LibraryStatus(message) => status = Some(message),
            MirrorEvent::EmbeddingProgress(message) => progress = Some(message),
            MirrorEvent::PersonFollows(message) => follows = Some(message),
            MirrorEvent::TaggingProgress(message) => tagging = Some(message),
            _ => {}
        }
    }
    assert_eq!(status.unwrap().message, "encryption-running");
    assert_eq!(progress.unwrap().processed, 1);
    assert_eq!(tagging.unwrap().tagged, 3);
    assert_eq!(follows.unwrap().follows[0].added, ["m1"]);
}

#[tokio::test]
async fn hands_on_backup_events() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let mut events = mirror.subscribe();

    setup.fake.send_event(
        "backups",
        "backups",
        json!({"action": "updated", "backup": {"backup": {"id": "b", "name": "NAS",
            "source": "PathProvider", "path": "/b", "size": 0, "maxVersions": 1,
            "maxDatabaseVersions": 3}, "status": null}}),
    );
    setup.fake.send_event(
        "backups-files",
        "backupsFiles",
        json!({"backup": "b", "file": "m", "id": "f", "status": "inProgress", "progress": 5}),
    );
    let (mut backup, mut file) = (None, None);
    while backup.is_none() || file.is_none() {
        match events.recv().await.unwrap() {
            MirrorEvent::Backup(message) => backup = Some(message),
            MirrorEvent::BackupFile(progress) => file = Some(progress),
            _ => {}
        }
    }
    assert_eq!(backup.unwrap().backup.backup.name, "NAS");
    assert_eq!(file.unwrap().progress, 5);
}

#[tokio::test]
async fn hands_on_restores_and_reads_a_restored_library_again() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let mut events = mirror.subscribe();
    setup.fake.send_event(
        "restores",
        "restores",
        json!({"library": "lib", "phase": "files", "current": 1, "total": 2,
            "restored": 0, "missing": 0, "failed": 0}),
    );
    loop {
        if let MirrorEvent::Restore(status) = events.recv().await.unwrap() {
            assert_eq!(status.total, 2);
            break;
        }
    }

    let library = |to_restore| {
        let mut library = sample_library("lib").info;
        if to_restore {
            library["toRestore"] = json!(true);
        }
        json!({"action": "updated", "library": library})
    };
    let generation = async || {
        let state = mirror.inner.store.sync_state("lib").await.unwrap();
        state.unwrap().generation
    };
    let before = generation().await;
    for (to_restore, read_again) in [(true, false), (false, true)] {
        (setup.fake).send_event("library", "library", library(to_restore));
        // It syncs again at each step.
        let mut syncing = false;
        loop {
            if let MirrorEvent::Sync { state, .. } = events.recv().await.unwrap() {
                match state {
                    LibrarySyncState::Syncing(_) | LibrarySyncState::Queued => syncing = true,
                    _ if syncing => break,
                    _ => {}
                }
            }
        }
        assert_eq!(generation().await > before, read_again);
    }
}

#[test]
fn a_book_s_series_set_after_its_removal_does_not_replace_it() {
    let serie = |serie: Option<&str>, volume: Option<f64>| Action::BookSerie {
        book: "book".into(),
        serie: serie.map(Into::into),
        volume,
    };
    // Removed, then set to B: both sent (B alone would leave the old volume).
    assert!(!serie(Some("b"), None).replaces(&serie(None, None)));
    assert!(!serie(Some("b"), Some(1.)).replaces(&serie(None, None)));
    // Set with a volume, then without: the volume set stays.
    assert!(!serie(Some("b"), None).replaces(&serie(Some("a"), Some(3.))));
    // What changes all the older one did replaces it.
    assert!(serie(None, None).replaces(&serie(Some("a"), Some(3.))));
    assert!(serie(Some("b"), Some(1.)).replaces(&serie(Some("a"), Some(3.))));
    assert!(serie(Some("b"), None).replaces(&serie(Some("a"), None)));
}

#[test]
fn a_person_removed_from_a_book_comes_back_with_their_credit() {
    let alice = crate::types::person::PersonWithRoles {
        person: Person {
            id: "alice".into(),
            name: "Alice".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut book = ItemWithRelations {
        item: Book {
            id: "book".into(),
            ..Default::default()
        },
        relations: Some(crate::types::Relations {
            people_details: Some(vec![alice.clone()]),
            ..Default::default()
        }),
    };
    let remove = Action::BookRemovePeople {
        book: "book".into(),
        people: vec!["alice".into()],
    };
    let undo = remove.apply_book(&mut book).unwrap();
    assert!(
        book.relations
            .as_ref()
            .unwrap()
            .people_details
            .as_ref()
            .unwrap()
            .is_empty()
    );
    // Kept with the action, then put back when it is discarded.
    let undo = actions::Undo::from_json(&undo.to_json().unwrap()).unwrap();
    undo.undo_book(&mut book);
    assert_eq!(book.relations.unwrap().people_details.unwrap(), [alice]);
}

fn library_with(id: &str, change: impl FnOnce(&mut Value)) -> FakeLibrary {
    let mut library = sample_library(id);
    change(&mut library.info);
    library
}

fn library_paths(fake: &FakeServer, library: &str) -> usize {
    let prefix = format!("/libraries/{library}/");
    fake.requests()
        .iter()
        .filter(|r| r.path.starts_with(&prefix))
        .count()
}

#[test]
fn the_library_filter_matches_types_encryption_and_hidden() {
    let library = |kind: LibraryType, crypt: Option<bool>, hidden: bool| ServerLibraryForRead {
        kind,
        crypt,
        hidden,
        ..serde_json::from_value(library_info("l", false)).unwrap()
    };
    assert!(LibraryFilter::default().keeps(&library(LibraryType::Photos, Some(true), true)));
    let tv = LibraryFilter {
        kinds: vec![LibraryType::Movies, LibraryType::Shows],
        skip_crypt: true,
        skip_hidden: true,
    };
    assert!(tv.keeps(&library(LibraryType::Movies, None, false)));
    assert!(tv.keeps(&library(LibraryType::Shows, Some(false), false)));
    assert!(!tv.keeps(&library(LibraryType::Photos, None, false)));
    assert!(!tv.keeps(&library(LibraryType::Movies, Some(true), false)));
    assert!(!tv.keeps(&library(LibraryType::Shows, None, true)));
}

#[tokio::test]
async fn libraries_the_filter_leaves_out_are_never_listed_or_synced() {
    let libraries = vec![
        sample_library("lib"),
        library_with("sec", |info| info["crypt"] = json!(true)),
        library_with("hid", |info| info["hidden"] = json!(true)),
    ];
    let setup = setup(libraries, |options| {
        options.libraries.skip_crypt = true;
        options.libraries.skip_hidden = true;
    })
    .await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    tokio::time::timeout(Duration::from_secs(10), mirror.wait_idle())
        .await
        .expect("timed out waiting for idle");

    let ids: Vec<String> = mirror
        .libraries()
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.id)
        .collect();
    assert_eq!(ids, ["lib"]);
    assert_eq!(library_paths(&setup.fake, "sec"), 0);
    assert_eq!(library_paths(&setup.fake, "hid"), 0);
    // Their live events are not applied.
    setup.fake.send_event(
        "medias",
        "medias",
        json!({"library": "hid", "medias": [{"action": "added", "media": media("m9", 900, json!({}))}]}),
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(mirror.media("hid", "m9").await.unwrap().is_none());
}

#[tokio::test]
async fn a_library_that_stops_matching_the_filter_is_removed_with_its_data() {
    let setup = setup(
        vec![sample_library("lib"), sample_library("old")],
        |options| {
            options.libraries.skip_hidden = true;
        },
    )
    .await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "old", None).await;
    synced(mirror, "lib", None).await;
    until("the event stream", async || setup.fake.has_event_stream()).await;

    // Hidden on another device: the server's event.
    let mut hidden = library_info("old", false);
    hidden["hidden"] = json!(true);
    setup.fake.send_event(
        "library",
        "library",
        json!({"action": "updated", "library": hidden}),
    );
    until("the library removal", async || {
        mirror.libraries().await.unwrap().len() == 1
    })
    .await;
    assert_eq!(mirror.count("old", SyncKind::Medias).await.unwrap(), 0);

    // Hidden here.
    mirror.set_library_hidden(lib(), true).await.unwrap();
    assert!(mirror.libraries().await.unwrap().is_empty());
    assert_eq!(mirror.count("lib", SyncKind::Medias).await.unwrap(), 0);

    // Shown again: back from the server's list, and synced.
    mirror.set_library_hidden(lib(), false).await.unwrap();
    let ids: Vec<String> = mirror
        .libraries()
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.id)
        .collect();
    assert_eq!(ids, ["lib"]);
    synced(mirror, "lib", None).await;
    assert_eq!(mirror.count("lib", SyncKind::Medias).await.unwrap(), 3);
}

#[tokio::test]
async fn a_new_filter_removes_the_stored_libraries_it_leaves_out() {
    let libraries = vec![
        sample_library("lib"),
        library_with("hid", |info| info["hidden"] = json!(true)),
    ];
    let setup = setup(libraries, |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "hid", None).await;
    synced(mirror, "lib", None).await;
    // A thumbnail of each cached: the cache is not empty, so opening keeps it.
    for library in ["lib", "hid"] {
        let m1 = mirror.media(library, "m1").await.unwrap().unwrap().item;
        mirror.thumb(library, &m1).await.unwrap();
    }
    let Setup {
        _dir, path, mirror, ..
    } = setup;
    mirror.disconnect();
    drop(mirror);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let thumbs = path.parent().unwrap().join("thumbs");
    assert!(thumbs.join("hid").exists());

    let mut options = MirrorOptions::new(&path);
    options.libraries.skip_hidden = true;
    let offline = Mirror::open(options).await.unwrap();
    let ids: Vec<String> = offline
        .libraries()
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.id)
        .collect();
    assert_eq!(ids, ["lib"]);
    assert_eq!(offline.count("hid", SyncKind::Medias).await.unwrap(), 0);
    assert_eq!(offline.count("lib", SyncKind::Medias).await.unwrap(), 3);
    assert!(!thumbs.join("hid").exists());
    assert!(thumbs.join("lib").exists());
}

#[test]
fn item_images_keep_the_cache_keys_and_versions_they_had() {
    let movie: Movie = serde_json::from_value(json!({"id": "film", "name": "Film",
        "posterv": 1, "backgroundv": 2, "cardv": 3, "added": 0, "modified": 0}))
    .unwrap();
    let image = ItemImage::from(&movie);
    assert_eq!(image.version(), "1.2.3");
    assert_eq!(
        image.key(&ImageType::Background, &Some(ImageSize::Small)),
        "movie.film.Background.small"
    );
    let episode: Episode = serde_json::from_value(json!({"serie": "show", "season": 2,
        "number": 5, "modified": 42, "added": 0}))
    .unwrap();
    let image = ItemImage::from(&episode);
    assert_eq!(image.version(), "42");
    assert_eq!(
        image.key(&ImageType::Poster, &None),
        format!("episode.{}.still.original", episode.id())
    );
    let alice: Person = serde_json::from_value(json!({"id": "alice", "name": "Alice",
        "posterv": 7, "modified": 0, "added": 0}))
    .unwrap();
    let image = ItemImage::from(&alice);
    assert_eq!(image.version(), "7.1");
    assert_eq!(
        image.key(&ImageType::Poster, &Some(ImageSize::Thumb)),
        "person.alice"
    );
}

#[tokio::test]
async fn a_refused_token_stops_the_connection_until_connected_again() {
    use std::sync::atomic::Ordering;
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    setup.fake.refuse.store(true, Ordering::SeqCst);
    mirror.connect(server_api(setup.fake.clone()));
    until("the token refused", async || {
        matches!(mirror.status().connection, ConnectionState::Refused(_))
    })
    .await;
    assert!(!mirror.is_connected());
    // Not asked again: the reconnection delay (1 s) passes without a request.
    let asked = setup.fake.refused.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(setup.fake.refused.load(Ordering::SeqCst), asked);
    assert!(matches!(
        mirror.status().connection,
        ConnectionState::Refused(_)
    ));

    // Signed in again: connecting works.
    setup.fake.refuse.store(false, Ordering::SeqCst);
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    until("connected", async || {
        mirror.status().connection == ConnectionState::Connected
    })
    .await;
}

#[tokio::test]
async fn a_token_refused_while_connected_stops_the_connection() {
    use std::sync::atomic::Ordering;
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // The stream breaks and the reconnection is refused.
    setup.fake.refuse.store(true, Ordering::SeqCst);
    setup.fake.close_events();
    until("the token refused", async || {
        matches!(mirror.status().connection, ConnectionState::Refused(_))
    })
    .await;
    assert!(!mirror.is_connected());
    assert!(!mirror.status().libraries.values().any(|state| matches!(
        state,
        LibrarySyncState::Queued | LibrarySyncState::Syncing(_)
    )));
}

/// The files under `dir`, recursively; none when it is missing.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}

#[tokio::test]
async fn a_closed_mirror_writes_nothing_more_and_its_files_can_be_deleted() {
    use std::sync::atomic::Ordering;
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let mut medias = Vec::new();
    for id in ["m1", "m2", "m3"] {
        medias.push(mirror.media(lib(), id).await.unwrap().unwrap().item);
    }
    mirror.thumb(lib(), &medias[0]).await.unwrap();
    let thumbs = MirrorOptions::new(&setup.path).thumbs_dir();
    assert_eq!(files_under(&thumbs).len(), 1);

    // Downloads and a sync under way, held on the server, in other clones.
    setup.fake.gate_files.store(true, Ordering::SeqCst);
    *setup.fake.gated.lock().unwrap() = Some("lib".into());
    setup
        .fake
        .edit("lib", |l| l.medias.push(media("m4", 4000, json!({}))));
    let gate = setup.fake.gate.lock().await;
    let fetches: Vec<_> = medias[1..]
        .iter()
        .map(|media| {
            let (mirror, media) = (mirror.clone(), media.clone());
            tokio::spawn(async move { mirror.thumb(lib(), &media).await })
        })
        .collect();
    mirror.sync_library(lib());
    tokio::time::sleep(Duration::from_millis(50)).await;

    mirror.close().await;
    drop(gate);
    for fetch in fetches {
        // Shown or not, never stored.
        let _ = fetch.await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        files_under(&thumbs).len(),
        1,
        "nothing written after the close"
    );
    let error = mirror.clear_thumbs().await.unwrap_err();
    assert_eq!(error.kind(), crate::ErrorKind::Storage);
    assert!(error.to_string().contains("closed"), "{error}");
    assert!(mirror.count(lib(), SyncKind::Medias).await.is_err());

    // The files go though a clone is still held; nothing brings them back.
    Mirror::delete_local_data(&setup.path).await.unwrap();
    assert!(!setup.path.exists() && !thumbs.exists());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!setup.path.exists() && files_under(&thumbs).is_empty());

    // Closed for good.
    mirror.close().await;
    mirror.connect(server_api(setup.fake.clone()));
    assert!(!mirror.is_connected());
}

#[tokio::test]
async fn storage_bytes_count_the_database_and_the_thumbnails() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let before = mirror.storage_bytes().await.unwrap();
    assert!(before > 0);
    let thumbs = MirrorOptions::new(&setup.path).thumbs_dir();
    assert!(files_under(&thumbs).is_empty());

    for id in ["m1", "m2", "m3"] {
        let media = mirror.media(lib(), id).await.unwrap().unwrap().item;
        mirror.thumb(lib(), &media).await.unwrap();
    }
    let cached: u64 = (files_under(&thumbs).iter())
        .map(|file| std::fs::metadata(file).unwrap().len())
        .sum();
    assert!(cached > 0);
    assert!(mirror.storage_bytes().await.unwrap() >= before + cached);

    mirror.close().await;
    Mirror::delete_local_data(&setup.path).await.unwrap();
    assert_eq!(mirror.storage_bytes().await.unwrap(), 0);
}

/// A channel of a live TV library, with one stream per quality.
fn channel(id: &str, name: &str, modified: i64, qualities: &[&str]) -> Value {
    json!({"id": id, "name": name, "modified": modified, "tags": ["cats"],
        "variants": qualities.iter().map(|q| json!({"id": format!("{id}-{q}"),
            "channelRef": id, "quality": q, "streamUrl": "http://streams/1"}))
            .collect::<Vec<_>>()})
}

#[tokio::test]
async fn a_live_tv_library_s_channels_are_read_whole_at_every_sync() {
    let mut library = catalog_library("iptv");
    library.channels = vec![
        channel("tf1", "TF1", 10, &["HD", "FHD"]),
        channel("arte", "Arte", 10, &[]),
    ];
    library.thumbs.insert("channel.tf1".into(), vec![5u8; 4]);
    let movies = sample_library("movies");
    let setup = setup(vec![library, movies], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    synced(mirror, "movies", None).await;
    let names = async || {
        (mirror.channels(lib()).await.unwrap().into_iter())
            .map(|c| c.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(names().await, ["Arte", "TF1"]);
    let tf1 = mirror.channels(lib()).await.unwrap().pop().unwrap();
    assert_eq!(tf1.variants.as_ref().map(Vec::len), Some(2));
    assert_eq!(tf1.tags, Some(vec!["cats".to_owned()]));
    // Only a live TV library's are asked.
    let asked = |path: &str| {
        (setup.fake.requests().iter())
            .filter(|r| r.path.ends_with(path))
            .count()
    };
    assert_eq!(asked("/libraries/lib/channels"), 1);
    assert_eq!(asked("/libraries/movies/channels"), 0);

    // Its logo.
    let logo = ItemImage::from(&tf1);
    let image = mirror
        .artwork(lib(), &logo, ImageType::Poster, None)
        .await
        .unwrap();
    assert_eq!(image, Some(vec![5u8; 4]));

    // Gone from the server, with no deletion listed and nothing newer: the next sync
    // reads every channel again and removes it.
    setup.fake.edit("lib", |library| {
        library.channels.retain(|c| c["id"] != "arte");
    });
    sync_again(mirror, "lib").await;
    assert_eq!(names().await, ["TF1"]);
    let requests = setup.fake.requests();
    let last = (requests.iter().rev())
        .find(|r| r.path.ends_with("/libraries/lib/channels"))
        .unwrap();
    assert!(
        !last.query.iter().any(|(name, _)| name == "after"),
        "{last:?}"
    );
}

#[tokio::test]
async fn live_channel_events_are_written_and_a_playlist_refresh_syncs_again() {
    let mut library = catalog_library("iptv");
    library.channels = vec![channel("tf1", "TF1", 10, &["HD"])];
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let names = async || {
        (mirror.channels(lib()).await.unwrap().into_iter())
            .map(|c| c.name)
            .collect::<Vec<_>>()
    };

    // A channel told whole (a group added): written as it comes. The server holds
    // what it tells: a removal queues a sync, which reads its list.
    setup.fake.edit("lib", |library| {
        library.channels = vec![channel("m6", "M6", 20, &["SD"])];
    });
    setup.fake.send_event(
        "channels",
        "channels",
        json!({"library": "lib", "channels": [
            {"action": "added", "channel": channel("m6", "M6", 20, &["SD"])},
            {"action": "deleted", "channel": channel("tf1", "TF1", 10, &[])}
        ]}),
    );
    until("the live channel", async || names().await == ["M6"]).await;
    // The sync the removal queued is over before the next step.
    mirror.wait_idle().await;

    // A playlist refresh tells its channels without their streams: the library syncs
    // again, which reads them whole.
    setup.fake.edit("lib", |library| {
        library.channels = vec![
            channel("m6", "M6", 30, &["SD", "HD"]),
            channel("w9", "W9", 30, &[]),
        ];
    });
    let before = synced_at(mirror, "lib");
    let mut partial = channel("w9", "W9", 30, &[]);
    partial.as_object_mut().unwrap().remove("variants");
    setup.fake.send_event(
        "channels",
        "channels",
        json!({"library": "lib", "channels": [{"action": "added", "channel": partial}]}),
    );
    synced(mirror, "lib", before).await;
    assert_eq!(names().await, ["M6", "W9"]);
    let m6 = mirror.channels(lib()).await.unwrap().remove(0);
    assert_eq!(m6.variants.map(|v| v.len()), Some(2));
}

#[tokio::test]
async fn a_channel_told_while_a_pass_reads_the_list_outlives_its_sweep() {
    let mut library = catalog_library("iptv");
    library.channels = vec![channel("tf1", "TF1", 10, &["HD"])];
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // The pass reads the list before the channel is added, and gets it after.
    *setup.fake.late.lock().unwrap() = Some("/libraries/lib/channels".into());
    let gate = setup.fake.gate.lock().await;
    setup.fake.clear_requests();
    let before = synced_at(mirror, "lib");
    mirror.sync_library(lib());
    until("the pass reads the channels", async || {
        (setup.fake.requests().iter()).any(|r| r.path == "/libraries/lib/channels")
    })
    .await;
    setup.fake.send_event(
        "channels",
        "channels",
        json!({"library": "lib", "channels": [
            {"action": "added", "channel": channel("m6", "M6", 20, &["SD"])}]}),
    );
    until("the live channel", async || {
        mirror.channels(lib()).await.unwrap().len() == 2
    })
    .await;
    drop(gate);
    synced(mirror, "lib", before).await;
    let ids: Vec<String> = (mirror.channels(lib()).await.unwrap().into_iter())
        .map(|c| c.id)
        .collect();
    assert_eq!(ids, ["m6", "tf1"]);
}

#[tokio::test]
async fn a_channel_removed_while_a_pass_reads_the_list_is_swept_by_the_next() {
    let mut library = catalog_library("iptv");
    library.channels = vec![
        channel("tf1", "TF1", 10, &["HD"]),
        channel("m6", "M6", 10, &[]),
    ];
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;

    // The pass reads the list before the channel is removed, and gets it after.
    *setup.fake.late.lock().unwrap() = Some("/libraries/lib/channels".into());
    let gate = setup.fake.gate.lock().await;
    setup.fake.clear_requests();
    mirror.sync_library(lib());
    until("the pass reads the channels", async || {
        (setup.fake.requests().iter()).any(|r| r.path == "/libraries/lib/channels")
    })
    .await;
    setup.fake.edit("lib", |library| {
        library.channels.retain(|c| c["id"] != "m6");
    });
    setup.fake.send_event(
        "channels",
        "channels",
        json!({"library": "lib", "channels": [
            {"action": "deleted", "channel": channel("m6", "M6", 10, &[])}]}),
    );
    until("the removal", async || {
        mirror.channels(lib()).await.unwrap().len() == 1
    })
    .await;
    *setup.fake.late.lock().unwrap() = None;
    drop(gate);
    until("swept again", async || {
        let reads = (setup.fake.requests().iter())
            .filter(|r| r.path == "/libraries/lib/channels")
            .count();
        reads >= 2 && mirror.channels(lib()).await.unwrap().len() == 1
    })
    .await;
    mirror.wait_idle().await;
    let ids: Vec<String> = (mirror.channels(lib()).await.unwrap().into_iter())
        .map(|c| c.id)
        .collect();
    assert_eq!(ids, ["tf1"]);
}
