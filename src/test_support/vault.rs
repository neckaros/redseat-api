//! A server of one encrypted library with a keyring, in memory: what it refuses is
//! what the real one does, and it has no key either.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::FutureExt as _;
use redseat_crypto::v2::{self, KeyId, Keyring, ObjectHeader, OpenKeyring, Subject, V1Keys};
use serde_json::{Map, Value, json};
use sha2::Digest as _;

use super::FakeTransport;
use crate::client::{ClientOptions, RedseatClient};
use crate::cloud::ServerToken;
use crate::error::{Error, Result};
use crate::library::LibraryApi;
use crate::library_keys::{LibraryKeys, keyring_text, parse_keyring};
use crate::record::{HIDDEN_MIME, SealedFile};
use crate::transport::{Body, BoxStream, Method, Request, Response};
use crate::types::media::{Media, MediaForUpdate};

/// The passphrase of the keyring, and the one before it.
pub const PASSPHRASE: &str = "new words";
pub const FIRST_PASSPHRASE: &str = "secret";

/// The keys of the library `lib` with a keyring, those of its first version with them
/// when `first`.
pub fn ring(first: bool) -> OpenKeyring {
    let first = first.then(|| V1Keys::from_password(FIRST_PASSPHRASE));
    OpenKeyring::create("lib", PASSPHRASE, first).unwrap()
}

/// The bytes of a file, as it is read to be sent: piece by piece.
pub fn pieces(data: &[u8]) -> BoxStream<Result<Vec<u8>>> {
    let pieces: Vec<_> = data
        .chunks(50_000)
        .map(|piece| Ok(piece.to_vec()))
        .collect();
    Box::pin(futures_util::stream::iter(pieces))
}

pub fn sha256(data: &[u8]) -> String {
    format!("{:x}", sha2::Sha256::digest(data))
}

/// `infos` of a file with what an app says of it.
pub fn infos_of(name: &str, data: &[u8], infos: MediaForUpdate) -> MediaForUpdate {
    MediaForUpdate {
        name: Some(name.to_owned()),
        mimetype: Some("image/jpeg".to_owned()),
        size: Some(data.len() as u64),
        md5: Some(sha256(data)),
        ..infos
    }
}

#[derive(Default)]
pub struct VaultState {
    pub keyring: Option<String>,
    pub medias: Vec<Value>,
    /// As stored, by media.
    pub files: HashMap<String, Vec<u8>>,
    pub thumbs: HashMap<String, Vec<u8>>,
    /// The date of the last change.
    pub clock: i64,
    /// The records another device sets, one just before each change of a media made here.
    pub meanwhile: Vec<String>,
    /// Files sent again answer 409 instead of their media.
    pub duplicates_refused: bool,
}

/// The library (its id), and what the server has of it.
pub struct Vault(&'static str, Mutex<VaultState>);

fn refused(status: u16, path: &str, body: Value) -> Result<Response> {
    Err(Error::from_status(
        status,
        Some(path),
        body.to_string().as_bytes(),
    ))
}

fn changed(path: &str, id: &str) -> Result<Response> {
    refused(
        409,
        path,
        json!({"error": {"value": {"type": "CHANGED_SINCE_READ", "id": id}}}),
    )
}

/// The parts of a form, in their order.
fn parts(request: &Request) -> Vec<(String, Vec<u8>)> {
    let Some(Body::Bytes { content_type, data }) = &request.body else {
        panic!("not a form: {request:?}");
    };
    let boundary = multer::parse_boundary(content_type).unwrap();
    let stream = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(data.clone())]);
    let mut form = multer::Multipart::new(stream, boundary);
    let parts = async {
        let mut parts = Vec::new();
        while let Some(field) = form.next_field().await.unwrap() {
            let name = field.name().unwrap().to_owned();
            parts.push((name, field.bytes().await.unwrap().to_vec()));
        }
        parts
    };
    // All of it is here.
    parts.now_or_never().unwrap()
}

/// What may be in clear in the infos of a media.
fn check_in_clear(infos: &Map<String, Value>) {
    const KNOWN: [&str; 22] = [
        "id",
        "record",
        "recordRevision",
        "type",
        "kind",
        "created",
        "width",
        "height",
        "duration",
        "uploadId",
        "ignoreOriginDuplicate",
        "addTags",
        "removeTags",
        "addPeople",
        "removePeople",
        "addSeries",
        "removeSeries",
        "movie",
        "book",
        "md5",
        "originalHash",
        "modified",
    ];
    for (name, value) in infos {
        let said = !value.is_null() && *value != json!(false);
        assert!(!said || KNOWN.contains(&name.as_str()), "{name}: {value}");
    }
    for name in ["md5", "originalHash"] {
        let hash = infos.get(name).and_then(Value::as_str);
        assert!(hash.is_none_or(|hash| hash.starts_with("h2.")), "{name}");
    }
}

impl Vault {
    /// The library `lib` with this keyring.
    pub fn new(ring: &OpenKeyring) -> Arc<Self> {
        let vault = Vault::empty("lib");
        vault.state().keyring = Some(keyring_text(ring.keyring()));
        vault
    }

    /// A library without a keyring yet.
    pub fn empty(library: &'static str) -> Arc<Self> {
        Arc::new(Vault(library, Mutex::default()))
    }

    /// Has `fake` answer as this server, and list what it has.
    #[cfg(feature = "sqlite")]
    pub fn serve(self: &Arc<Self>, fake: &Arc<crate::mirror::tests::FakeServer>) {
        self.list(fake);
        let (vault, listing) = (self.clone(), Arc::downgrade(fake));
        *fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &Request| {
            let answer = vault.answer(request)?;
            if request.method != Method::Get
                && let Some(fake) = listing.upgrade()
            {
                vault.list(&fake);
            }
            Some(answer)
        }));
    }

    #[cfg(feature = "sqlite")]
    fn list(&self, fake: &crate::mirror::tests::FakeServer) {
        let (keyring, medias) = {
            let state = self.state();
            (state.keyring.clone(), state.medias.clone())
        };
        fake.edit(self.0, |library| {
            library.info["keyring"] = json!(keyring);
            for media in medias {
                library.medias.retain(|listed| listed["id"] != media["id"]);
                library.medias.push(media);
            }
        });
    }

    pub fn state(&self) -> MutexGuard<'_, VaultState> {
        self.1.lock().unwrap()
    }

    /// The media as the server has it.
    pub fn media(&self, id: &str) -> Value {
        let state = self.state();
        let media = state.medias.iter().find(|media| media["id"] == id);
        media.unwrap().clone()
    }

    fn keyring(&self) -> Keyring {
        parse_keyring(self.state().keyring.as_deref().unwrap()).unwrap()
    }

    /// The library on this server alone, unlocked with `ring`.
    pub fn api(self: &Arc<Self>, ring: &OpenKeyring) -> (LibraryApi, Arc<FakeTransport>) {
        let vault = self.clone();
        let fake = FakeTransport::new(move |request| {
            (vault.answer(request)).unwrap_or_else(|| panic!("unexpected {request:?}"))
        });
        let client = RedseatClient::new(ClientOptions::new(fake.clone()));
        client.set_token(ServerToken {
            token: "t".into(),
            expires: i64::MAX,
        });
        let library = serde_json::from_value(json!({
            "id": self.0, "name": "Vault", "source": "PathProvider", "type": "photos",
            "crypt": true, "keyring": self.state().keyring,
        }))
        .unwrap();
        let api = LibraryApi::new(client, library);
        let keys = LibraryKeys::of_keyring(self.0, ring.clone());
        api.keys().set(keys, api.keys().times_forgotten()).unwrap();
        (api, fake)
    }

    /// Sends a file to the library, as an app does.
    pub async fn add(
        self: &Arc<Self>,
        ring: &OpenKeyring,
        infos: &MediaForUpdate,
        data: &[u8],
    ) -> Media {
        let (api, _) = self.api(ring);
        let keys = LibraryKeys::of_keyring(self.0, ring.clone());
        let sealed = SealedFile::new(&keys, infos, Some(b"\xff\xd8 thumb")).unwrap();
        let (infos, body) = sealed.unwrap().upload(pieces(data));
        api.upload_media(&infos, body, |_, _| {}).await.unwrap()
    }

    /// Checks that `file` is the one of `media`, with the current key.
    fn check_file(&self, media: &str, file: &[u8]) {
        let (header, key) = (ObjectHeader::parse(file).unwrap(), self.key());
        (header.check_upload(&Subject::media(media), &key, file.len() as u64)).unwrap();
    }

    fn key(&self) -> KeyId {
        self.keyring().key_id()
    }

    /// The answer of a route of the library, `None` for another one.
    pub fn answer(&self, request: &Request) -> Option<Result<Response>> {
        let path = (request.path.strip_prefix("/libraries/")?).strip_prefix(self.0)?;
        let path = path.strip_prefix('/')?;
        let path: Vec<&str> = path.split('/').collect();
        let json = |value: Value| Some(Ok(FakeTransport::json(value)));
        match (request.method, &path[..]) {
            (Method::Put, ["keyring"]) => {
                let Some(Body::Json(body)) = &request.body else {
                    panic!("no keyring");
                };
                let sent = body["keyring"].as_str().unwrap().to_owned();
                let stored =
                    (self.state().keyring.as_deref()).map(|stored| parse_keyring(stored).unwrap());
                if !(parse_keyring(&sent).unwrap()).can_replace(self.0, stored.as_ref()) {
                    return Some(changed(&request.path, self.0));
                }
                self.state().keyring = Some(sent.clone());
                json(
                    json!({"id": self.0, "name": "Vault", "source": "PathProvider",
                    "type": "photos", "crypt": true, "keyring": sent, "roles": ["admin"]}),
                )
            }
            (Method::Get, ["medias", "exist"]) => {
                let hash = request.query.iter().find(|(name, _)| name == "hash");
                let state = self.state();
                let media = (state.medias.iter()).find(|m| m["md5"] == hash.unwrap().1.as_str());
                json(json!({"exist": media.is_some(), "media": media}))
            }
            (Method::Post, ["medias"]) => Some(self.add_media(request)),
            (Method::Get, ["medias", id, "metadata"]) => {
                let state = self.state();
                json((state.medias.iter().find(|media| media["id"] == *id)?).clone())
            }
            (Method::Get, ["medias", id, "image"]) => {
                let thumb = self.state().thumbs.get(*id)?.clone();
                Some(Ok(FakeTransport::bytes(thumb)))
            }
            (Method::Get, ["medias", id]) => {
                let state = self.state();
                let file = state.files.get(*id)?;
                let range = request.headers.iter().find(|(name, _)| name == "Range");
                Some(Ok(match range {
                    Some((_, range)) => part_of(file, range),
                    None => FakeTransport::bytes(file.clone()),
                }))
            }
            (Method::Patch, ["medias", id]) => Some(self.change_media(request, id)),
            // The same change of several, none of it in a record.
            (Method::Patch, ["medias"]) => {
                let Some(Body::Json(body)) = &request.body else {
                    panic!("no change");
                };
                let change = Request {
                    body: Some(Body::Json(body["update"].clone())),
                    ..request.clone()
                };
                let changed: Result<Vec<Value>> = (body["ids"].as_array().unwrap().iter())
                    .map(|id| {
                        let id = id.as_str().unwrap();
                        self.change_media(&change, id)?;
                        Ok(self.media(id))
                    })
                    .collect();
                Some(changed.map(|medias| FakeTransport::json(json!(medias))))
            }
            (Method::Put, ["medias", id, "file"]) => Some(self.replace_file(request, id)),
            _ => None,
        }
    }

    fn add_media(&self, request: &Request) -> Result<Response> {
        let mut parts = parts(request);
        let (_, file) = parts.pop().unwrap();
        let (name, infos) = parts.remove(0);
        assert_eq!(name, "info");
        let infos: Map<String, Value> = serde_json::from_slice(&infos).unwrap();
        check_in_clear(&infos);
        let known = (self.state().medias.iter())
            .find(|media| media["md5"] == infos["md5"])
            .cloned();
        if let Some(known) = known {
            return match self.state().duplicates_refused {
                true => refused(
                    409,
                    &request.path,
                    json!({"error": {"value": {"type": "DUPLICATE", "id": known["id"]}}}),
                ),
                false => Ok(FakeTransport::json(known)),
            };
        }
        let id = infos["id"].as_str().unwrap().to_owned();
        self.check_file(&id, &file);
        let mut state = self.state();
        state.clock += 1;
        let size = file.len();
        let mut media = json!({"id": id, "name": format!("{id}.bin"), "type": "photo",
            "mimetype": HIDDEN_MIME, "size": size, "md5": infos["md5"],
            "record": infos["record"], "recordRevision": 1, "added": state.clock,
            "modified": state.clock});
        for name in ["created", "width", "height", "duration", "originalHash"] {
            media[name] = infos.get(name).cloned().unwrap_or_default();
        }
        if let Some((name, thumb)) = parts.pop() {
            assert_eq!(name, "thumb");
            state.thumbs.insert(id.clone(), thumb);
        }
        state.files.insert(id, file);
        state.medias.push(media.clone());
        Ok(FakeTransport::json(media))
    }

    fn change_media(&self, request: &Request, id: &str) -> Result<Response> {
        let Some(Body::Json(Value::Object(infos))) = &request.body else {
            panic!("no infos");
        };
        let mut state = self.state();
        state.clock += 1;
        let (clock, other) = (state.clock, state.meanwhile.pop());
        let media = state.medias.iter_mut().find(|media| media["id"] == id);
        let media = media.unwrap();
        let first = media.get("record").is_none_or(Value::is_null);
        if !first {
            check_in_clear(infos);
        }
        let set = |media: &mut Value, record: &Value| {
            media["record"] = record.clone();
            media["recordRevision"] = json!(media["recordRevision"].as_i64().unwrap() + 1);
        };
        if let Some(other) = other {
            set(media, &json!(other));
        }
        if let Some(record) = infos.get("record").filter(|record| !record.is_null()) {
            assert!(!first, "a record without an encrypted file");
            if infos["recordRevision"] != media["recordRevision"] {
                return changed(&request.path, id);
            }
            set(media, record);
        }
        for name in ["name", "description", "created"] {
            if let Some(value) = infos.get(name).filter(|value| !value.is_null()) {
                media[name] = value.clone();
            }
        }
        media["modified"] = json!(clock);
        Ok(FakeTransport::json(media.clone()))
    }

    fn replace_file(&self, request: &Request, id: &str) -> Result<Response> {
        let mut parts = parts(request);
        let (_, file) = parts.pop().unwrap();
        let (_, infos) = parts.remove(0);
        let infos: Map<String, Value> = serde_json::from_slice(&infos).unwrap();
        check_in_clear(&infos);
        self.check_file(id, &file);
        let mut state = self.state();
        state.clock += 1;
        let clock = state.clock;
        let media = state.medias.iter_mut().find(|media| media["id"] == id);
        let before = media.unwrap();
        if before["modified"] != infos["modified"] {
            return changed(&request.path, id);
        }
        let revision = before["recordRevision"].as_i64().unwrap_or(0);
        let mut media = json!({"id": id, "name": format!("{id}.bin"), "type": "photo",
            "mimetype": HIDDEN_MIME, "size": file.len(), "md5": infos["md5"],
            "record": infos["record"], "recordRevision": revision + 1,
            "added": before["added"], "modified": clock});
        for name in ["created", "width", "height"] {
            media[name] = before[name].clone();
        }
        *before = media.clone();
        if let Some((_, thumb)) = parts.pop() {
            state.thumbs.insert(id.to_owned(), thumb);
        }
        state.files.insert(id.to_owned(), file);
        Ok(FakeTransport::json(media))
    }
}

/// A range of a file, as the server answers it.
fn part_of(data: &[u8], range: &str) -> Response {
    let total = data.len();
    let (start, end) = range
        .strip_prefix("bytes=")
        .unwrap()
        .split_once('-')
        .unwrap();
    let start: usize = start.parse().unwrap();
    let end = end.parse::<usize>().unwrap().min(total - 1);
    Response {
        status: 206,
        headers: vec![(
            "content-range".into(),
            format!("bytes {start}-{end}/{total}"),
        )],
        body: data[start..=end].to_vec(),
    }
}

/// What a name of the library says with `keys`.
pub fn read_record(ring: &OpenKeyring, media: &Value) -> Map<String, Value> {
    let (id, record) = (media["id"].as_str().unwrap(), media["record"].as_str());
    v2::decrypt_record(ring.keys(), id, record.unwrap()).unwrap()
}
