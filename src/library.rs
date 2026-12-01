//! Calls on one library. Port of the media list, thumbnail and key parts of
//! `@redseat/api` `library.ts`; the next-page key follows the web app's
//! `MediasList.svelte`.

use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine;
use serde_json::Value;

use crate::client::RedseatClient;
use crate::crypto::{Iv, Key};
use crate::error::{Error, Result};
use crate::transport::Request;
use crate::types::ItemWithRelations;
use crate::types::library::ServerLibrary;
use crate::types::media::{Media, MediaQuery, RsSort};

/// A media of a list, with its relations (tags, people, series...).
pub type MediaItem = ItemWithRelations<Media>;

/// One page of medias.
#[derive(Debug, Clone)]
pub struct MediaPage {
    pub medias: Vec<MediaItem>,
    /// Put it in `MediaQuery::page_key` for the next page. `None`: no more pages.
    pub next_page_key: Option<String>,
}

/// Calls on one library. Cheap to clone; clones share the passphrase.
#[derive(Debug, Clone)]
pub struct LibraryApi {
    client: RedseatClient,
    library: ServerLibrary,
    key: Arc<Mutex<Option<Key>>>,
}

/// Reads a library as the server sends it. The server sends its `ServerLibraryForRead`,
/// which leaves out `settings` for users who do not administer the library; until that
/// type is shared, a missing `settings` reads as the defaults.
pub(crate) fn library_from_json(mut value: Value) -> Result<ServerLibrary> {
    if let Value::Object(map) = &mut value {
        map.entry("settings")
            .or_insert_with(|| Value::Object(Default::default()));
    }
    serde_json::from_value(value)
        .map_err(|e| Error::malformed(format!("unexpected library: {e}"), None))
}

/// Percent-encodes one path segment.
pub(crate) fn path_segment(segment: &str) -> String {
    url::form_urlencoded::byte_serialize(segment.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

/// The key of the page after `last` for `sort`: `<sort value>|<id>`, the server's
/// keyset cursor. `None` for name and rating sorts, which the server cannot page (it
/// only reads integer cursors), or when `last` lacks the sort value.
pub fn next_page_key(sort: &RsSort, last: &Media) -> Option<String> {
    let value = match sort {
        RsSort::Added => last.added?,
        RsSort::Created => last.created?,
        RsSort::Modified => last.modified?,
        RsSort::Size => i64::try_from(last.size?).ok()?,
        RsSort::Name | RsSort::Rating => return None,
    };
    Some(format!("{value}|{}", last.id))
}

fn decode_iv(iv: &str) -> Result<Iv> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(iv)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(iv))
        .map_err(|e| Error::malformed(format!("media IV: {e}"), None))?;
    Ok(redseat_crypto::key::iv_from_slice(&bytes)?)
}

impl LibraryApi {
    pub fn new(client: RedseatClient, library: ServerLibrary) -> Self {
        LibraryApi {
            client,
            library,
            key: Arc::new(Mutex::new(None)),
        }
    }

    pub fn id(&self) -> &str {
        &self.library.id
    }

    pub fn library(&self) -> &ServerLibrary {
        &self.library
    }

    /// Whether files are encrypted on the client side (`crypt`).
    pub fn is_encrypted(&self) -> bool {
        self.library.crypt == Some(true)
    }

    /// Whether the passphrase is set.
    pub fn has_passphrase(&self) -> bool {
        self.lock_key().is_some()
    }

    fn path(&self, rest: &str) -> String {
        format!("/libraries/{}{rest}", path_segment(&self.library.id))
    }

    fn lock_key(&self) -> std::sync::MutexGuard<'_, Option<Key>> {
        self.key.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Medias matching `query`. Timestamps are Unix milliseconds.
    pub async fn get_medias(&self, query: &MediaQuery) -> Result<Vec<MediaItem>> {
        let filter = serde_json::to_string(query)
            .map_err(|e| Error::transport(format!("invalid media query: {e}")))?;
        let request = Request::get(self.path("/medias")).query("filter", filter);
        self.client.get_json_with(request).await
    }

    /// A page of medias. Set `query.limit` to the page size, then pass
    /// `next_page_key` back in `query.page_key` for the next page.
    pub async fn get_medias_page(&self, query: &MediaQuery) -> Result<MediaPage> {
        let medias = self.get_medias(query).await?;
        let full = query
            .limit
            .is_some_and(|limit| medias.len() >= limit && limit > 0);
        let next_page_key = if full {
            medias
                .last()
                .and_then(|last| next_page_key(&query.sort, &last.item))
        } else {
            None
        };
        Ok(MediaPage {
            medias,
            next_page_key,
        })
    }

    /// The thumbnail as the server stores it: encrypted in an encrypted library.
    pub async fn get_thumb_raw(&self, media_id: &str) -> Result<Vec<u8>> {
        let path = self.path(&format!("/medias/{}/image", path_segment(media_id)));
        let response = self
            .client
            .request(Request::get(path).query("size", "thumb"))
            .await?;
        Ok(response.body)
    }

    /// The thumbnail of `media`, decrypted in an encrypted library (set the passphrase
    /// first).
    pub async fn get_thumb(&self, media: &Media) -> Result<Vec<u8>> {
        if self.is_encrypted() && !self.has_passphrase() {
            return Err(Error::PassphraseRequired);
        }
        let data = self.get_thumb_raw(&media.id).await?;
        self.decrypt_thumb(media, &data)
    }

    /// Decrypts a thumbnail of `media` fetched with [`Self::get_thumb_raw`]. Returns it
    /// unchanged when the library is not encrypted.
    pub fn decrypt_thumb(&self, media: &Media, data: &[u8]) -> Result<Vec<u8>> {
        if !self.is_encrypted() {
            return Ok(data.to_vec());
        }
        let key = (*self.lock_key()).ok_or(Error::PassphraseRequired)?;
        let iv = media
            .iv
            .as_deref()
            .ok_or_else(|| Error::malformed("encrypted media without IV", None))?;
        Ok(redseat_crypto::decrypt_buffer(&key, &decode_iv(iv)?, data)?)
    }

    /// Sets the passphrase of an encrypted library. It is checked on the thumbnail of
    /// one media when there is one: a wrong passphrase gives
    /// [`Error::InvalidPassphrase`], and a failure to fetch that thumbnail its own error.
    pub async fn set_passphrase(&self, passphrase: &str) -> Result<()> {
        let key = redseat_crypto::derive_key(passphrase);
        if self.is_encrypted() {
            let query = MediaQuery {
                limit: Some(1),
                ..Default::default()
            };
            let medias = self.get_medias(&query).await?;
            let sample = medias
                .first()
                .map(|m| &m.item)
                .filter(|media| media.thumbsize.unwrap_or(0) > 0 && media.iv.is_some());
            if let Some(media) = sample {
                let data = self.get_thumb_raw(&media.id).await?;
                let iv = decode_iv(media.iv.as_deref().unwrap_or_default())?;
                redseat_crypto::decrypt_buffer(&key, &iv, &data)
                    .map_err(|_| Error::InvalidPassphrase)?;
            }
        }
        *self.lock_key() = Some(key);
        Ok(())
    }

    /// Forgets the passphrase.
    pub fn clear_passphrase(&self) {
        *self.lock_key() = None;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::client::ClientOptions;
    use crate::cloud::ServerToken;
    use crate::test_support::FakeTransport;
    use crate::transport::Transport;
    use crate::types::media::{FileType, SqlOrder};

    fn client(transport: Arc<dyn Transport>) -> RedseatClient {
        let client = RedseatClient::new(ClientOptions::new(transport));
        client.set_token(ServerToken {
            token: "t".into(),
            expires: i64::MAX,
        });
        client
    }

    fn library(crypt: bool) -> ServerLibrary {
        library_from_json(serde_json::json!({
            "id": "lib 1", "name": "Photos", "source": "PathProvider", "type": "photos", "crypt": crypt
        }))
        .unwrap()
    }

    fn media_json(id: &str, added: i64) -> serde_json::Value {
        serde_json::json!({"id": id, "name": format!("{id}.jpg"), "type": "photo",
            "mimetype": "image/jpeg", "added": added, "modified": added, "created": added})
    }

    fn filter_of(request: &Request) -> serde_json::Value {
        let filter = request.query.iter().find(|(k, _)| k == "filter").unwrap();
        serde_json::from_str(&filter.1).unwrap()
    }

    #[tokio::test]
    async fn pages_through_medias() {
        let fake = FakeTransport::new(|request| {
            assert_eq!(request.path, "/libraries/lib%201/medias");
            let filter = filter_of(request);
            let medias = match filter["pageKey"].as_str() {
                None => vec![media_json("m3", 300), media_json("m2", 200)],
                Some("200|m2") => vec![media_json("m1", 100)],
                Some(other) => panic!("unexpected page key {other}"),
            };
            Ok(FakeTransport::json(serde_json::Value::Array(medias)))
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let mut query = MediaQuery {
            sort: RsSort::Added,
            order: SqlOrder::DESC,
            limit: Some(2),
            ..Default::default()
        };

        let first = api.get_medias_page(&query).await.unwrap();
        assert_eq!(first.medias.len(), 2);
        assert_eq!(first.next_page_key.as_deref(), Some("200|m2"));

        query.page_key = first.next_page_key;
        let second = api.get_medias_page(&query).await.unwrap();
        assert_eq!(second.medias[0].item.id, "m1");
        assert_eq!(second.next_page_key, None);

        let sent = filter_of(&fake.requests()[1]);
        assert_eq!(sent["sort"], "added");
        assert_eq!(sent["order"], "DESC");
        assert_eq!(sent["limit"], 2);
    }

    #[test]
    fn page_keys_follow_the_sort() {
        let media = Media {
            id: "m".into(),
            kind: FileType::Photo,
            added: Some(1),
            created: Some(2),
            modified: Some(3),
            size: Some(4),
            ..Default::default()
        };
        assert_eq!(next_page_key(&RsSort::Added, &media).unwrap(), "1|m");
        assert_eq!(next_page_key(&RsSort::Created, &media).unwrap(), "2|m");
        assert_eq!(next_page_key(&RsSort::Modified, &media).unwrap(), "3|m");
        assert_eq!(next_page_key(&RsSort::Size, &media).unwrap(), "4|m");
        assert_eq!(next_page_key(&RsSort::Name, &media), None);
    }

    /// An encrypted library whose server holds one media with a thumb encrypted
    /// with `passphrase`, built with redseat-crypto itself.
    fn encrypted_server(passphrase: &str, thumb: &[u8]) -> Arc<FakeTransport> {
        let key = redseat_crypto::derive_key(passphrase);
        let iv = redseat_crypto::random_iv().unwrap();
        let file = redseat_crypto::encrypt_file_bytes(
            &key,
            &iv,
            b"file",
            Some("image/jpeg"),
            Some((thumb, "image/jpeg")),
            None,
        )
        .unwrap();
        // The server's thumb endpoint returns the encrypted thumb alone.
        let header = redseat_crypto::FileHeader::decode(&file).unwrap();
        let range = header.thumb_range();
        let encrypted_thumb = file[range.start as usize..range.end as usize].to_vec();
        let media = serde_json::json!([{
            "id": "m1", "name": "x", "type": "photo", "mimetype": "image/jpeg",
            "thumbsize": encrypted_thumb.len(),
            "iv": base64::engine::general_purpose::STANDARD.encode(iv)
        }]);
        FakeTransport::new(move |request| {
            if request.path.ends_with("/medias") {
                Ok(FakeTransport::json(media.clone()))
            } else {
                assert_eq!(request.path, "/libraries/lib%201/medias/m1/image");
                assert_eq!(request.query, vec![("size".into(), "thumb".into())]);
                Ok(FakeTransport::bytes(encrypted_thumb.clone()))
            }
        })
    }

    #[tokio::test]
    async fn decrypts_thumbs_of_encrypted_libraries() {
        let thumb = b"\xff\xd8 a jpeg thumbnail".to_vec();
        let fake = encrypted_server("secret", &thumb);
        let api = LibraryApi::new(client(fake), library(true));
        let medias = api.get_medias(&MediaQuery::default()).await.unwrap();
        let media = &medias[0].item;

        let error = api.get_thumb(media).await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::PassphraseRequired);

        api.set_passphrase("secret").await.unwrap();
        assert_eq!(api.get_thumb(media).await.unwrap(), thumb);
    }

    #[tokio::test]
    async fn refuses_a_wrong_passphrase() {
        let fake = encrypted_server("secret", b"thumb");
        let api = LibraryApi::new(client(fake), library(true));
        let error = api.set_passphrase("wrong").await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::InvalidPassphrase);
        assert!(!api.has_passphrase());
    }

    #[tokio::test]
    async fn plain_libraries_return_thumbs_as_is() {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::bytes(b"jpeg".to_vec())));
        let api = LibraryApi::new(client(fake), library(false));
        let media = Media {
            id: "m1".into(),
            ..Default::default()
        };
        assert_eq!(api.get_thumb(&media).await.unwrap(), b"jpeg");
    }
}
