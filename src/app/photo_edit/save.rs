//! An edited photo sent to its original's library, as a new photo beside it.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;

use super::exif::{PhotoInfos, to_jpeg};
use crate::app::hash::bytes_hash;
use crate::app::photos::{DecodedPhoto, encode_jpeg};
use crate::error::Result;
use crate::library::{LibraryApi, MediaItem, UploadFile};
use crate::types::media::{FileEpisode, FileType, MediaForUpdate, MediaItemReference};

/// The JPEG quality edited photos are saved with.
pub const QUALITY: u8 = 92;
/// The thumbnail made for an encrypted library, whose server cannot: its longer side
/// and its JPEG quality.
const THUMB_SIDE: u32 = 300;
const THUMB_QUALITY: u8 = 80;
/// The bytes sent at a time.
const CHUNK: usize = 256 * 1024;

/// An edited photo's file, in memory.
#[derive(Debug, Clone)]
pub struct EditedPhoto {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    thumbnail: Vec<u8>,
}

impl EditedPhoto {
    /// `photo` ([`super::Renderer::export`]) as a file with `infos`. Takes time: call it
    /// on a background thread.
    pub fn new(photo: DecodedPhoto, infos: &PhotoInfos) -> Result<Self, String> {
        let jpeg = to_jpeg(&photo, QUALITY, infos)?;
        let (width, height) = (photo.width, photo.height);
        let small = photo.scale_down(THUMB_SIDE, u64::from(THUMB_SIDE).pow(2));
        Ok(EditedPhoto {
            jpeg,
            width,
            height,
            thumbnail: encode_jpeg(&small, THUMB_QUALITY)?,
        })
    }

    /// Adds it to `api`'s library as a new photo made from `original`, whose name, read
    /// in clear, it takes ([`edited_name`]), with its date, place, camera, albums,
    /// people and the tags a person gave it: not a model's, the server finds the new
    /// photo's. The original stays as it is. Gives the new media's id.
    ///
    /// It goes from memory, encrypted here for an encrypted library: nothing is written
    /// on this device.
    pub async fn add_beside(self, api: &LibraryApi, original: &MediaItem) -> Result<String> {
        let name = edited_name(&original.item.name);
        let mut info = infos(&self, original);
        info.md5 = Some(bytes_hash(&self.jpeg));
        let mime = "image/jpeg";
        let (filename, bytes) = if api.is_encrypted() {
            let iv = redseat_crypto::random_iv()?;
            let key = api.keys().file()?;
            let thumb = Some((self.thumbnail.as_slice(), mime));
            let sealed =
                redseat_crypto::encrypt_file_bytes(&key, &iv, &self.jpeg, Some(mime), thumb, None)?;
            info.iv = Some(base64::engine::general_purpose::STANDARD.encode(iv));
            let thumbsize = redseat_crypto::cbc_encrypted_size(self.thumbnail.len() as u64);
            info.thumbsize = Some(thumbsize as usize);
            info.size = Some(redseat_crypto::cbc_encrypted_size(self.jpeg.len() as u64));
            let name = redseat_crypto::encrypt_text(&api.keys().text()?, &name)?;
            (name, sealed)
        } else {
            info.size = Some(self.jpeg.len() as u64);
            (name, self.jpeg)
        };
        info.name = Some(filename.clone());
        let length = bytes.len() as u64;
        let chunks: Vec<Result<Vec<u8>>> = (bytes.chunks(CHUNK))
            .map(|chunk| Ok(chunk.to_vec()))
            .collect();
        let body = UploadFile {
            filename,
            mime: mime.to_owned(),
            length,
            chunks: Box::pin(futures_util::stream::iter(chunks)),
        };
        Ok(api.upload_media(&info, body, |_, _| {}).await?.id)
    }
}

/// What a photo edited from `original` is sent with.
fn infos(edited: &EditedPhoto, original: &MediaItem) -> MediaForUpdate {
    let item = &original.item;
    let relations = original.relations.as_ref();
    let named = |of: Option<&Vec<MediaItemReference>>| {
        let kept: Vec<_> = (of.into_iter().flatten())
            .filter(|reference| reference.model.is_none())
            .map(|reference| MediaItemReference {
                id: reference.id.clone(),
                conf: None,
                model: None,
            })
            .collect();
        (!kept.is_empty()).then_some(kept)
    };
    // An album's; an episode's photo is not another file of it.
    let albums: Vec<FileEpisode> = (relations.and_then(|r| r.series.as_ref()))
        .into_iter()
        .flatten()
        .filter(|serie| serie.season.is_none() && serie.episode.is_none())
        .cloned()
        .collect();
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let position = item.lat.zip(item.long);
    MediaForUpdate {
        kind: Some(FileType::Photo),
        mimetype: Some("image/jpeg".to_owned()),
        created: item.created,
        modified: now.ok().map(|since| since.as_millis() as i64),
        width: Some(edited.width),
        height: Some(edited.height),
        mp: Some((u64::from(edited.width) * u64::from(edited.height) / 1_000_000) as u32),
        orientation: Some(1),
        model: item.model.clone(),
        focal: item.focal,
        iso: item.iso,
        f_number: item.f_number,
        sspeed: item.sspeed.clone(),
        lat: position.map(|(lat, _)| lat),
        long: position.map(|(_, long)| long),
        add_tags: named(relations.and_then(|r| r.tags.as_ref())),
        add_people: named(relations.and_then(|r| r.people.as_ref())),
        add_series: (!albums.is_empty()).then_some(albums),
        original_id: Some(item.id.clone()),
        ..Default::default()
    }
}

/// The name of a photo edited from the one called `name`: "IMG_1 (edited).jpg". Edited
/// again, it keeps its name.
pub fn edited_name(name: &str) -> String {
    let stem = match name.rsplit_once('.') {
        // What follows the last dot of a sentence is no extension.
        Some((stem, end)) if !stem.is_empty() && end.len() <= 5 && !end.contains(' ') => stem,
        _ => name,
    };
    let stem = stem.trim();
    let stem = stem.strip_suffix("(edited)").unwrap_or(stem).trim_end();
    match stem {
        "" => "Photo (edited).jpg".to_owned(),
        stem => format!("{stem} (edited).jpg"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use futures_util::StreamExt as _;

    use super::{EditedPhoto, edited_name, infos};
    use crate::client::{ClientOptions, RedseatClient};
    use crate::cloud::ServerToken;
    use crate::library::{LibraryApi, MediaItem};
    use crate::transport::{Request, Response, StreamBody, Transport};

    /// Keeps the bodies sent, and answers the media `new`.
    #[derive(Default)]
    struct Server(Mutex<Vec<(String, Vec<u8>)>>);

    #[async_trait::async_trait]
    impl Transport for Server {
        async fn request(&self, request: Request) -> crate::Result<Response> {
            panic!("unexpected request {request:?}");
        }

        async fn send_stream(&self, _: Request, body: StreamBody) -> crate::Result<Response> {
            let mut data = Vec::new();
            let mut chunks = body.chunks;
            while let Some(chunk) = chunks.next().await {
                data.extend(chunk?);
            }
            assert_eq!(data.len() as u64, body.length);
            self.0.lock().unwrap().push((body.content_type, data));
            Ok(Response {
                status: 200,
                headers: Vec::new(),
                body: serde_json::to_vec(&serde_json::json!({
                    "id": "new", "name": "a (edited).jpg", "type": "photo", "mimetype": "image/jpeg",
                }))
                .unwrap(),
            })
        }
    }

    /// Sends `edited` to a library, encrypted or not: the infos and the file received.
    async fn sent(edited: EditedPhoto, crypt: bool) -> (serde_json::Value, Vec<u8>) {
        let server = Arc::new(Server::default());
        let client = RedseatClient::new(ClientOptions::new(server.clone()));
        client.set_token(ServerToken {
            token: "t".into(),
            expires: i64::MAX,
        });
        let library = serde_json::from_value(serde_json::json!({
            "id": "lib", "name": "Photos", "source": "PathProvider", "type": "photos",
            "crypt": crypt,
        }))
        .unwrap();
        let api = LibraryApi::new(client, library);
        if crypt {
            api.set_unchecked("secret");
        }
        let original: MediaItem = serde_json::from_value(serde_json::json!({
            "id": "m1", "name": "a.jpg", "type": "photo", "mimetype": "image/jpeg",
        }))
        .unwrap();
        let id = edited.add_beside(&api, &original).await.unwrap();
        assert_eq!(id, "new");
        let (kind, body) = server.0.lock().unwrap().pop().unwrap();
        let boundary = multer::parse_boundary(kind).unwrap();
        let stream = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(body)]);
        let mut parts = multer::Multipart::new(stream, boundary);
        let info = parts.next_field().await.unwrap().unwrap().text().await;
        let file = parts.next_field().await.unwrap().unwrap().bytes().await;
        (
            serde_json::from_str(&info.unwrap()).unwrap(),
            file.unwrap().to_vec(),
        )
    }

    #[tokio::test]
    async fn the_new_photo_is_sent_beside_its_original() {
        let edited = EditedPhoto {
            jpeg: vec![7; 600_000],
            width: 40,
            height: 30,
            thumbnail: vec![9; 50],
        };
        let (info, file) = sent(edited.clone(), false).await;
        assert_eq!(info["name"], "a (edited).jpg");
        assert_eq!(info["originalId"], "m1");
        assert_eq!(info["size"], 600_000);
        assert_eq!(file, edited.jpeg);

        // Encrypted, the server sees neither the name nor the photo.
        let (info, file) = sent(edited.clone(), true).await;
        let name = info["name"].as_str().unwrap();
        let text = redseat_crypto::derive_text_key("secret");
        assert_eq!(
            redseat_crypto::decrypt_text(&text, name).unwrap(),
            "a (edited).jpg"
        );
        let key = redseat_crypto::derive_key("secret");
        let read = redseat_crypto::decrypt_file_bytes(&key, &file).unwrap();
        assert_eq!(read.data, edited.jpeg);
        assert_eq!(read.thumb, Some(edited.thumbnail));
        assert!(info["iv"].is_string() && info["thumbsize"].is_u64());
    }

    #[test]
    fn names_the_new_photo() {
        assert_eq!(edited_name("IMG_1.HEIC"), "IMG_1 (edited).jpg");
        assert_eq!(edited_name("IMG_1 (edited).jpg"), "IMG_1 (edited).jpg");
        assert_eq!(
            edited_name("At the sea. In May"),
            "At the sea. In May (edited).jpg"
        );
        assert_eq!(edited_name(""), "Photo (edited).jpg");
    }

    #[test]
    fn a_copy_goes_with_what_its_original_has() {
        let original: MediaItem = serde_json::from_value(serde_json::json!({
            "id": "m1", "name": "a.heic", "type": "photo", "mimetype": "image/heic",
            "created": 1_700_000_000_000i64, "lat": 48.5, "long": 2.25, "model": "Camera",
            "relations": {
                "tags": [{"id": "mine"}, {"id": "guessed", "conf": 60, "model": "wd-v3"}],
                "people": [{"id": "p1"}],
                "series": [{"id": "album"}, {"id": "show", "season": 1, "episode": 2}],
            },
        }))
        .unwrap();
        let edited = EditedPhoto {
            jpeg: vec![1],
            width: 4000,
            height: 3000,
            thumbnail: vec![1],
        };
        let info = infos(&edited, &original);
        assert_eq!(info.original_id.as_deref(), Some("m1"));
        assert_eq!(info.created, Some(1_700_000_000_000));
        assert_eq!((info.lat, info.long), (Some(48.5), Some(2.25)));
        assert_eq!((info.width, info.mp), (Some(4000), Some(12)));
        let ids = |of: Option<Vec<crate::types::media::MediaItemReference>>| -> Vec<String> {
            of.into_iter().flatten().map(|r| r.id).collect()
        };
        // The server's model tags the new photo itself.
        assert_eq!(ids(info.add_tags), ["mine"]);
        assert_eq!(ids(info.add_people), ["p1"]);
        let albums: Vec<String> = info
            .add_series
            .into_iter()
            .flatten()
            .map(|s| s.id)
            .collect();
        assert_eq!(albums, ["album"]);
    }
}
