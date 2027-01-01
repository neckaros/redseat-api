//! The photo backup against the mirror's fake server, with a fake phone.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::Digest as _;

use super::*;
use crate::app::uploads::send::FileInfos;
use crate::mirror::tests::{
    FakeLibrary, FakeServer, TempDir, library_info, media, serie, server_api, sync_again, until,
};
use crate::mirror::{MirrorOptions, SyncKind, SyncState};
use crate::transport::{Body, Method, Request, Response};
use crate::types::deleted::RsDeleted;
use crate::types::element_type::ElementType;

mod deletions;
mod native;

/// A phone with photos, their bytes named by their id.
#[derive(Default)]
struct Phone {
    photos: Mutex<Vec<DevicePhoto>>,
    infos: Mutex<HashMap<String, FileInfos>>,
    /// The bytes of a photo when they are not its id's.
    bytes: Mutex<HashMap<String, Vec<u8>>>,
    /// What preparing a photo fails with.
    problems: Mutex<HashMap<String, PhotoError>>,
    /// Photos only in the cloud: refused in the background.
    cloud: Mutex<Vec<String>>,
    prepared: Mutex<Vec<String>>,
    queries: Mutex<Vec<PhotosQuery>>,
    /// The next pages fail with these.
    page_errors: Mutex<VecDeque<PhotoError>>,
    /// Every page says there is another at this cursor.
    stuck: Mutex<Option<String>>,
    dir: Option<TempDir>,
}

impl Phone {
    fn new() -> Arc<Phone> {
        Arc::new(Phone {
            dir: Some(TempDir::new()),
            ..Default::default()
        })
    }

    fn dir(&self) -> &Path {
        &self.dir.as_ref().unwrap().0
    }

    /// Takes a photo `id`, named `<id>.jpg`, at `created`.
    fn take(&self, id: &str, created: i64) {
        self.photos.lock().unwrap().push(DevicePhoto {
            id: id.to_owned(),
            filename: format!("{id}.jpg"),
            created,
        });
    }

    fn with(photos: &[(&str, i64)]) -> Arc<Phone> {
        let phone = Phone::new();
        for (id, created) in photos {
            phone.take(id, *created);
        }
        phone
    }

    fn fail(&self, id: &str, error: PhotoError) {
        self.problems.lock().unwrap().insert(id.to_owned(), error);
    }

    fn prepared(&self) -> Vec<String> {
        std::mem::take(&mut *self.prepared.lock().unwrap())
    }

    fn queries(&self) -> Vec<PhotosQuery> {
        std::mem::take(&mut *self.queries.lock().unwrap())
    }

    /// The copies prepared and not removed.
    fn copies(&self) -> usize {
        std::fs::read_dir(self.dir()).unwrap().count()
    }
}

#[async_trait::async_trait]
impl DevicePhotos for Phone {
    fn platform(&self) -> String {
        "ios".to_owned()
    }

    async fn photos(&self, query: PhotosQuery) -> std::result::Result<PhotosPage, PhotoError> {
        self.queries.lock().unwrap().push(query.clone());
        if let Some(error) = self.page_errors.lock().unwrap().pop_front() {
            return Err(error);
        }
        let mut photos = self.photos.lock().unwrap().clone();
        photos.retain(|photo| query.since.is_none_or(|since| photo.created >= since));
        photos.sort_by_key(|photo| photo.created);
        let start: usize = (query.after.as_deref()).map_or(0, |after| after.parse().unwrap_or(0));
        let end = (start + query.limit as usize).min(photos.len());
        let next = (self.stuck.lock().unwrap().clone())
            .or_else(|| (end < photos.len()).then(|| end.to_string()));
        Ok(PhotosPage {
            photos: photos[start.min(end)..end].to_vec(),
            next,
        })
    }

    async fn prepare(
        &self,
        id: String,
        background: bool,
    ) -> std::result::Result<PreparedPhoto, PhotoError> {
        self.prepared.lock().unwrap().push(id.clone());
        if let Some(error) = self.problems.lock().unwrap().get(&id) {
            return Err(error.clone());
        }
        if background && self.cloud.lock().unwrap().contains(&id) {
            return Err(PhotoError::Unavailable);
        }
        let path = self.dir().join(format!("copy-of-{id}.tmp"));
        std::fs::write(&path, self.bytes_of(&id)).unwrap();
        let infos = self.infos.lock().unwrap().get(&id).cloned();
        Ok(PreparedPhoto {
            file: SentFile {
                infos: infos.unwrap_or_default(),
                ..SentFile::new(path)
            },
            temporary: true,
        })
    }
}

impl Phone {
    fn bytes_of(&self, id: &str) -> Vec<u8> {
        let bytes = self.bytes.lock().unwrap().get(id).cloned();
        bytes.unwrap_or_else(|| format!("bytes of {id}").into_bytes())
    }
}

/// A photo the server got.
#[derive(Clone)]
struct Got {
    library: String,
    info: Value,
    body: Vec<u8>,
}

/// How the server answers the next photos.
enum Answer {
    Takes,
    Refuses(u16, Value),
    /// It takes the photo, and its answer is lost.
    Lost,
}

/// The routes of the fake server the backup uses.
#[derive(Default)]
struct Site {
    /// The medias, by the hash of their file.
    hashes: Mutex<HashMap<String, String>>,
    got: Mutex<Vec<Got>>,
    answers: Mutex<VecDeque<Answer>>,
    /// A proxy answers for the server, which is down.
    proxied: AtomicBool,
}

impl Site {
    fn answer(&self, request: &Request) -> Option<crate::Result<Response>> {
        let ok = |value: Value| Some(Ok(response(200, &value)));
        let path: Vec<&str> = request.path.trim_start_matches('/').split('/').collect();
        match path[..] {
            ["ping"] if self.proxied.load(Ordering::SeqCst) => {
                Some(Err(Error::from_status(502, None, b"")))
            }
            ["ping"] => ok(json!({})),
            ["libraries", _, "medias", "exist"] => {
                let hash = (request.query.iter())
                    .find(|(name, _)| name == "hash")
                    .map(|(_, value)| value.clone())
                    .unwrap();
                match self.hashes.lock().unwrap().get(&hash) {
                    Some(id) => ok(json!({"exist": true, "media": media(id, 1, json!({}))})),
                    None => ok(json!({"exist": false})),
                }
            }
            ["libraries", library, "medias"] if request.method == Method::Post => {
                let Some(Body::Bytes { data, .. }) = &request.body else {
                    panic!("not a file");
                };
                let answer = self.answers.lock().unwrap().pop_front();
                Some(self.take(library, data, answer.unwrap_or(Answer::Takes)))
            }
            _ => None,
        }
    }

    /// Answers a photo sent.
    fn take(&self, library: &str, body: &[u8], answer: Answer) -> crate::Result<Response> {
        if let Answer::Refuses(status, value) = answer {
            let body = value.to_string().into_bytes();
            return Err(Error::from_status(status, None, &body));
        }
        let info = info_of(body);
        let id = format!("m-{}", info["origin"]["id"].as_str().unwrap());
        let hash = info["md5"].as_str().unwrap().to_owned();
        self.hashes.lock().unwrap().insert(hash, id.clone());
        self.got.lock().unwrap().push(Got {
            library: library.to_owned(),
            info,
            body: body.to_vec(),
        });
        match answer {
            Answer::Lost => Err(Error::Network {
                message: "the answer was lost".into(),
                path: None,
            }),
            _ => Ok(response(200, &media(&id, 1, json!({})))),
        }
    }

    /// The origin ids of the photos got, in order.
    fn ids(&self) -> Vec<String> {
        (self.got.lock().unwrap().iter())
            .map(|got| got.info["origin"]["id"].as_str().unwrap().to_owned())
            .collect()
    }

    fn answers(&self, answers: impl IntoIterator<Item = Answer>) {
        self.answers.lock().unwrap().extend(answers);
    }
}

fn response(status: u16, value: &Value) -> Response {
    Response {
        status,
        headers: vec![],
        body: value.to_string().into_bytes(),
    }
}

/// The `info` part of a multipart body, the first.
fn info_of(body: &[u8]) -> Value {
    let start = find(body, b"\r\n\r\n") + 4;
    let end = start + find(&body[start..], b"\r\n--");
    serde_json::from_slice(&body[start..end]).unwrap()
}

fn find(bytes: &[u8], what: &[u8]) -> usize {
    (bytes.windows(what.len()))
        .position(|window| window == what)
        .unwrap()
}

fn holds(bytes: &[u8], what: &[u8]) -> bool {
    bytes.windows(what.len()).any(|window| window == what)
}

fn sha256(data: &[u8]) -> String {
    format!("{:x}", sha2::Sha256::digest(data))
}

struct Setup {
    dir: TempDir,
    fake: Arc<FakeServer>,
    site: Arc<Site>,
    phone: Arc<Phone>,
    copy: ServerCopy,
    backup: PhotoBackup,
    heard: Arc<Mutex<Vec<PhotoBackupEvent>>>,
}

impl Setup {
    /// The backup of `phone` to these libraries (id, encrypted), on for each.
    async fn new(phone: Arc<Phone>, libraries: &[(&str, bool)]) -> Setup {
        let libraries = (libraries.iter())
            .map(|(id, crypt)| FakeLibrary::empty(library_info(id, *crypt)))
            .collect();
        let setup = Setup::off(phone, libraries).await;
        for library in setup.backup.state().libraries {
            (setup.backup.set_enabled(&library.library, true).await).unwrap();
        }
        setup
    }

    async fn plain(photos: &[(&str, i64)]) -> Setup {
        Setup::new(Phone::with(photos), &[("photos", false)]).await
    }

    /// The same, the backup off everywhere.
    async fn off(phone: Arc<Phone>, libraries: Vec<FakeLibrary>) -> Setup {
        let dir = TempDir::new();
        let fake = FakeServer::new(libraries);
        let site = Arc::new(Site::default());
        let routes = Arc::clone(&site);
        *fake.plugins.lock().unwrap() = Some(Arc::new(move |request| routes.answer(request)));
        let copy = open_copy(&dir, &fake).await;
        let (backup, heard) = open(&copy, &phone).await;
        Setup {
            dir,
            fake,
            site,
            phone,
            copy,
            backup,
            heard,
        }
    }

    /// The app is killed, then opened again on the same copy.
    async fn restart(mut self) -> Setup {
        self.stop().await;
        self.copy = open_copy(&self.dir, &self.fake).await;
        (self.backup, self.heard) = open(&self.copy, &self.phone).await;
        self
    }

    async fn stop(&self) {
        self.copy.close().await;
    }

    async fn run(&self) -> BackupPass {
        self.backup.run(BackupMode::Foreground).await.unwrap()
    }

    /// The row of a photo in the library `photos`.
    async fn row(&self, id: &str) -> Option<BackupPhoto> {
        self.row_in("photos", id).await
    }

    async fn row_in(&self, library: &str, id: &str) -> Option<BackupPhoto> {
        let filter = PhotoFilter::Photos {
            library: Some(library.to_owned()),
            ids: vec![id.to_owned()],
        };
        self.backup.store().photos(filter).await.unwrap().pop()
    }

    async fn state_of(&self, id: &str) -> Option<PhotoState> {
        self.row(id).await.map(|row| row.state)
    }

    /// The time of a photo's next try comes.
    async fn time_comes(&self, id: &str) {
        let row = self.row(id).await.unwrap();
        assert!(row.next_try > now_ms(), "{row:?}");
        let due = BackupPhoto {
            next_try: 1,
            ..row.clone()
        };
        let saved = self.backup.store().update_photos(vec![(row, due)]).await;
        assert!(saved.unwrap());
    }

    /// Puts a media sent from a photo in the library and its copy.
    async fn add_media(&self, id: &str, modified: i64, origin: Value) {
        let mut item = media(id, modified, json!({}));
        item["origin"] = origin;
        self.fake
            .edit("photos", |library| library.medias.push(item));
        sync_again(self.copy.mirror(), "photos").await;
        assert!(self.in_copy(id).await);
    }

    async fn in_copy(&self, media: &str) -> bool {
        let found = self.copy.mirror().media("photos", media).await.unwrap();
        found.is_some()
    }
}

async fn open_copy(dir: &TempDir, fake: &Arc<FakeServer>) -> ServerCopy {
    let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
        .await
        .unwrap();
    connect(&copy, fake).await;
    copy
}

async fn connect(copy: &ServerCopy, fake: &Arc<FakeServer>) {
    let api = Arc::clone(fake);
    copy.connect(async move { Ok::<_, Error>(server_api(api)) });
    until("connected", async || {
        !copy.mirror().libraries().await.unwrap().is_empty()
            && copy.api().is_some()
            && fake.has_event_stream()
    })
    .await;
    copy.mirror().wait_idle().await;
}

type Heard = Arc<Mutex<Vec<PhotoBackupEvent>>>;

async fn open(copy: &ServerCopy, phone: &Arc<Phone>) -> (PhotoBackup, Heard) {
    let heard = Heard::default();
    let hears = Arc::clone(&heard);
    let phone: Arc<dyn DevicePhotos> = Arc::clone(phone) as _;
    let backup = PhotoBackup::open(copy.clone(), phone, None, move |event| {
        hears.lock().unwrap().push(event);
    })
    .await
    .unwrap();
    (backup, heard)
}

fn origin(id: &str) -> Value {
    json!({"platform": "ios", "type": null, "id": id, "file": format!("{id}.jpg")})
}

/// [`origin`] as an encrypted library has it: its file name encrypted.
fn encrypted_origin(id: &str, file: &str) -> Value {
    let key = redseat_crypto::derive_text_key("secret");
    let mut origin = origin(id);
    origin["file"] = redseat_crypto::encrypt_text(&key, file).unwrap().into();
    origin
}

#[tokio::test]
async fn photos_go_to_a_plain_library_the_oldest_first() {
    let setup = Setup::plain(&[("b", 2000), ("a", 1000)]).await;
    setup.phone.infos.lock().unwrap().insert(
        "a".into(),
        FileInfos {
            lat: Some(48.5),
            long: Some(-2.25),
            width: Some(4000),
            model: Some("Camera".into()),
            ..Default::default()
        },
    );
    let pass = setup.run().await;
    assert_eq!((pass.sent, pass.already_there, pass.failed), (2, 0, 0));
    assert_eq!((pass.total, pass.next, pass.stopped), (2, None, None));
    assert_eq!(setup.site.ids(), ["a", "b"]);
    let got = setup.site.got.lock().unwrap().clone();
    assert_eq!(got[0].library, "photos");
    // The listed name and date, not those of the copy made for the send.
    let info = &got[0].info;
    assert_eq!(info["name"], "a.jpg");
    assert_eq!(info["created"], 1000);
    assert_eq!(info["origin"], origin("a"));
    assert_eq!((&info["lat"], &info["long"]), (&json!(48.5), &json!(-2.25)));
    // The server reads the rest of the file.
    assert!(info["width"].is_null() && info["model"].is_null(), "{info}");
    assert!(got[1].info["lat"].is_null());
    assert!(holds(&got[0].body, b"bytes of a"));
    // Linked, both ways; the copies made are removed.
    let backup = &setup.backup;
    let medias = backup
        .medias_of("photos", vec!["a".into(), "x".into()])
        .await;
    assert_eq!(medias.unwrap(), [("a".into(), "m-a".into())].into());
    let photos = backup
        .photos_of("photos", vec!["m-b".into(), "x".into()])
        .await;
    assert_eq!(photos.unwrap(), [("m-b".into(), vec!["b".into()])].into());
    let backed = backup.backed_up(vec!["a".into(), "x".into()]).await;
    assert_eq!(backed.unwrap(), ["a".to_owned()].into());
    assert_eq!(setup.phone.copies(), 0);
    let state = backup.state();
    assert_eq!(state.phase, BackupPhase::Completed);
    assert_eq!(state.libraries[0].counts.done, 2);
    assert_eq!(state.message(), "2 uploaded");
    assert_eq!(state.status(), "Backup complete");
    // Nothing more to do.
    let pass = setup.run().await;
    assert_eq!((pass.sent, pass.already_there, pass.total), (0, 0, 0));
    assert_eq!(setup.site.ids().len(), 2);
    let links = PhotoBackupEvent::Links {
        library: "photos".into(),
    };
    assert!(setup.heard.lock().unwrap().contains(&links));
}

#[tokio::test]
async fn an_encrypted_library_is_sent_to_unlocked_and_in_the_foreground() {
    let phone = Phone::with(&[("a", 1000)]);
    let infos = FileInfos {
        width: Some(4000),
        height: Some(3000),
        model: Some("Camera".into()),
        ..Default::default()
    };
    phone.infos.lock().unwrap().insert("a".into(), infos);
    let setup = Setup::new(phone, &[("photos", true)]).await;
    // Its passphrase not set.
    assert!(setup.backup.state().libraries[0].locked);
    let pass = setup.run().await;
    assert_eq!((pass.sent, pass.locked), (0, vec!["photos".to_owned()]));
    let mirror = setup.copy.mirror();
    mirror.set_passphrase("photos", "secret").await.unwrap();
    assert!(!setup.backup.state().libraries[0].locked);
    // Set, but in the background.
    let pass = setup.backup.run(BackupMode::Background).await.unwrap();
    assert_eq!((pass.sent, pass.locked), (0, vec!["photos".to_owned()]));
    assert!(setup.site.ids().is_empty());
    assert!(setup.phone.prepared().is_empty());

    let pass = setup.run().await;
    assert_eq!((pass.sent, pass.locked), (1, vec![]));
    let got = setup.site.got.lock().unwrap().clone();
    let info = &got[0].info;
    assert_eq!((&info["width"], &info["mp"]), (&json!(4000), &json!(12)));
    assert_eq!(info["model"], "Camera");
    // Its name is nowhere in clear.
    let (platform, id) = (&info["origin"]["platform"], &info["origin"]["id"]);
    assert_eq!((platform, id), (&json!("ios"), &json!("a")));
    let key = redseat_crypto::derive_text_key("secret");
    let file = info["origin"]["file"].as_str().unwrap();
    assert_eq!(redseat_crypto::decrypt_text(&key, file).unwrap(), "a.jpg");
    assert!(!info.to_string().contains("a.jpg"), "{info}");
    assert!(!holds(&got[0].body, b"a.jpg"));
    assert!(info["iv"].is_string());
    assert!(!holds(&got[0].body, b"bytes of a"));
}

/// Found by their encrypted names as by clear ones: a photo of another phone with the same
/// id is never taken for this phone's, which would never be sent.
#[tokio::test]
async fn a_photo_an_encrypted_library_has_is_linked_by_its_name() {
    let phone = Phone::with(&[("a", 1000), ("b", 2000), ("c", 3000)]);
    let setup = Setup::new(phone, &[("photos", true)]).await;
    setup
        .add_media("m1", 10, encrypted_origin("a", "a.jpg"))
        .await;
    // Sent by an older app: its name in clear.
    setup.add_media("m2", 20, origin("b")).await;
    // Another phone's.
    setup
        .add_media("m3", 30, encrypted_origin("c", "other.jpg"))
        .await;
    let mirror = setup.copy.mirror();
    mirror.set_passphrase("photos", "secret").await.unwrap();

    let pass = setup.run().await;
    assert_eq!((pass.sent, pass.already_there, pass.failed), (1, 2, 0));
    for (photo, media) in [("a", "m1"), ("b", "m2"), ("c", "m-c")] {
        let row = setup.row(photo).await.unwrap();
        assert_eq!(row.media.as_deref(), Some(media), "{photo}");
    }
    assert_eq!(setup.site.ids(), ["c"]);
}

#[tokio::test]
async fn an_app_killed_while_sending_sends_the_photo_again() {
    let setup = Setup::plain(&[("a", 1000), ("b", 2000)]).await;
    *setup.fake.held.lock().unwrap() = Some("/libraries/photos/medias".into());
    let held = setup.fake.gate.lock().await;
    let backup = setup.backup.clone();
    let pass = tokio::spawn(async move { backup.run(BackupMode::Foreground).await });
    until("sending", async || {
        setup.backup.state().phase == BackupPhase::Sending
    })
    .await;
    setup.stop().await;
    pass.abort();
    let _ = pass.await;
    drop(held);
    *setup.fake.held.lock().unwrap() = None;

    let setup = setup.restart().await;
    assert_eq!(setup.state_of("a").await, Some(PhotoState::Waiting));
    setup.run().await;
    for id in ["a", "b"] {
        assert_eq!(setup.state_of(id).await, Some(PhotoState::Done), "{id}");
    }
    // Each is on the server once, whether or not it got the first send.
    let mut ids = setup.site.ids();
    ids.sort();
    assert_eq!(ids, ["a", "b"]);
}

#[tokio::test]
async fn a_photo_whose_answer_was_lost_is_found_there() {
    let setup = Setup::plain(&[("a", 1000)]).await;
    setup.site.answers([Answer::Lost]);
    let pass = setup.run().await;
    // The server answers: a failure of this photo, tried again later.
    assert_eq!((pass.sent, pass.stopped), (0, None));
    let row = setup.row("a").await.unwrap();
    assert_eq!((row.state, row.attempts), (PhotoState::Waiting, 1));
    assert_eq!(row.problem, Some(PhotoProblem::Server));
    setup.time_comes("a").await;
    let pass = setup.run().await;
    assert_eq!((pass.sent, pass.already_there), (0, 1));
    assert_eq!(setup.row("a").await.unwrap().media.as_deref(), Some("m-a"));
    assert_eq!(setup.site.ids(), ["a"]);
}

#[tokio::test]
async fn a_photo_the_library_has_is_linked() {
    let phone = Phone::with(&[
        ("a", 1000),
        ("b", 2000),
        ("c", 3000),
        ("d", 4000),
        ("e", 5000),
    ]);
    let setup = Setup::new(phone, &[("photos", false)]).await;
    setup.add_media("m1", 10, origin("a")).await;
    // Sent by an old app, without a file name.
    let old = json!({"platform": "ios", "type": null, "id": "b"});
    setup.add_media("m2", 20, old).await;
    // Another phone's photo of the same id: another name.
    let other = json!({"platform": "ios", "type": null, "id": "c", "file": "other.jpg"});
    setup.add_media("m3", 30, other).await;
    // The same file, added from elsewhere.
    let hash = sha256(b"bytes of d");
    setup.site.hashes.lock().unwrap().insert(hash, "m4".into());
    // `c` is sent, then `e` is added by another device between the question and the send.
    let there = json!({"error": {"value": {"type": "DUPLICATE", "id": "m5", "element": {}}}});
    setup
        .site
        .answers([Answer::Takes, Answer::Refuses(409, there)]);

    let pass = setup.run().await;
    assert_eq!((pass.sent, pass.already_there, pass.failed), (1, 4, 0));
    for (photo, media) in [
        ("a", "m1"),
        ("b", "m2"),
        ("c", "m-c"),
        ("d", "m4"),
        ("e", "m5"),
    ] {
        let row = setup.row(photo).await.unwrap();
        assert_eq!(row.media.as_deref(), Some(media), "{photo}");
        assert_eq!(row.state, PhotoState::Done);
    }
    // Those found by their origin are not even read.
    assert_eq!(setup.phone.prepared(), ["c", "d", "e"]);
    assert_eq!(setup.site.ids(), ["c"]);
    assert_eq!(
        setup.backup.state().message(),
        "1 uploaded · 4 already on server"
    );
}

#[test]
fn the_wait_doubles_up_to_six_hours() {
    let seconds = |attempts| retry_delay(attempts).as_secs();
    assert_eq!([seconds(1), seconds(2), seconds(3)], [30, 60, 120]);
    assert_eq!(seconds(10), 30 * 512);
    assert_eq!([seconds(11), seconds(500)], [6 * 3600; 2]);
}

#[tokio::test]
async fn a_failure_of_the_server_is_tried_again_later_and_later() {
    let setup = Setup::plain(&[("a", 1000)]).await;
    for (attempt, status) in [(1, 500), (2, 429), (3, 403), (4, 409)] {
        setup.site.answers([Answer::Refuses(status, json!({}))]);
        let before = now_ms();
        let pass = setup.run().await;
        assert_eq!((pass.sent, pass.failed), (0, 0));
        let row = setup.row("a").await.unwrap();
        assert_eq!((row.state, row.attempts), (PhotoState::Waiting, attempt));
        let wait = millis(retry_delay(attempt));
        assert!((before + wait..=now_ms() + wait).contains(&row.next_try));
        assert_eq!(pass.next, Some(row.next_try));
        assert_eq!(setup.backup.state().phase, BackupPhase::Waiting);
        // Not before its time.
        setup.phone.prepared();
        setup.run().await;
        assert!(setup.phone.prepared().is_empty());
        setup.time_comes("a").await;
    }
    assert_eq!(setup.run().await.sent, 1);
    let row = setup.row("a").await.unwrap();
    assert_eq!((row.problem, row.next_try), (None, 0));
}

#[tokio::test]
async fn a_photo_refused_waits_for_the_user() {
    let setup = Setup::plain(&[("a", 1000), ("b", 2000)]).await;
    setup.site.answers([Answer::Refuses(400, json!({}))]);
    let pass = setup.run().await;
    // Those after it are sent.
    assert_eq!((pass.sent, pass.failed, pass.next), (1, 1, None));
    let failed = setup.backup.failed("photos").await.unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].photo.id, "a");
    assert_eq!(failed[0].problem, Some(PhotoProblem::Refused));
    let state = setup.backup.state();
    assert_eq!(state.message(), "1 uploaded · 1 need attention");
    assert_eq!(
        state.status(),
        "Backup incomplete · 1 photo needs attention"
    );
    assert_eq!(setup.run().await.total, 0);
    let retried = setup.backup.retry("photos", vec!["a".into()]).await;
    retried.unwrap();
    assert_eq!(setup.run().await.sent, 1);
    assert_eq!(setup.backup.state().failed(), 0);
}

#[tokio::test]
async fn what_the_phone_cannot_give() {
    let setup = Setup::plain(&[("gone", 1), ("cloud", 2), ("odd", 3), ("fine", 4)]).await;
    setup.phone.fail("gone", PhotoError::Gone);
    let odd = PhotoError::Other {
        message: "?".into(),
    };
    setup.phone.fail("odd", odd);
    setup.phone.cloud.lock().unwrap().push("cloud".into());
    let pass = setup.backup.run(BackupMode::Background).await.unwrap();
    assert_eq!((pass.sent, pass.failed), (1, 0));
    // No longer on the phone: forgotten.
    assert_eq!(setup.row("gone").await, None);
    let row = setup.row("odd").await.unwrap();
    assert_eq!(row.problem, Some(PhotoProblem::Unreadable));
    // Not downloaded in the background, and not counted against it.
    let row = setup.row("cloud").await.unwrap();
    assert_eq!((row.attempts, row.next_try), (0, 0));
    // It is still to send, even alone.
    setup
        .backup
        .photos_deleted(vec!["odd".into()])
        .await
        .unwrap();
    setup.phone.fail("odd", PhotoError::Gone);
    let before = now_ms();
    let pass = setup.backup.run(BackupMode::Background).await.unwrap();
    assert!(pass.next.unwrap() >= before + millis(RETRY_FIRST));
    assert_eq!(setup.backup.state().phase, BackupPhase::Waiting);
    assert_eq!(setup.run().await.sent, 1);
    assert_eq!(setup.state_of("cloud").await, Some(PhotoState::Done));

    setup.phone.take("later", 5);
    setup.phone.fail("later", PhotoError::Unavailable);
    setup.backup.photos_changed().await.unwrap();
    setup.run().await;
    let row = setup.row("later").await.unwrap();
    assert_eq!(row.problem, Some(PhotoProblem::Unavailable));
    assert_eq!(row.attempts, 1);
    // Due, but passed over in the background: the next pass is not at once, for ever.
    setup.time_comes("later").await;
    let before = now_ms();
    let pass = setup.backup.run(BackupMode::Background).await.unwrap();
    assert!(pass.next.unwrap() >= before + millis(RETRY_FIRST));
}

#[tokio::test]
async fn without_the_server_the_pass_stops_and_counts_nothing() {
    let setup = Setup::plain(&[("a", 1000), ("b", 2000)]).await;
    setup.fake.go_down();
    let before = now_ms();
    let pass = setup.run().await;
    assert_eq!(pass.stopped, Some(PassStop::Offline));
    assert!(pass.next.unwrap() >= before + millis(RETRY_FIRST));
    for id in ["a", "b"] {
        let row = setup.row(id).await.unwrap();
        assert_eq!((row.attempts, row.next_try), (0, 0), "{id}");
        assert_eq!(row.state, PhotoState::Waiting);
    }
    // It stopped at the first.
    assert!(setup.phone.prepared().len() <= 1);
    setup.fake.down.store(false, Ordering::SeqCst);
    until("back", async || setup.fake.has_event_stream()).await;
    assert_eq!(setup.run().await.sent, 2);
}

/// Each photo would be read, then fail alike.
#[tokio::test]
async fn a_server_down_behind_a_proxy_or_a_token_refused_stops_the_pass() {
    let setup = Setup::plain(&[("a", 1000), ("b", 2000)]).await;
    for (status, proxied) in [(502, true), (401, false)] {
        setup.site.proxied.store(proxied, Ordering::SeqCst);
        setup.site.answers([Answer::Refuses(status, json!({}))]);
        setup.phone.prepared();
        let pass = setup.run().await;
        assert_eq!(pass.stopped, Some(PassStop::Offline), "{status}");
        assert_eq!(setup.phone.prepared(), ["a"], "{status}");
        let row = setup.row("a").await.unwrap();
        assert_eq!((row.state, row.attempts), (PhotoState::Waiting, 0));
    }
    assert_eq!(setup.run().await.sent, 2);
}

#[tokio::test]
async fn off_forgets_what_waits_and_on_looks_at_everything_again() {
    let setup = Setup::plain(&[("a", 1000), ("b", 2000), ("c", 3000)]).await;
    setup.site.answers([
        Answer::Takes,
        Answer::Refuses(400, json!({})),
        Answer::Refuses(500, json!({})),
    ]);
    setup.run().await;
    setup.backup.set_enabled("photos", false).await.unwrap();
    assert!(!setup.backup.state().libraries[0].enabled);
    assert_eq!(setup.state_of("a").await, Some(PhotoState::Done));
    assert_eq!(setup.row("b").await, None);
    assert_eq!(setup.row("c").await, None);
    setup.phone.queries();
    setup.phone.take("old", 1);
    let pass = setup.run().await;
    assert_eq!((pass.sent, pass.total), (0, 0));
    assert!(setup.phone.queries().is_empty());

    setup.backup.set_enabled("photos", true).await.unwrap();
    let pass = setup.run().await;
    // Every photo is listed; the one linked is not sent again.
    assert_eq!(setup.phone.queries()[0].since, None);
    assert_eq!(pass.sent, 3);
    assert_eq!(setup.site.ids(), ["a", "old", "b", "c"]);
    // The setting is kept.
    let setup = setup.restart().await;
    assert!(setup.backup.state().libraries[0].enabled);
}

#[tokio::test]
async fn what_another_version_backed_up_is_taken_over() {
    let photos = [("sent", 1000), ("deleted", 2000), ("new", 3000)];
    let library = FakeLibrary::empty(library_info("photos", false));
    let setup = Setup::off(Phone::with(&photos), vec![library]).await;
    let known = |id: &str, media: Option<&str>| KnownPhoto {
        photo: DevicePhoto {
            id: id.into(),
            filename: format!("{id}.jpg"),
            // The other version did not always know it.
            created: 0,
        },
        media: media.map(str::to_owned),
    };
    let list = vec![known("sent", Some("m")), known("deleted", None)];
    let elsewhere = setup.backup.take_over("not-here", list.clone()).await;
    assert_eq!(elsewhere.unwrap_err().kind(), ErrorKind::NotFound);

    setup.backup.take_over("photos", list).await.unwrap();
    assert_eq!(setup.backup.state().libraries[0].counts.done, 1);
    setup.backup.set_enabled("photos", true).await.unwrap();
    assert_eq!(setup.run().await.sent, 1);
    assert_eq!(setup.site.ids(), ["new"]);
    let links = (setup.backup.photos_of("photos", vec!["m".into()]).await).unwrap();
    assert_eq!(links["m"], ["sent"]);
    // Nobody is asked about a deletion of before.
    assert_eq!(setup.backup.photos_to_delete().await.unwrap(), []);

    // Asked again, what happened since stays.
    let again = vec![known("new", None), known("sent", Some("other"))];
    setup.backup.take_over("photos", again).await.unwrap();
    let ids = ["sent", "deleted", "new", "unknown"].map(str::to_owned);
    let mut rows = (setup.backup.photos("photos", ids.to_vec()).await).unwrap();
    rows.sort_by(|a, b| a.photo.id.cmp(&b.photo.id));
    let rows: Vec<_> = (rows.iter())
        .map(|row| (row.photo.id.as_str(), row.state, row.media.as_deref()))
        .collect();
    assert_eq!(
        rows,
        [
            ("deleted", PhotoState::Deleted, None),
            ("new", PhotoState::Done, Some("m-new")),
            ("sent", PhotoState::Done, Some("m")),
        ]
    );
}

/// One listed before it was taken over is not sent.
#[tokio::test]
async fn a_photo_that_waits_takes_what_is_known() {
    let setup = Setup::plain(&[("a", 1000)]).await;
    setup.site.answers([Answer::Refuses(500, json!({}))]);
    setup.run().await;
    let row = setup.row("a").await.unwrap();
    assert_eq!(row.state, PhotoState::Waiting);
    let known = KnownPhoto {
        photo: row.photo,
        media: None,
    };
    setup.backup.take_over("photos", vec![known]).await.unwrap();
    assert_eq!(setup.state_of("a").await, Some(PhotoState::Deleted));
    assert_eq!(setup.run().await.total, 0);
}

#[tokio::test]
async fn off_stops_the_photo_being_sent() {
    let setup = Setup::plain(&[("a", 1000)]).await;
    *setup.fake.held.lock().unwrap() = Some("/libraries/photos/medias".into());
    let held = setup.fake.gate.lock().await;
    let backup = setup.backup.clone();
    let pass = tokio::spawn(async move { backup.run(BackupMode::Foreground).await });
    until("sending", async || {
        setup.backup.state().phase == BackupPhase::Sending
    })
    .await;
    setup.backup.set_enabled("photos", false).await.unwrap();
    // It ends though the server never answers.
    let pass = tokio::time::timeout(Duration::from_secs(5), pass).await;
    assert_eq!(pass.unwrap().unwrap().unwrap().sent, 0);
    assert_eq!(setup.row("a").await, None);
    assert_eq!(setup.phone.copies(), 0);
    drop(held);
}

#[tokio::test]
async fn only_photo_libraries_the_user_may_add_to() {
    let mut movies = library_info("movies", false);
    movies["type"] = json!("movies");
    let mut read = library_info("read", false);
    read["roles"] = json!(["read"]);
    let infos = [library_info("photos", false), movies, read];
    let libraries = infos.into_iter().map(FakeLibrary::empty).collect();
    let setup = Setup::off(Phone::with(&[("a", 1)]), libraries).await;
    let listed = setup.backup.state().libraries;
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (listed[0].library.as_str(), listed[0].enabled),
        ("photos", false)
    );
    for library in ["movies", "read", "unknown"] {
        let refused = setup.backup.set_enabled(library, true).await;
        assert_eq!(refused.unwrap_err().kind(), ErrorKind::Forbidden);
    }
    assert_eq!(setup.run().await.sent, 0);
}

#[tokio::test]
async fn libraries_go_in_turn() {
    let phone = Phone::with(&[("a", 1000)]);
    let setup = Setup::new(phone, &[("one", false), ("two", false)]).await;
    let order = |setup: &Setup| -> Vec<String> {
        let mut got = setup.site.got.lock().unwrap();
        std::mem::take(&mut *got)
            .into_iter()
            .map(|got| got.library)
            .collect()
    };
    // The same file goes to both: the fake server has one list of hashes.
    let forget = |setup: &Setup| setup.site.hashes.lock().unwrap().clear();
    let mut passes = Vec::new();
    for id in ["b", "c"] {
        // A pass stopped in its first library.
        *setup.fake.held.lock().unwrap() = Some(format!(
            "/libraries/{}/medias",
            if id == "b" { "one" } else { "two" }
        ));
        let held = setup.fake.gate.lock().await;
        let backup = setup.backup.clone();
        let pass = tokio::spawn(async move { backup.run(BackupMode::Foreground).await });
        until("sending", async || {
            setup.backup.state().phase == BackupPhase::Sending
        })
        .await;
        passes.push(setup.backup.state().library.unwrap());
        setup.backup.cancel();
        let pass = pass.await.unwrap().unwrap();
        assert_eq!(pass.stopped, Some(PassStop::Cancelled));
        assert!(pass.next.is_some());
        drop(held);
    }
    // The second began with the other.
    assert_eq!(passes, ["one", "two"]);
    *setup.fake.held.lock().unwrap() = None;
    forget(&setup);
    order(&setup);
    let pass = setup.run().await;
    assert_eq!(pass.sent + pass.already_there, 2);
    let state = setup.backup.state();
    assert!(state.libraries.iter().all(|l| l.counts.done == 1));
    // One after the other in the same pass, the last begun last.
    assert_eq!(order(&setup)[0], "one");
}

#[tokio::test]
async fn one_pass_at_a_time() {
    let setup = Setup::plain(&[("a", 1000)]).await;
    let (first, second) = tokio::join!(setup.run(), setup.run());
    assert_eq!(first.sent + second.sent, 1);
    assert_eq!(setup.site.ids(), ["a"]);
}

#[tokio::test]
async fn a_scan_goes_on_from_where_it_stopped() {
    let photos: Vec<(String, i64)> = (0..250).map(|n| (format!("p{n:03}"), n)).collect();
    let photos: Vec<(&str, i64)> = photos.iter().map(|(id, n)| (id.as_str(), *n)).collect();
    let setup = Setup::plain(&photos).await;
    // The second page fails: what the first had is sent all the same.
    let gone = || PhotoError::Other {
        message: "not allowed".into(),
    };
    setup.phone.page_errors.lock().unwrap().push_back(gone());
    let pass = setup.run().await;
    assert!(pass.unlisted);
    assert_eq!(pass.sent, 0);
    setup.phone.queries();
    let library = &setup.backup.store().photo_backups().await.unwrap()[0];
    assert_eq!(library.scan.started, None);

    // The first page, then nothing.
    let mut listed = library.clone();
    begin_scan(&mut listed.scan, listed.asked, now_ms());
    listed.scan.after = Some("100".into());
    let store = setup.backup.store();
    let first = setup.phone.photos.lock().unwrap()[..100].to_vec();
    store
        .add_photos("photos", first, listed.scan)
        .await
        .unwrap();
    let pass = setup.run().await;
    assert_eq!((pass.sent, pass.unlisted), (250, false));
    let asked: Vec<_> = (setup.phone.queries().into_iter())
        .map(|query| query.after)
        .collect();
    assert_eq!(asked, [Some("100".into()), Some("200".into())]);

    // Then only what was taken since, with an overlap.
    let now = now_ms();
    setup.phone.take("new", now);
    let pass = setup.run().await;
    assert_eq!(pass.sent, 1);
    let queries = setup.phone.queries();
    assert_eq!(queries.len(), 1);
    let since = queries[0].since.unwrap();
    assert!(since <= now - millis(SCAN_OVERLAP) && since > now - 2 * millis(SCAN_OVERLAP));
    // All again when the app says they changed.
    setup.phone.take("imported", 5);
    assert_eq!(setup.run().await.sent, 0);
    setup.phone.queries();
    setup.backup.photos_changed().await.unwrap();
    assert_eq!(setup.run().await.sent, 1);
    assert_eq!(setup.phone.queries()[0].since, None);
    assert!(setup.run().await.total == 0 && setup.phone.queries()[0].since.is_some());
}

#[tokio::test]
async fn a_cursor_no_longer_valid_starts_the_scan_again() {
    let setup = Setup::plain(&[("a", 1000)]).await;
    let store = setup.backup.store();
    let mut scan = PhotoScan::default();
    begin_scan(&mut scan, 0, now_ms());
    scan.after = Some("77".into());
    store
        .add_photos("photos", vec![], scan.clone())
        .await
        .unwrap();
    (setup.phone.page_errors.lock().unwrap()).push_back(PhotoError::Cursor);
    let pass = setup.run().await;
    assert_eq!((pass.sent, pass.unlisted), (1, false));
    let queries = setup.phone.queries();
    assert_eq!(queries[0].after.as_deref(), Some("77"));
    assert_eq!(queries[1].after, None);

    // A cursor that does not advance ends the scan: it starts again at the next pass.
    setup.backup.photos_changed().await.unwrap();
    *setup.phone.stuck.lock().unwrap() = Some("0".into());
    assert!(setup.run().await.unlisted);
    assert!(setup.phone.queries().len() <= 3);
    *setup.phone.stuck.lock().unwrap() = None;
    assert!(!setup.run().await.unlisted);
    assert_eq!(setup.phone.queries()[0].after, None);
}

#[test]
fn a_scan_is_full_at_first_once_a_day_and_when_asked() {
    let day = millis(FULL_SCAN_EVERY);
    let now = 10 * day;
    let mut scan = PhotoScan::default();
    begin_scan(&mut scan, 0, now);
    assert_eq!((scan.started, scan.since), (Some(now), None));
    end_scan(&mut scan);
    assert_eq!((scan.last, scan.last_full), (Some(now), Some(now)));

    let again = |asked, now| {
        let mut scan = scan.clone();
        begin_scan(&mut scan, asked, now);
        scan.since
    };
    let since = Some(now - millis(SCAN_OVERLAP));
    assert_eq!(again(0, now + 1), since);
    assert_eq!(again(0, now + day - 1), since);
    assert_eq!(again(0, now + day), None);
    assert_eq!(again(1, now + 1), None);
    // The clock went back.
    assert_eq!(again(0, now - 1), None);
    // One of the new photos does not count as a full one.
    begin_scan(&mut scan, 0, now + 5);
    end_scan(&mut scan);
    assert_eq!((scan.last, scan.last_full), (Some(now + 5), Some(now)));
}

#[tokio::test]
async fn an_id_the_device_gave_again_is_another_photo() {
    let setup = Setup::plain(&[("1", 1000), ("2", 2000)]).await;
    setup.run().await;
    {
        let mut photos = setup.phone.photos.lock().unwrap();
        // Renamed: the same photo.
        photos[0].filename = "renamed.jpg".into();
        photos[1].filename = "new.jpg".into();
        photos[1].created = 9000;
    }
    let bytes = b"another".to_vec();
    setup.phone.bytes.lock().unwrap().insert("2".into(), bytes);
    setup.backup.photos_changed().await.unwrap();
    let pass = setup.run().await;
    assert_eq!((pass.sent, pass.total), (1, 1));
    assert_eq!(setup.site.ids(), ["1", "2", "2"]);
}

#[tokio::test]
async fn photos_reserved_are_not_sent() {
    let setup = Setup::plain(&[("a", 1000), ("b", 2000)]).await;
    setup.backup.reserve(&["a".into()]);
    assert_eq!(setup.run().await.sent, 1);
    assert_eq!(setup.site.ids(), ["b"]);
    assert_eq!(setup.state_of("a").await, Some(PhotoState::Waiting));
    setup.backup.release(&["a".into()]);
    assert_eq!(setup.run().await.sent, 1);
    assert_eq!(setup.site.ids(), ["b", "a"]);
}

#[tokio::test]
async fn a_pass_dropped_loses_nothing() {
    let setup = Setup::plain(&[("a", 1000)]).await;
    *setup.fake.held.lock().unwrap() = Some("/libraries/photos/medias".into());
    let held = setup.fake.gate.lock().await;
    let run = setup.backup.run(BackupMode::Foreground);
    let dropped = tokio::time::timeout(Duration::from_millis(300), run).await;
    assert!(dropped.is_err());
    until("stopped", async || {
        setup.backup.state().phase == BackupPhase::Idle && setup.phone.copies() == 0
    })
    .await;
    assert_eq!(setup.state_of("a").await, Some(PhotoState::Waiting));
    drop(held);
    *setup.fake.held.lock().unwrap() = None;
    let pass = setup.run().await;
    assert_eq!(pass.sent + pass.already_there, 1);
}

#[test]
fn what_the_state_says() {
    let mut state = PhotoBackupState::default();
    assert_eq!((state.status(), state.progress()), (String::new(), None));
    state.phase = BackupPhase::Scanning;
    assert_eq!(state.status(), "Scanning device photos…");
    state.pass = BackupPass {
        sent: 2,
        already_there: 1,
        total: 10,
        ..Default::default()
    };
    assert_eq!(state.progress(), None);
    state.phase = BackupPhase::Sending;
    assert_eq!(state.progress(), Some((3, 10)));
    assert_eq!(state.status(), "Backed up 3/10");
    state.phase = BackupPhase::Waiting;
    assert_eq!(
        state.status(),
        "Backed up 3/10 · Waiting to retry automatically"
    );
    assert_eq!(
        state.message(),
        "2 uploaded · 1 already on server · Waiting to retry automatically"
    );
}
