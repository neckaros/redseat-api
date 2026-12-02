//! Calls on one library. Port of `@redseat/api` `library.ts`, for the calls the
//! Redseat apps use; the next-page key follows the web app's `MediasList.svelte`.
//! The server's routes are the reference for each call, not the TypeScript client.

use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine;
use futures_util::StreamExt;
use serde_json::Value;

use std::time::Duration;

use crate::client::{AuthorizedUrl, RedseatClient};
use crate::crypto::{Iv, Key};
use crate::encrypted::EncryptedMediaReader;
use crate::error::{Error, Result};
use crate::transport::{Body, BoxStream, EventRequest, Request};
use crate::types::ItemWithRelations;
use crate::types::book::{Book, BookForUpdate, BookQuery};
use crate::types::channel::{Channel, ChannelQuery};
use crate::types::deleted::{DeletedQuery, RsDeleted};
use crate::types::episode::{Episode, EpisodeQuery};
use crate::types::external_images::ImageType;
use crate::types::image::{ImageRequestOptions, ImageSize};
use crate::types::library::ServerLibraryForRead;
use crate::types::media::{Media, MediaFileQuery, MediaForUpdate, MediaQuery, RsSort};
use crate::types::media_progress::RsMediaProgress;
use crate::types::movie::{Movie, MovieForUpdate, MovieQuery};
use crate::types::person::{PeopleQuery, Person, PersonForAdd, PersonForUpdate, PersonWithRoles};
use crate::types::request_processing::RsRequestProcessing;
use crate::types::serie::{Serie, SerieForUpdate, SerieQuery};
use crate::types::tag::{Tag, TagForAdd, TagForUpdate, TagQuery};
use crate::types::view_progress::ViewProgressLigh;
use crate::types::watched::WatchedLight;
use rs_plugin_common_interfaces::lookup::{
    RsLookupBook, RsLookupMovie, RsLookupPerson, RsLookupPersonFilter, RsLookupSerie,
    RsLookupSerieFilter, RsLookupTagFilter, SearchResultGroup, SseLookupSearchEvent,
};
use rs_plugin_common_interfaces::request::{RsGroupDownload, RsRequest};

/// The results of a search that the server runs through several sources (plugins): one
/// item per answer of a source, as it arrives. An item is an error for results that
/// could not be read (the stream goes on) or for a broken connection (the stream
/// ends). The stream ends when every source answered; drop it to stop the search.
pub type SearchStream<T> = BoxStream<Result<T>>;

/// Timeout of [`LibraryApi::get_media`]: a whole file can take long to download.
pub const MEDIA_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Timeout of the calls that wait while the server downloads files itself (TS: 2 h).
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);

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
    library: ServerLibraryForRead,
    key: Arc<Mutex<Option<Key>>>,
}

/// The query parameters of a list request: each field of `query` as the server reads
/// it (its serde name), leaving out unset ones. A list repeats its key.
pub(crate) fn query_params<T: serde::Serialize>(query: &T) -> Result<Vec<(String, String)>> {
    let value =
        serde_json::to_value(query).map_err(|e| Error::transport(format!("invalid query: {e}")))?;
    let Value::Object(fields) = value else {
        return Err(Error::transport("invalid query: not an object"));
    };
    let mut params = Vec::new();
    for (name, value) in fields {
        match value {
            Value::Null | Value::Object(_) => {}
            Value::String(text) => params.push((name, text)),
            Value::Array(items) => {
                for item in items {
                    match item {
                        Value::String(text) => params.push((name.clone(), text)),
                        Value::Number(_) | Value::Bool(_) => {
                            params.push((name.clone(), item.to_string()))
                        }
                        _ => {}
                    }
                }
            }
            other => params.push((name, other.to_string())),
        }
    }
    Ok(params)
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

/// The query parameters of a media file request, as the server reads them
/// (`unsupportedMime` repeated, `page`, `raw`).
fn media_file_params(query: &MediaFileQuery) -> Vec<(String, String)> {
    let mut params: Vec<(String, String)> = query
        .unsupported_mime
        .iter()
        .map(|mime| ("unsupportedMime".to_owned(), mime.clone()))
        .collect();
    if let Some(page) = query.page {
        params.push(("page".to_owned(), page.to_string()));
    }
    if query.raw {
        params.push(("raw".to_owned(), "true".to_owned()));
    }
    params
}

/// The query parameters of an image request, as the server reads them. A `Custom`
/// size or type is an error: the server cannot read one from a query.
fn image_params(options: &ImageRequestOptions) -> Result<Vec<(String, String)>> {
    if matches!(options.size, Some(ImageSize::Custom(_)))
        || matches!(options.kind, Some(ImageType::Custom(_)))
    {
        return Err(Error::transport(
            "an image request takes no custom size or type",
        ));
    }
    query_params(options)
}

/// The query parameters of a search: those of `fields` that are set, then `sources`
/// (source paths or plugin ids) joined in `source` when there are some.
fn search_params(fields: &[(&str, Option<&str>)], sources: &[String]) -> Vec<(String, String)> {
    let mut params: Vec<(String, String)> = fields
        .iter()
        .filter_map(|(name, value)| Some(((*name).to_owned(), (*value)?.to_owned())))
        .collect();
    if !sources.is_empty() {
        params.push(("source".to_owned(), sources.join(",")));
    }
    params
}

/// The relation filters of a metadata search, as the JSON the server reads in its
/// `filters` parameter. `None` without filters.
fn lookup_filters(
    people: &Option<Vec<RsLookupPersonFilter>>,
    series: &Option<Vec<RsLookupSerieFilter>>,
    tags: &Option<Vec<RsLookupTagFilter>>,
) -> Option<String> {
    if people.is_none() && series.is_none() && tags.is_none() {
        return None;
    }
    Some(serde_json::json!({ "people": people, "series": series, "tags": tags }).to_string())
}

/// `request` with `body` as its JSON body.
fn with_json(request: Request, body: &impl serde::Serialize) -> Result<Request> {
    let body = serde_json::to_value(body)
        .map_err(|e| Error::transport(format!("invalid request body: {e}")))?;
    Ok(request.json(body))
}

/// A `multipart/form-data` body with `data` as its one file: the form of the server's
/// image uploads. The server reads the bytes only, not the part's name or type.
fn multipart_file(data: &[u8]) -> Body {
    // A boundary that the data does not contain.
    let mut boundary = String::from("redseat-api-boundary");
    while data
        .windows(boundary.len())
        .any(|window| window == boundary.as_bytes())
    {
        boundary.push('x');
    }
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"file\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    Body::Bytes {
        content_type: format!("multipart/form-data; boundary={boundary}"),
        data: body,
    }
}

fn decode_iv(iv: &str) -> Result<Iv> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(iv)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(iv))
        .map_err(|e| Error::malformed(format!("media IV: {e}"), None))?;
    Ok(redseat_crypto::key::iv_from_slice(&bytes)?)
}

/// Decrypts data of `media` (its thumbnail, or its file) with `key` and the media's IV.
pub(crate) fn decrypt_media_data(key: &Key, media: &Media, data: &[u8]) -> Result<Vec<u8>> {
    let iv = media
        .iv
        .as_deref()
        .ok_or_else(|| Error::malformed("encrypted media without IV", None))?;
    Ok(redseat_crypto::decrypt_buffer(key, &decode_iv(iv)?, data)?)
}

impl LibraryApi {
    pub fn new(client: RedseatClient, library: ServerLibraryForRead) -> Self {
        LibraryApi {
            client,
            library,
            key: Arc::new(Mutex::new(None)),
        }
    }

    pub fn id(&self) -> &str {
        &self.library.id
    }

    pub fn library(&self) -> &ServerLibraryForRead {
        &self.library
    }

    /// The client of the library's server.
    pub fn client(&self) -> &RedseatClient {
        &self.client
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

    /// The path of a media's file.
    pub(crate) fn media_path(&self, media_id: &str) -> String {
        self.path(&format!("/medias/{}", path_segment(media_id)))
    }

    /// The path of one item of a list (`kind`: `tags`, `people`...), or under it with
    /// `rest` (`/merge`).
    fn item_path(&self, kind: &str, id: &str, rest: &str) -> String {
        self.path(&format!("/{kind}/{}{rest}", path_segment(id)))
    }

    /// The path of one episode, or under it with `rest` (`/watched`).
    fn episode_path(&self, serie_id: &str, season: u32, number: u32, rest: &str) -> String {
        let rest = format!("/seasons/{season}/episodes/{number}{rest}");
        self.item_path("series", serie_id, &rest)
    }

    /// `POST path` with `date` as a watched date. The server answers with no body.
    async fn post_watched(&self, path: String, date: i64) -> Result<()> {
        let request = with_json(Request::post(path), &WatchedLight { date })?;
        self.client.request(request).await?;
        Ok(())
    }

    /// `POST path` with `progress` as a view progress. The server answers with no body.
    async fn post_progress(&self, path: String, progress: u64) -> Result<()> {
        let request = with_json(Request::post(path), &ViewProgressLigh { progress })?;
        self.client.request(request).await?;
        Ok(())
    }

    /// `POST path` with a request found by a source search: the server downloads it
    /// and answers with the media created.
    async fn post_searched_media(&self, path: String, request: &RsRequest) -> Result<Media> {
        let mut http = with_json(Request::post(path), request)?;
        http.timeout = Some(DOWNLOAD_TIMEOUT);
        self.client.get_json_with(http).await
    }

    /// `DELETE` of a title (`kind`: `series`, `movies` or `books`), the answer read as
    /// the title removed.
    async fn remove_title<T: serde::de::DeserializeOwned>(
        &self,
        kind: &str,
        id: &str,
        delete_medias: bool,
    ) -> Result<T> {
        let request = Request::delete(self.item_path(kind, id, ""))
            .query("deleteMedias", delete_medias.to_string());
        self.client.get_json_with(request).await
    }

    /// `GET path`, the answer read as text: a share token.
    async fn get_share_token(&self, request: Request) -> Result<String> {
        let path = request.path.clone();
        let response = self.client.request(request).await?;
        String::from_utf8(response.body)
            .map_err(|e| Error::malformed(format!("share token: {e}"), Some(&path)))
    }

    /// The URL of `path` on the server, with `query`. Needs an HTTP transport.
    async fn url(&self, path: &str, query: &[(String, String)]) -> Result<String> {
        Ok(self.client.authorized_url(path, query).await?.url)
    }

    /// `GET path` with `options` as its query: the bytes of an image.
    async fn get_image(&self, path: String, options: &ImageRequestOptions) -> Result<Vec<u8>> {
        let mut request = Request::get(path);
        request.query = image_params(options)?;
        Ok(self.client.request(request).await?.body)
    }

    /// Opens the event stream of a search at `path` and reads its `results` events as
    /// `T`. Other events are left out.
    async fn search_stream<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        path: String,
        query: Vec<(String, String)>,
    ) -> Result<SearchStream<T>> {
        let request = EventRequest {
            path: path.clone(),
            query,
            ..Default::default()
        };
        let raw = self.client.subscribe_raw(request).await?;
        Ok(Box::pin(raw.filter_map(move |item| {
            let item = match item {
                Ok(event) if event.event == "results" => {
                    Some(serde_json::from_str(&event.data).map_err(|e| {
                        Error::malformed(format!("unexpected search results: {e}"), Some(&path))
                    }))
                }
                Ok(_) => None,
                Err(error) => Some(Err(error)),
            };
            std::future::ready(item)
        })))
    }

    /// Sets the key of the passphrase, already checked.
    #[cfg(any(test, feature = "mirror"))]
    pub(crate) fn set_key(&self, key: Key) {
        *self.lock_key() = Some(key);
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

    /// Decrypts a thumbnail of `media` fetched with [`Self::get_thumb_raw`] (or its
    /// file, fetched without `raw`: both are encrypted with the media's IV). Returns it
    /// unchanged when the library is not encrypted.
    pub fn decrypt_thumb(&self, media: &Media, data: &[u8]) -> Result<Vec<u8>> {
        if !self.is_encrypted() {
            return Ok(data.to_vec());
        }
        let key = (*self.lock_key()).ok_or(Error::PassphraseRequired)?;
        decrypt_media_data(&key, media, data)
    }

    /// The file of a media, whole: decrypted in an encrypted library (set the
    /// passphrase first). With `query.unsupported_mime`, the server converts photos
    /// of those types (or of any type a browser cannot show, with `"all"`) to WebP;
    /// it cannot in an encrypted library.
    pub async fn get_media(&self, media: &Media, query: &MediaFileQuery) -> Result<Vec<u8>> {
        let decrypt = self.is_encrypted() && !query.raw;
        if decrypt && !self.has_passphrase() {
            return Err(Error::PassphraseRequired);
        }
        let path = self.path(&format!("/medias/{}", path_segment(&media.id)));
        let mut request = Request::get(path);
        request.query = media_file_params(query);
        request.timeout = Some(MEDIA_TIMEOUT);
        let data = self.client.request(request).await?.body;
        if decrypt {
            self.decrypt_thumb(media, &data)
        } else {
            Ok(data)
        }
    }

    /// The URL of a media file and a token to open it, for a player that streams it
    /// itself with HTTP range requests. The bytes are the stored ones: in an encrypted
    /// library they are encrypted, and the server does not answer range requests, so
    /// use [`Self::get_media`] there.
    pub async fn media_url(&self, media_id: &str, query: &MediaFileQuery) -> Result<AuthorizedUrl> {
        let path = self.path(&format!("/medias/{}", path_segment(media_id)));
        self.client
            .authorized_url(&path, &media_file_params(query))
            .await
    }

    /// Opens a media of an encrypted library for reading by ranges, decrypted: for a
    /// player that streams and seeks (see [`EncryptedMediaReader`]). Set the
    /// passphrase first. Needs a server that answers range requests on encrypted
    /// files; an older one gives an error saying it needs an update.
    pub async fn open_encrypted_media(&self, media: &Media) -> Result<EncryptedMediaReader> {
        if !self.is_encrypted() {
            return Err(Error::transport(
                "this library is not encrypted: stream its files with media_url",
            ));
        }
        let key = (*self.lock_key()).ok_or(Error::PassphraseRequired)?;
        let iv = media
            .iv
            .as_deref()
            .ok_or_else(|| Error::malformed("encrypted media without IV", None))?;
        EncryptedMediaReader::open(
            self.clone(),
            media.id.clone(),
            key,
            decode_iv(iv)?,
            media.size,
        )
        .await
    }

    /// One media with its relations, its faces and its backups. `None` when the
    /// library has no media with this id.
    pub async fn get_media_metadata(&self, media_id: &str) -> Result<Option<MediaItem>> {
        let request = Request::get(format!("{}/metadata", self.media_path(media_id)));
        self.client.get_json_with(request).await
    }

    /// The media whose file has this hash: the one the server keeps in `Media::md5`, or
    /// the hash of the original file when the server converted it. `None` when the
    /// library has none.
    pub async fn get_media_by_hash(&self, hash: &str) -> Result<Option<MediaItem>> {
        #[derive(serde::Deserialize)]
        struct Exist {
            media: Option<MediaItem>,
        }
        let request = Request::get(self.path("/medias/exist")).query("hash", hash);
        let exist: Exist = self.client.get_json_with(request).await?;
        Ok(exist.media)
    }

    /// Changes a media and returns it. Only the set fields change; `add_tags`,
    /// `remove_tags`, `add_people`, `add_series`... change its relations.
    pub async fn update_media(&self, media_id: &str, update: &MediaForUpdate) -> Result<Media> {
        let request = Request::patch(self.media_path(media_id));
        self.client.get_json_with(with_json(request, update)?).await
    }

    /// Saves how far the user is in a media (a position in a video, a page of a
    /// book...). The server stores `progress` as given.
    pub async fn set_media_progress(
        &self,
        media_id: &str,
        progress: u64,
    ) -> Result<RsMediaProgress> {
        let request = Request::patch(format!("{}/progress", self.media_path(media_id)))
            .json(serde_json::json!({ "progress": progress }));
        self.client.get_json_with(request).await
    }

    /// Removes medias, with their files. Returns those removed: an id the library does
    /// not have is skipped.
    pub async fn remove_medias(&self, media_ids: &[String]) -> Result<Vec<Media>> {
        let request =
            Request::delete(self.path("/medias")).json(serde_json::json!({ "ids": media_ids }));
        self.client.get_json_with(request).await
    }

    /// A URL of a media file that anyone can open for 6 hours, without the user's
    /// token: for a download manager, another app or a cast device. Needs an HTTP
    /// transport.
    pub async fn media_share_url(&self, media_id: &str) -> Result<String> {
        let path = self.media_path(media_id);
        let token = self
            .get_share_token(Request::get(format!("{path}/sharetoken")))
            .await?;
        self.url(&path, &[("sharetoken".to_owned(), token)]).await
    }

    /// Adds medias from URLs: the server downloads the requests of `download` (as one
    /// media with `group`) and returns the medias created. It can take long: see
    /// [`Self::download_medias_in_background`]. When a request holds several files and
    /// none is selected, the server asks for a selection and this is an error.
    pub async fn download_medias(&self, download: &RsGroupDownload) -> Result<Vec<Media>> {
        let path = self.path("/medias/download");
        let mut request = with_json(Request::post(path.clone()), download)?;
        request.timeout = Some(DOWNLOAD_TIMEOUT);
        let answer: Value = self.client.get_json_with(request).await?;
        if answer.get("needFileSelection").is_some() {
            return Err(Error::malformed(
                "the server needs a file selection: set selected_file on the request",
                Some(&path),
            ));
        }
        serde_json::from_value(answer)
            .map_err(|e| Error::malformed(format!("unexpected answer: {e}"), Some(&path)))
    }

    /// Like [`Self::download_medias`], without waiting: the server downloads in the
    /// background, and the medias come with the `medias` events.
    pub async fn download_medias_in_background(&self, download: &RsGroupDownload) -> Result<()> {
        let request = Request::post(self.path("/medias/download")).query("spawn", "true");
        self.client.request(with_json(request, download)?).await?;
        Ok(())
    }

    /// `GET <path>` with the fields of `query` as parameters, read as JSON.
    async fn get_list<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &impl serde::Serialize,
    ) -> Result<T> {
        let mut request = Request::get(self.path(path));
        request.query = query_params(query)?;
        self.client.get_json_with(request).await
    }

    /// The number of medias matching `query` (its `limit` and `page_key` are ignored).
    pub async fn count_medias(&self, query: &MediaQuery) -> Result<u64> {
        #[derive(serde::Deserialize)]
        struct Count {
            count: u64,
        }
        let filter = serde_json::to_string(query)
            .map_err(|e| Error::transport(format!("invalid media query: {e}")))?;
        let request = Request::get(self.path("/medias/count")).query("filter", filter);
        let count: Count = self.client.get_json_with(request).await?;
        Ok(count.count)
    }

    /// The tags of the library matching `query`. With `after`, only those modified
    /// strictly after it (Unix milliseconds); page with `limit` and `offset`.
    pub async fn get_tags(&self, query: &TagQuery) -> Result<Vec<Tag>> {
        self.get_list("/tags", query).await
    }

    /// Adds a tag to the library and returns it as created. The server chooses its
    /// `id`; `parent` puts it under another tag.
    pub async fn create_tag(&self, tag: &TagForAdd) -> Result<Tag> {
        let request = with_json(Request::post(self.path("/tags")), tag)?;
        self.client.get_json_with(request).await
    }

    /// Changes a tag and returns it. Only the set fields change: `name` renames it,
    /// `parent` moves it under another tag (an empty id moves it to the root), and
    /// `add_alts`, `remove_alts`, `add_otherids` and `remove_otherids` change its
    /// alternative names and external ids. Needs the admin role on the library.
    pub async fn update_tag(&self, tag_id: &str, update: &TagForUpdate) -> Result<Tag> {
        let request = Request::patch(self.item_path("tags", tag_id, ""));
        self.client.get_json_with(with_json(request, update)?).await
    }

    /// Merges the tag `tag_id` into the tag `into` and removes it. Returns the tag
    /// kept.
    pub async fn merge_tag(&self, tag_id: &str, into: &str) -> Result<Tag> {
        let request = Request::patch(self.item_path("tags", tag_id, "/merge"))
            .json(serde_json::json!({ "into": into }));
        self.client.get_json_with(request).await
    }

    /// Removes a tag and returns it as it was.
    pub async fn remove_tag(&self, tag_id: &str) -> Result<Tag> {
        let request = Request::delete(self.item_path("tags", tag_id, ""));
        self.client.get_json_with(request).await
    }

    /// The people of the library matching `query`, like [`Self::get_tags`].
    pub async fn get_people(&self, query: &PeopleQuery) -> Result<Vec<Person>> {
        self.get_list("/people", query).await
    }

    /// One person, `None` when the library has no person with this id.
    pub async fn get_person(&self, person_id: &str) -> Result<Option<Person>> {
        let request = Request::get(self.item_path("people", person_id, ""));
        self.client.get_json_with(request).await
    }

    /// Adds a person to the library and returns them as created. The server chooses
    /// their `id`.
    pub async fn create_person(&self, person: &PersonForAdd) -> Result<Person> {
        let request = with_json(Request::post(self.path("/people")), person)?;
        self.client.get_json_with(request).await
    }

    /// Changes a person and returns them. Only the set fields change; `add_alts`,
    /// `remove_alts`, `add_socials`, `add_otherids`... change their alternative names,
    /// links and external ids.
    pub async fn update_person(&self, person_id: &str, update: &PersonForUpdate) -> Result<Person> {
        let request = Request::patch(self.item_path("people", person_id, ""));
        self.client.get_json_with(with_json(request, update)?).await
    }

    /// The portrait of a person, as the bytes of an image file. The server has no
    /// other image for a person: it does not read `defaulting`.
    pub async fn get_person_image(
        &self,
        person_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Vec<u8>> {
        self.get_image(self.item_path("people", person_id, "/image"), options)
            .await
    }

    /// Removes a person and returns them as they were. Needs the admin role on the
    /// library.
    pub async fn remove_person(&self, person_id: &str) -> Result<Person> {
        let request = Request::delete(self.item_path("people", person_id, ""));
        self.client.get_json_with(request).await
    }

    /// Merges the person `source` into the person `target`, who gets their faces;
    /// `source` is then removed. Returns the number of faces moved. Needs the admin
    /// role on the library.
    pub async fn merge_people(&self, source: &str, target: &str) -> Result<u64> {
        #[derive(serde::Deserialize)]
        struct Merged {
            faces_transferred: u64,
        }
        let request = Request::post(self.path("/people/merge")).json(serde_json::json!({
            "sourcePersonId": source,
            "targetPersonId": target,
        }));
        let merged: Merged = self.client.get_json_with(request).await?;
        Ok(merged.faces_transferred)
    }

    /// The people of a title (`kind`: `movies`, `series` or `books`), with their roles.
    async fn get_title_people(&self, kind: &str, id: &str) -> Result<Vec<PersonWithRoles>> {
        let request = Request::get(self.item_path(kind, id, "/people"));
        self.client.get_json_with(request).await
    }

    /// The people of a movie (cast and crew), with their roles in it.
    pub async fn get_movie_people(&self, movie_id: &str) -> Result<Vec<PersonWithRoles>> {
        self.get_title_people("movies", movie_id).await
    }

    /// The people of a series (cast and crew), with their roles in it.
    pub async fn get_serie_people(&self, serie_id: &str) -> Result<Vec<PersonWithRoles>> {
        self.get_title_people("series", serie_id).await
    }

    /// The people of a book (authors...), with their roles in it.
    pub async fn get_book_people(&self, book_id: &str) -> Result<Vec<PersonWithRoles>> {
        self.get_title_people("books", book_id).await
    }

    /// The series of the library matching `query`, with their relations, like
    /// [`Self::get_tags`].
    pub async fn get_series(&self, query: &SerieQuery) -> Result<Vec<ItemWithRelations<Serie>>> {
        self.get_list("/series", query).await
    }

    /// Adds a series to the library, with its relations (tags, people), and returns it
    /// as created. The server chooses its `id`, and refuses a series whose external
    /// ids (imdb, tmdb...) the library already has.
    pub async fn create_serie(
        &self,
        serie: &ItemWithRelations<Serie>,
    ) -> Result<ItemWithRelations<Serie>> {
        let request = with_json(Request::post(self.path("/series")), serie)?;
        self.client.get_json_with(request).await
    }

    /// Changes a series and returns it, with its relations. Only the set fields
    /// change. Needs the admin role on the library.
    pub async fn update_serie(
        &self,
        serie_id: &str,
        update: &SerieForUpdate,
    ) -> Result<ItemWithRelations<Serie>> {
        let request = Request::patch(self.item_path("series", serie_id, ""));
        self.client.get_json_with(with_json(request, update)?).await
    }

    /// An image of a series, as the bytes of an image file: its poster, or the
    /// `options.kind` asked. With `defaulting`, the background stands in for a missing
    /// card.
    pub async fn get_serie_image(
        &self,
        serie_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Vec<u8>> {
        self.get_image(self.item_path("series", serie_id, "/image"), options)
            .await
    }

    /// The still of an episode, as the bytes of an image file. The server does not
    /// read `options.kind`. With `defaulting`, the card of the series, or else its
    /// background, stands in for a missing still.
    pub async fn get_episode_image(
        &self,
        serie_id: &str,
        season: u32,
        number: u32,
        options: &ImageRequestOptions,
    ) -> Result<Vec<u8>> {
        let path = self.episode_path(serie_id, season, number, "/image");
        self.get_image(path, options).await
    }

    /// Removes a series and returns it as it was. With `delete_medias`, its medias are
    /// removed too, with their files (a virtual file's source stays).
    pub async fn remove_serie(&self, serie_id: &str, delete_medias: bool) -> Result<Serie> {
        self.remove_title("series", serie_id, delete_medias).await
    }

    /// Marks an episode watched by the user at `date` (Unix milliseconds), or not
    /// watched with a `date` of 0.
    pub async fn set_episode_watched(
        &self,
        serie_id: &str,
        season: u32,
        number: u32,
        date: i64,
    ) -> Result<()> {
        let path = self.episode_path(serie_id, season, number, "/watched");
        self.post_watched(path, date).await
    }

    /// Saves how far the user is in an episode. The server stores `progress` as given.
    pub async fn set_episode_progress(
        &self,
        serie_id: &str,
        season: u32,
        number: u32,
        progress: u64,
    ) -> Result<()> {
        let path = self.episode_path(serie_id, season, number, "/progress");
        self.post_progress(path, progress).await
    }

    /// Adds a file found by a source search to an episode: the server downloads
    /// `request` and returns the media created.
    pub async fn add_searched_episode_media(
        &self,
        serie_id: &str,
        season: u32,
        number: u32,
        request: &RsRequest,
    ) -> Result<Media> {
        let path = self.episode_path(serie_id, season, number, "/search");
        self.post_searched_media(path, request).await
    }

    /// The movies of the library matching `query`, with their relations, like
    /// [`Self::get_tags`].
    pub async fn get_movies(&self, query: &MovieQuery) -> Result<Vec<ItemWithRelations<Movie>>> {
        self.get_list("/movies", query).await
    }

    /// Adds a movie to the library, with its relations (tags, people), and returns it
    /// as created. The server chooses its `id`, and refuses a movie whose external
    /// ids (imdb, tmdb...) the library already has.
    pub async fn create_movie(
        &self,
        movie: &ItemWithRelations<Movie>,
    ) -> Result<ItemWithRelations<Movie>> {
        let request = with_json(Request::post(self.path("/movies")), movie)?;
        self.client.get_json_with(request).await
    }

    /// Changes a movie and returns it, with its relations. Only the set fields change.
    pub async fn update_movie(
        &self,
        movie_id: &str,
        update: &MovieForUpdate,
    ) -> Result<ItemWithRelations<Movie>> {
        let request = Request::patch(self.item_path("movies", movie_id, ""));
        self.client.get_json_with(with_json(request, update)?).await
    }

    /// An image of a movie, as the bytes of an image file: its poster, or the
    /// `options.kind` asked. With `defaulting`, the background stands in for a missing
    /// card.
    pub async fn get_movie_image(
        &self,
        movie_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Vec<u8>> {
        self.get_image(self.item_path("movies", movie_id, "/image"), options)
            .await
    }

    /// Removes a movie and returns it as it was. With `delete_medias`, its medias are
    /// removed too, with their files (a virtual file's source stays).
    pub async fn remove_movie(&self, movie_id: &str, delete_medias: bool) -> Result<Movie> {
        self.remove_title("movies", movie_id, delete_medias).await
    }

    /// Marks a movie watched by the user at `date` (Unix milliseconds), or not watched
    /// with a `date` of 0.
    pub async fn set_movie_watched(&self, movie_id: &str, date: i64) -> Result<()> {
        let path = self.item_path("movies", movie_id, "/watched");
        self.post_watched(path, date).await
    }

    /// Saves how far the user is in a movie. The server stores `progress` as given.
    pub async fn set_movie_progress(&self, movie_id: &str, progress: u64) -> Result<()> {
        let path = self.item_path("movies", movie_id, "/progress");
        self.post_progress(path, progress).await
    }

    /// Adds a file found by a source search to a movie: the server downloads
    /// `request` and returns the media created.
    pub async fn add_searched_movie_media(
        &self,
        movie_id: &str,
        request: &RsRequest,
    ) -> Result<Media> {
        let path = self.item_path("movies", movie_id, "/search");
        self.post_searched_media(path, request).await
    }

    /// The episodes of the library matching `query` (of all series without
    /// `serie_ref`), like [`Self::get_tags`]. An episode's id is
    /// [`Episode::id`]: series, season and number.
    pub async fn get_episodes(&self, query: &EpisodeQuery) -> Result<Vec<Episode>> {
        self.get_list("/series/episodes", query).await
    }

    /// The books of the library matching `query`, with their relations, like
    /// [`Self::get_tags`].
    pub async fn get_books(&self, query: &BookQuery) -> Result<Vec<ItemWithRelations<Book>>> {
        self.get_list("/books", query).await
    }

    /// One book, with its relations.
    pub async fn get_book(&self, book_id: &str) -> Result<ItemWithRelations<Book>> {
        let request = Request::get(self.item_path("books", book_id, ""));
        self.client.get_json_with(request).await
    }

    /// Adds a book to the library, with its relations, and returns it as created. The
    /// server chooses its `id`. With `upsert_tags`, `upsert_people` or `upsert_serie`,
    /// the tags, people or series its relations give in full (`tags_details`,
    /// `people_details`, `series_details`) are created when the library lacks them.
    pub async fn create_book(
        &self,
        book: &ItemWithRelations<Book>,
        upsert_tags: bool,
        upsert_people: bool,
        upsert_serie: bool,
    ) -> Result<ItemWithRelations<Book>> {
        let mut request = with_json(Request::post(self.path("/books")), book)?;
        let options = [
            ("upsertTags", upsert_tags),
            ("upsertPeople", upsert_people),
            ("upsertSerie", upsert_serie),
        ];
        for (name, _) in options.iter().filter(|(_, set)| *set) {
            request = request.query(*name, "true");
        }
        self.client.get_json_with(request).await
    }

    /// Changes a book and returns it, with its relations. Only the set fields change.
    pub async fn update_book(
        &self,
        book_id: &str,
        update: &BookForUpdate,
    ) -> Result<ItemWithRelations<Book>> {
        let request = Request::patch(self.item_path("books", book_id, ""));
        self.client.get_json_with(with_json(request, update)?).await
    }

    /// An image of a book, as the bytes of an image file: its poster, or the
    /// `options.kind` asked. With `defaulting`, the poster stands in for a missing
    /// image of another type.
    pub async fn get_book_image(
        &self,
        book_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Vec<u8>> {
        self.get_image(self.item_path("books", book_id, "/image"), options)
            .await
    }

    /// Removes a book and returns it as it was. With `delete_medias`, its medias are
    /// removed too, with their files (a virtual file's source stays).
    pub async fn remove_book(&self, book_id: &str, delete_medias: bool) -> Result<Book> {
        self.remove_title("books", book_id, delete_medias).await
    }

    /// Marks a book read by the user at `date` (Unix milliseconds), or not read with a
    /// `date` of 0.
    pub async fn set_book_watched(&self, book_id: &str, date: i64) -> Result<()> {
        let path = self.item_path("books", book_id, "/watched");
        self.post_watched(path, date).await
    }

    /// Sets the poster of a book to `image`, the bytes of an image file (JPEG, PNG,
    /// WebP...): the server converts it.
    pub async fn update_book_poster(&self, book_id: &str, image: &[u8]) -> Result<()> {
        let mut request = Request::post(self.item_path("books", book_id, "/image"));
        request.body = Some(multipart_file(image));
        self.client.request(request).await?;
        Ok(())
    }

    /// The channels of the library matching `query`, with their tags and their
    /// variants (one per quality). Page with `limit` and `offset`.
    pub async fn get_channels(&self, query: &ChannelQuery) -> Result<Vec<Channel>> {
        self.get_list("/channels", query).await
    }

    /// The logo of a channel, as the bytes of an image file. The server has no other
    /// image for a channel: it does not read `defaulting`.
    pub async fn get_channel_image(
        &self,
        channel_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Vec<u8>> {
        self.get_image(self.item_path("channels", channel_id, "/image"), options)
            .await
    }

    /// The URL of a channel's logo and a token to open it, for an image view that
    /// fetches it itself. Needs an HTTP transport.
    pub async fn channel_image_url(
        &self,
        channel_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<AuthorizedUrl> {
        let path = self.item_path("channels", channel_id, "/image");
        self.client
            .authorized_url(&path, &image_params(options)?)
            .await
    }

    /// Adds a tag to a channel.
    pub async fn add_tag_to_channel(&self, channel_id: &str, tag_id: &str) -> Result<()> {
        let request = Request::post(self.item_path("channels", channel_id, "/tags"))
            .json(serde_json::json!({ "tagId": tag_id }));
        self.client.request(request).await?;
        Ok(())
    }

    /// Removes a tag from a channel.
    pub async fn remove_tag_from_channel(&self, channel_id: &str, tag_id: &str) -> Result<()> {
        let rest = format!("/tags/{}", path_segment(tag_id));
        let request = Request::delete(self.item_path("channels", channel_id, &rest));
        self.client.request(request).await?;
        Ok(())
    }

    /// The URL of a channel's stream and a token to open it, for a player. `quality`
    /// picks one of the channel's variants; without it the server picks the best.
    /// Needs an HTTP transport.
    pub async fn channel_stream_url(
        &self,
        channel_id: &str,
        quality: Option<&str>,
    ) -> Result<AuthorizedUrl> {
        self.channel_url(channel_id, "/stream", quality).await
    }

    /// The URL of a channel's HLS playlist and a token to open it, for players that
    /// need HLS: the server starts converting the stream when the playlist is read.
    /// Stop it with [`Self::stop_channel_hls`]. Needs an HTTP transport.
    pub async fn channel_hls_url(
        &self,
        channel_id: &str,
        quality: Option<&str>,
    ) -> Result<AuthorizedUrl> {
        self.channel_url(channel_id, "/hls/playlist.m3u8", quality)
            .await
    }

    async fn channel_url(
        &self,
        channel_id: &str,
        rest: &str,
        quality: Option<&str>,
    ) -> Result<AuthorizedUrl> {
        let query: Vec<(String, String)> = quality
            .map(|quality| ("quality".to_owned(), quality.to_owned()))
            .into_iter()
            .collect();
        let path = self.item_path("channels", channel_id, rest);
        self.client.authorized_url(&path, &query).await
    }

    /// Stops the HLS conversion of a channel, started by reading
    /// [`Self::channel_hls_url`].
    pub async fn stop_channel_hls(&self, channel_id: &str) -> Result<()> {
        let request = Request::delete(self.item_path("channels", channel_id, "/hls"));
        self.client.request(request).await?;
        Ok(())
    }

    /// Searches the library's metadata sources (plugins) for movies: by `lookup.name`,
    /// narrowed by its `people`, `series` and `tags`. Each item is what one source
    /// found. `sources` keeps only these sources (source paths or plugin ids; empty:
    /// all). For more results of a source, send its `next_page_key` back in
    /// `lookup.page_key`, with that source alone in `sources`. The server reads no
    /// `lookup.ids` here.
    pub async fn search_movies_stream(
        &self,
        lookup: &RsLookupMovie,
        sources: &[String],
    ) -> Result<SearchStream<SearchResultGroup>> {
        let filters = lookup_filters(&lookup.people, &lookup.series, &lookup.tags);
        let fields = [
            ("name", lookup.name.as_deref()),
            ("pageKey", lookup.page_key.as_deref()),
            ("filters", filters.as_deref()),
        ];
        let query = search_params(&fields, sources);
        self.search_stream(self.path("/movies/searchstream"), query)
            .await
    }

    /// Searches the library's metadata sources for series, like
    /// [`Self::search_movies_stream`].
    pub async fn search_series_stream(
        &self,
        lookup: &RsLookupSerie,
        sources: &[String],
    ) -> Result<SearchStream<SearchResultGroup>> {
        let filters = lookup_filters(&lookup.people, &lookup.series, &lookup.tags);
        let fields = [
            ("name", lookup.name.as_deref()),
            ("pageKey", lookup.page_key.as_deref()),
            ("filters", filters.as_deref()),
        ];
        let query = search_params(&fields, sources);
        self.search_stream(self.path("/series/searchstream"), query)
            .await
    }

    /// Searches the library's metadata sources for books, like
    /// [`Self::search_movies_stream`], also by `lookup.author` and by the ISBN-13 of
    /// `lookup.ids` (the only id the server reads here). The server refuses a search
    /// with none of a name, an author, an ISBN or a filter.
    pub async fn search_books_stream(
        &self,
        lookup: &RsLookupBook,
        sources: &[String],
    ) -> Result<SearchStream<SearchResultGroup>> {
        let filters = lookup_filters(&lookup.people, &lookup.series, &lookup.tags);
        let fields = [
            ("name", lookup.name.as_deref()),
            ("author", lookup.author.as_deref()),
            ("isbn13", lookup.ids.as_ref().and_then(|ids| ids.isbn13())),
            ("pageKey", lookup.page_key.as_deref()),
            ("filters", filters.as_deref()),
        ];
        let query = search_params(&fields, sources);
        self.search_stream(self.path("/books/searchstream"), query)
            .await
    }

    /// Searches the library's metadata sources for people by `lookup.name`, like
    /// [`Self::search_movies_stream`], without filters.
    pub async fn search_people_stream(
        &self,
        lookup: &RsLookupPerson,
        sources: &[String],
    ) -> Result<SearchStream<SearchResultGroup>> {
        let fields = [
            ("name", lookup.name.as_deref()),
            ("pageKey", lookup.page_key.as_deref()),
        ];
        let query = search_params(&fields, sources);
        self.search_stream(self.path("/people/searchstream"), query)
            .await
    }

    /// Searches the library's sources (plugins) for files of a movie. Each item is
    /// what one source found: its `downloads`, and their requests one by one in
    /// `results`. Add one to the library with [`Self::add_searched_movie_media`].
    /// `name` replaces the movie's name in the search. `sources` keeps only these
    /// sources (source paths or plugin ids; empty: all). For more results of a
    /// source, send its `next_page_key` back in `page_key`, with that source alone
    /// in `sources`: the server refuses a page key otherwise.
    pub async fn search_movie_medias_stream(
        &self,
        movie_id: &str,
        name: Option<&str>,
        sources: &[String],
        page_key: Option<&str>,
    ) -> Result<SearchStream<SseLookupSearchEvent>> {
        let query = search_params(&[("name", name), ("pageKey", page_key)], sources);
        self.search_stream(self.item_path("movies", movie_id, "/searchstream"), query)
            .await
    }

    /// Searches the library's sources for files of an episode, like
    /// [`Self::search_movie_medias_stream`]; `name` replaces the name of the series.
    /// Add one with [`Self::add_searched_episode_media`].
    pub async fn search_episode_medias_stream(
        &self,
        serie_id: &str,
        season: u32,
        number: u32,
        name: Option<&str>,
        sources: &[String],
        page_key: Option<&str>,
    ) -> Result<SearchStream<SseLookupSearchEvent>> {
        let query = search_params(&[("name", name), ("pageKey", page_key)], sources);
        let path = self.episode_path(serie_id, season, number, "/searchstream");
        self.search_stream(path, query).await
    }

    /// Searches the library's sources for files of a book, like
    /// [`Self::search_movie_medias_stream`]. Add one with [`Self::download_medias`].
    pub async fn search_book_medias_stream(
        &self,
        book_id: &str,
        name: Option<&str>,
        sources: &[String],
        page_key: Option<&str>,
    ) -> Result<SearchStream<SseLookupSearchEvent>> {
        let query = search_params(&[("name", name), ("pageKey", page_key)], sources);
        self.search_stream(self.item_path("books", book_id, "/searchstream"), query)
            .await
    }

    /// Runs a request through the library's plugins and returns it processed: a link
    /// turned into a direct one, a status that says what to do next
    /// ([`RsRequest::status`])...
    pub async fn process_request(&self, request: &RsRequest) -> Result<RsRequest> {
        let path = self.path("/plugins/requests/process");
        self.client
            .get_json_with(with_json(Request::post(path), request)?)
            .await
    }

    /// Runs a request through the library's plugins and returns what it gives, whole:
    /// an image behind a protected link, for example.
    pub async fn process_request_bytes(&self, request: &RsRequest) -> Result<Vec<u8>> {
        let path = self.path("/plugins/requests/process/stream");
        let mut http = with_json(Request::post(path), request)?;
        http.timeout = Some(MEDIA_TIMEOUT);
        Ok(self.client.request(http).await?.body)
    }

    /// Asks the library's plugins for a link to `request` that does not expire, to
    /// keep it. Returns the request with that link and `permanent` set.
    pub async fn check_request_permanent(&self, request: &RsRequest) -> Result<RsRequest> {
        let path = self.path("/plugins/requests/permanent");
        self.client
            .get_json_with(with_json(Request::post(path), request)?)
            .await
    }

    /// Hands a request to a plugin that prepares it in the background (a debrid
    /// service fetching a torrent, for example). Returns the task; its progress comes
    /// with the `request_processing` events. `media_ref` ties it to a media.
    pub async fn add_request(
        &self,
        request: &RsRequest,
        media_ref: Option<&str>,
    ) -> Result<RsRequestProcessing> {
        let body = serde_json::json!({ "request": request, "mediaRef": media_ref });
        let http = Request::post(self.path("/plugins/requests/add")).json(body);
        self.client.get_json_with(http).await
    }

    /// A URL that streams what the request URL `url` gives, through the server and
    /// its plugins, that anyone can open for 6 hours without the user's token: for a
    /// player. Needs an HTTP transport.
    pub async fn request_share_url(&self, url: &str) -> Result<String> {
        let token = Request::get(self.path("/plugins/requests/url/sharetoken")).query("url", url);
        let token = self.get_share_token(token).await?;
        let query = [
            ("sharetoken".to_owned(), token),
            ("url".to_owned(), url.to_owned()),
        ];
        self.url(&self.path("/plugins/requests/url/stream"), &query)
            .await
    }

    /// What was deleted from the library: with `after`, strictly after it (Unix
    /// milliseconds). Page with `limit` and `offset`.
    pub async fn get_deleted(&self, query: &DeletedQuery) -> Result<Vec<RsDeleted>> {
        self.get_list("/deleted", query).await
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
    use crate::transport::{Body, Method, RawEvent, Transport};
    use crate::types::media::{FileType, SqlOrder};
    use crate::types::person::PersonType;
    use rs_plugin_common_interfaces::lookup::{RsLookupMatchType, RsLookupMetadataResult};

    fn client(transport: Arc<dyn Transport>) -> RedseatClient {
        let client = RedseatClient::new(ClientOptions::new(transport));
        client.set_token(ServerToken {
            token: "t".into(),
            expires: i64::MAX,
        });
        client
    }

    fn library(crypt: bool) -> ServerLibraryForRead {
        serde_json::from_value(serde_json::json!({
            "id": "lib 1", "name": "Photos", "source": "PathProvider", "type": "photos", "crypt": crypt
        }))
        .unwrap()
    }

    fn media_json(id: &str, added: i64) -> serde_json::Value {
        serde_json::json!({"id": id, "name": format!("{id}.jpg"), "type": "photo",
            "mimetype": "image/jpeg", "added": added, "modified": added, "created": added})
    }

    /// A library on a server that answers every request with `answer`.
    fn api_answering(answer: serde_json::Value) -> (LibraryApi, Arc<FakeTransport>) {
        let fake = FakeTransport::new(move |_| Ok(FakeTransport::json(answer.clone())));
        (LibraryApi::new(client(fake.clone()), library(false)), fake)
    }

    /// Checks the method, path, query and JSON body of a request.
    #[track_caller]
    fn assert_sent(
        request: &Request,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<serde_json::Value>,
    ) {
        assert_eq!(request.method, method);
        assert_eq!(request.path, path);
        let sent: Vec<(&str, &str)> = request
            .query
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(sent, query);
        assert_eq!(request.body, body.map(Body::Json));
    }

    fn tag_json(id: &str, name: &str) -> serde_json::Value {
        serde_json::json!({"id": id, "name": name, "parent": null, "alt": ["sea"],
            "modified": 2, "added": 1, "generated": false, "path": "/"})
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
    async fn downloads_and_decrypts_media_files() {
        let key = redseat_crypto::derive_key("secret");
        let iv = redseat_crypto::random_iv().unwrap();
        let content = b"\x00\x00\x00\x18ftypmp42 a whole video file".repeat(40);
        let file = redseat_crypto::encrypt_file_bytes(
            &key,
            &iv,
            &content,
            Some("video/mp4"),
            Some((b"thumb", "image/jpeg")),
            None,
        )
        .unwrap();
        // Without `raw`, the server sends the file after its header and thumb.
        let header = redseat_crypto::FileHeader::decode(&file).unwrap();
        let data = file[header.data_offset() as usize..].to_vec();
        let fake = FakeTransport::new(move |request| {
            assert_eq!(request.path, "/libraries/lib%201/medias/m%201");
            Ok(FakeTransport::bytes(data.clone()))
        });
        let api = LibraryApi::new(client(fake.clone()), library(true));
        let media = Media {
            id: "m 1".into(),
            iv: Some(base64::engine::general_purpose::STANDARD.encode(iv)),
            ..Default::default()
        };
        let query = MediaFileQuery::default();
        let error = api.get_media(&media, &query).await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::PassphraseRequired);

        *api.lock_key() = Some(key);
        assert_eq!(api.get_media(&media, &query).await.unwrap(), content);
        let request = &fake.requests()[0];
        assert!(request.query.is_empty());
        assert_eq!(request.timeout, Some(MEDIA_TIMEOUT));
    }

    #[tokio::test]
    async fn asks_the_server_to_convert_unsupported_photos() {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::bytes(b"webp".to_vec())));
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let media = Media {
            id: "m1".into(),
            ..Default::default()
        };
        let query = MediaFileQuery {
            unsupported_mime: vec!["image/heic".into(), "all".into()],
            page: Some(2),
            raw: true,
        };
        assert_eq!(api.get_media(&media, &query).await.unwrap(), b"webp");
        let requests = fake.requests();
        let pairs: Vec<(&str, &str)> = requests[0]
            .query
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("unsupportedMime", "image/heic"),
                ("unsupportedMime", "all"),
                ("page", "2"),
                ("raw", "true")
            ]
        );
    }

    #[tokio::test]
    async fn gives_media_urls_with_a_token() {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::bytes(Vec::new())));
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let query = MediaFileQuery::default();
        // Not an HTTP transport: no URL.
        assert!(api.media_url("m 1", &query).await.is_err());

        fake.set_base_url("https://host:7080/");
        let url = api.media_url("m 1", &query).await.unwrap();
        assert_eq!(url.url, "https://host:7080/libraries/lib%201/medias/m%201");
        assert_eq!(url.authorization(), "Bearer t");
        assert_eq!(url.expires, i64::MAX);
        assert_eq!(
            url.with_token_query(),
            "https://host:7080/libraries/lib%201/medias/m%201?token=t"
        );
        assert!(!format!("{url:?}").contains("Bearer"));
    }

    #[tokio::test]
    async fn lists_tags_and_people() {
        let fake = FakeTransport::new(|request| {
            Ok(FakeTransport::json(match request.path.as_str() {
                "/libraries/lib%201/tags" => serde_json::json!([
                    {"id": "t1", "name": "beach", "parent": null, "alt": null, "modified": 1,
                        "added": 1, "generated": false, "path": "/beach"}
                ]),
                "/libraries/lib%201/people" => serde_json::json!([serde_json::to_value(Person {
                    id: "p1".into(),
                    name: "Alice".into(),
                    ..Default::default()
                })
                .unwrap()]),
                other => panic!("unexpected {other}"),
            }))
        });
        let api = LibraryApi::new(client(fake), library(false));
        assert_eq!(
            api.get_tags(&TagQuery::default()).await.unwrap()[0].name,
            "beach"
        );
        assert_eq!(
            api.get_people(&PeopleQuery::default()).await.unwrap()[0].name,
            "Alice"
        );
    }

    #[tokio::test]
    async fn lists_with_after_and_pages() {
        let fake = FakeTransport::new(|request| {
            Ok(FakeTransport::json(match request.path.as_str() {
                "/libraries/lib%201/medias/count" => serde_json::json!({"count": 7}),
                _ => serde_json::json!([]),
            }))
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let pairs = |request: &Request| -> Vec<(String, String)> {
            let mut pairs = request.query.clone();
            pairs.sort();
            pairs
        };
        let owned = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };

        let tags = TagQuery {
            after: Some(41),
            limit: Some(1000),
            offset: Some(2000),
            ..Default::default()
        };
        api.get_tags(&tags).await.unwrap();
        api.get_people(&PeopleQuery::from_after(5)).await.unwrap();
        api.get_series(&SerieQuery::from_after(6)).await.unwrap();
        api.get_movies(&MovieQuery::from_after(7)).await.unwrap();
        let episodes = EpisodeQuery {
            not_seasons: vec![0, 9],
            ..EpisodeQuery::from_after(8)
        };
        api.get_episodes(&episodes).await.unwrap();
        api.get_books(&BookQuery {
            after: Some(9),
            ..Default::default()
        })
        .await
        .unwrap();
        let deleted = DeletedQuery {
            after: Some(10),
            kind: Some(crate::types::element_type::ElementType::Media),
            order: SqlOrder::ASC,
            limit: Some(1000),
            offset: Some(0),
        };
        api.get_deleted(&deleted).await.unwrap();
        let count = api.count_medias(&MediaQuery::from_after(11)).await.unwrap();
        assert_eq!(count, 7);

        let requests = fake.requests();
        let paths: Vec<&str> = requests.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/libraries/lib%201/tags",
                "/libraries/lib%201/people",
                "/libraries/lib%201/series",
                "/libraries/lib%201/movies",
                "/libraries/lib%201/series/episodes",
                "/libraries/lib%201/books",
                "/libraries/lib%201/deleted",
                "/libraries/lib%201/medias/count",
            ]
        );
        assert_eq!(
            pairs(&requests[0]),
            owned(&[("after", "41"), ("limit", "1000"), ("offset", "2000")])
        );
        assert_eq!(pairs(&requests[1]), owned(&[("after", "5")]));
        // Defaults the server reads too; the movie sort's default is left out.
        assert_eq!(
            pairs(&requests[2]),
            owned(&[("after", "6"), ("order", "DESC"), ("sort", "modified")])
        );
        assert_eq!(pairs(&requests[3]), owned(&[("after", "7")]));
        assert_eq!(
            pairs(&requests[4]),
            owned(&[("after", "8"), ("notSeasons", "0"), ("notSeasons", "9")])
        );
        assert_eq!(
            pairs(&requests[5]),
            owned(&[("after", "9"), ("order", "DESC"), ("sort", "modified")])
        );
        assert_eq!(
            pairs(&requests[6]),
            owned(&[
                ("after", "10"),
                ("limit", "1000"),
                ("offset", "0"),
                ("order", "ASC"),
                ("type", "media")
            ])
        );
        assert_eq!(filter_of(&requests[7])["after"], 11);
    }

    #[tokio::test]
    async fn changes_merges_and_removes_tags() {
        let (api, fake) = api_answering(tag_json("t 1", "beach"));
        let update = TagForUpdate {
            name: Some("beach".into()),
            parent: Some(String::new()),
            add_alts: Some(vec!["sea".into()]),
            ..Default::default()
        };
        assert_eq!(api.update_tag("t 1", &update).await.unwrap().name, "beach");
        assert_eq!(api.merge_tag("t 1", "t2").await.unwrap().id, "t 1");
        assert_eq!(
            api.remove_tag("t 1").await.unwrap().alt,
            Some(vec!["sea".to_owned()])
        );

        let requests = fake.requests();
        assert_eq!(requests[0].method, Method::Patch);
        assert_eq!(requests[0].path, "/libraries/lib%201/tags/t%201");
        let Some(Body::Json(sent)) = &requests[0].body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["name"], "beach");
        assert_eq!(sent["parent"], "");
        assert_eq!(sent["addAlts"], serde_json::json!(["sea"]));
        assert_eq!(sent["removeAlts"], serde_json::Value::Null);
        assert_sent(
            &requests[1],
            Method::Patch,
            "/libraries/lib%201/tags/t%201/merge",
            &[],
            Some(serde_json::json!({"into": "t2"})),
        );
        assert_sent(
            &requests[2],
            Method::Delete,
            "/libraries/lib%201/tags/t%201",
            &[],
            None,
        );
    }

    #[tokio::test]
    async fn reads_removes_and_merges_people() {
        let fake = FakeTransport::new(|request| {
            Ok(FakeTransport::json(match request.path.as_str() {
                "/libraries/lib%201/people/missing" => serde_json::Value::Null,
                "/libraries/lib%201/people/merge" => {
                    serde_json::json!({"status": "merged", "faces_transferred": 4})
                }
                "/libraries/lib%201/people/p%201" => {
                    serde_json::json!({"id": "p 1", "name": "Alice", "socials": null,
                        "portrait": null, "params": null, "birthday": null, "modified": 2,
                        "added": 1, "posterv": 0, "generated": false, "type": "Actor"})
                }
                // A person of a title: the person, with their roles in it.
                _ => serde_json::json!([{"id": "p 1", "name": "Alice", "socials": null,
                    "portrait": null, "params": null, "birthday": null, "modified": 2,
                    "added": 1, "posterv": 0, "generated": false,
                    "roles": ["Actor"], "characters": ["Ripley"], "rank": 0}]),
            }))
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let person = api.get_person("p 1").await.unwrap().unwrap();
        assert_eq!(person.name, "Alice");
        assert_eq!(person.kind, Some(PersonType::Actor));
        assert_eq!(api.get_person("missing").await.unwrap(), None);
        assert_eq!(api.remove_person("p 1").await.unwrap().id, "p 1");
        assert_eq!(api.merge_people("p 1", "p2").await.unwrap(), 4);
        let cast = api.get_movie_people("m 1").await.unwrap();
        assert_eq!(cast[0].person.name, "Alice");
        assert_eq!(cast[0].roles, Some(vec![PersonType::Actor]));
        assert_eq!(cast[0].characters, Some(vec!["Ripley".to_owned()]));
        api.get_serie_people("s 1").await.unwrap();
        api.get_book_people("b 1").await.unwrap();

        let requests = fake.requests();
        let person = "/libraries/lib%201/people/p%201";
        assert_sent(&requests[0], Method::Get, person, &[], None);
        assert_sent(&requests[2], Method::Delete, person, &[], None);
        assert_sent(
            &requests[3],
            Method::Post,
            "/libraries/lib%201/people/merge",
            &[],
            Some(serde_json::json!({"sourcePersonId": "p 1", "targetPersonId": "p2"})),
        );
        let people = [
            "/libraries/lib%201/movies/m%201/people",
            "/libraries/lib%201/series/s%201/people",
            "/libraries/lib%201/books/b%201/people",
        ];
        for (request, path) in requests[4..].iter().zip(people) {
            assert_sent(request, Method::Get, path, &[], None);
        }
    }

    #[tokio::test]
    async fn creates_and_removes_series() {
        let (api, fake) = api_answering(serde_json::json!({"id": "s 1", "name": "Dark",
            "modified": 2, "added": 1, "posterv": 0, "backgroundv": 0, "cardv": 0,
            "relations": {"tags": [{"id": "t1"}]}}));
        let serie = ItemWithRelations {
            item: Serie {
                name: "Dark".into(),
                ..Default::default()
            },
            relations: None,
        };
        let created = api.create_serie(&serie).await.unwrap();
        assert_eq!(created.item.id, "s 1");
        assert!(created.relations.is_some());
        assert_eq!(api.remove_serie("s 1", true).await.unwrap().name, "Dark");

        let requests = fake.requests();
        assert_eq!(requests[0].method, Method::Post);
        assert_eq!(requests[0].path, "/libraries/lib%201/series");
        let Some(Body::Json(sent)) = &requests[0].body else {
            panic!("no JSON body");
        };
        // The series and its relations are one flat object, as the server reads it.
        assert_eq!(sent["name"], "Dark");
        assert_sent(
            &requests[1],
            Method::Delete,
            "/libraries/lib%201/series/s%201",
            &[("deleteMedias", "true")],
            None,
        );
    }

    #[tokio::test]
    async fn sets_episode_history_and_adds_a_searched_file() {
        let fake = FakeTransport::new(|request| {
            Ok(if request.path.ends_with("/search") {
                FakeTransport::json(media_json("m1", 100))
            } else {
                // The history routes answer with an empty body.
                FakeTransport::bytes(Vec::new())
            })
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        api.set_episode_watched("s 1", 2, 3, 1700).await.unwrap();
        api.set_episode_progress("s 1", 2, 3, 42).await.unwrap();
        let request = RsRequest {
            url: "https://example.com/e.mkv".into(),
            ..Default::default()
        };
        let media = api
            .add_searched_episode_media("s 1", 2, 3, &request)
            .await
            .unwrap();
        assert_eq!(media.id, "m1");

        let requests = fake.requests();
        let episode = "/libraries/lib%201/series/s%201/seasons/2/episodes/3";
        assert_sent(
            &requests[0],
            Method::Post,
            &format!("{episode}/watched"),
            &[],
            Some(serde_json::json!({"date": 1700})),
        );
        assert_sent(
            &requests[1],
            Method::Post,
            &format!("{episode}/progress"),
            &[],
            Some(serde_json::json!({"progress": 42})),
        );
        assert_eq!(requests[2].method, Method::Post);
        assert_eq!(requests[2].path, format!("{episode}/search"));
        assert_eq!(requests[2].timeout, Some(DOWNLOAD_TIMEOUT));
        let Some(Body::Json(sent)) = &requests[2].body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["url"], "https://example.com/e.mkv");
    }

    #[tokio::test]
    async fn creates_changes_and_removes_movies() {
        let (api, fake) = api_answering(serde_json::json!({"id": "m 1", "name": "Alien",
            "type": null, "year": 1979, "modified": 2, "added": 1, "posterv": 0,
            "backgroundv": 0, "cardv": 0, "relations": {"tags": [{"id": "t1"}]}}));
        let movie = ItemWithRelations {
            item: Movie {
                name: "Alien".into(),
                ..Default::default()
            },
            relations: None,
        };
        assert_eq!(api.create_movie(&movie).await.unwrap().item.id, "m 1");
        let update = MovieForUpdate {
            name: Some("Aliens".into()),
            ..Default::default()
        };
        let updated = api.update_movie("m 1", &update).await.unwrap();
        assert!(updated.relations.is_some());
        assert_eq!(
            api.remove_movie("m 1", false).await.unwrap().year,
            Some(1979)
        );

        let requests = fake.requests();
        assert_eq!(requests[0].method, Method::Post);
        assert_eq!(requests[0].path, "/libraries/lib%201/movies");
        let Some(Body::Json(sent)) = &requests[0].body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["name"], "Alien");
        assert_eq!(requests[1].method, Method::Patch);
        assert_eq!(requests[1].path, "/libraries/lib%201/movies/m%201");
        let Some(Body::Json(sent)) = &requests[1].body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["name"], "Aliens");
        assert_sent(
            &requests[2],
            Method::Delete,
            "/libraries/lib%201/movies/m%201",
            &[("deleteMedias", "false")],
            None,
        );
    }

    #[tokio::test]
    async fn sets_movie_history_and_adds_a_searched_file() {
        let fake = FakeTransport::new(|request| {
            Ok(if request.path.ends_with("/search") {
                FakeTransport::json(media_json("m1", 100))
            } else {
                FakeTransport::bytes(Vec::new())
            })
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        api.set_movie_watched("m 1", 0).await.unwrap();
        api.set_movie_progress("m 1", 42).await.unwrap();
        let request = RsRequest {
            url: "https://example.com/m.mkv".into(),
            ..Default::default()
        };
        let media = api.add_searched_movie_media("m 1", &request).await.unwrap();
        assert_eq!(media.id, "m1");

        let requests = fake.requests();
        let movie = "/libraries/lib%201/movies/m%201";
        assert_sent(
            &requests[0],
            Method::Post,
            &format!("{movie}/watched"),
            &[],
            Some(serde_json::json!({"date": 0})),
        );
        assert_sent(
            &requests[1],
            Method::Post,
            &format!("{movie}/progress"),
            &[],
            Some(serde_json::json!({"progress": 42})),
        );
        assert_eq!(requests[2].method, Method::Post);
        assert_eq!(requests[2].path, format!("{movie}/search"));
        assert_eq!(requests[2].timeout, Some(DOWNLOAD_TIMEOUT));
    }

    #[tokio::test]
    async fn reads_creates_changes_and_removes_books() {
        let (api, fake) = api_answering(serde_json::json!({"id": "b 1", "name": "Dune",
            "year": 1965, "modified": 2, "added": 1, "relations": {"people": [{"id": "p1"}]}}));
        assert_eq!(api.get_book("b 1").await.unwrap().item.name, "Dune");
        let book = ItemWithRelations {
            item: Book {
                name: "Dune".into(),
                ..Default::default()
            },
            relations: None,
        };
        let created = api.create_book(&book, true, false, true).await.unwrap();
        assert_eq!(created.item.id, "b 1");
        api.create_book(&book, false, false, false).await.unwrap();
        let update = BookForUpdate {
            name: Some("Dune Messiah".into()),
            ..Default::default()
        };
        let updated = api.update_book("b 1", &update).await.unwrap();
        assert!(updated.relations.is_some());
        assert_eq!(api.remove_book("b 1", true).await.unwrap().year, Some(1965));
        api.set_book_watched("b 1", 1700).await.unwrap();

        let requests = fake.requests();
        let one = "/libraries/lib%201/books/b%201";
        assert_sent(&requests[0], Method::Get, one, &[], None);
        assert_eq!(requests[1].method, Method::Post);
        assert_eq!(requests[1].path, "/libraries/lib%201/books");
        assert_eq!(
            requests[1].query,
            [
                ("upsertTags".to_owned(), "true".to_owned()),
                ("upsertSerie".to_owned(), "true".to_owned())
            ]
        );
        let Some(Body::Json(sent)) = &requests[1].body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["name"], "Dune");
        assert!(requests[2].query.is_empty());
        assert_eq!(requests[3].method, Method::Patch);
        assert_eq!(requests[3].path, one);
        let Some(Body::Json(sent)) = &requests[3].body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["name"], "Dune Messiah");
        assert_sent(
            &requests[4],
            Method::Delete,
            one,
            &[("deleteMedias", "true")],
            None,
        );
        assert_sent(
            &requests[5],
            Method::Post,
            &format!("{one}/watched"),
            &[],
            Some(serde_json::json!({"date": 1700})),
        );
    }

    /// The files of a multipart body, read with the parser the server uses (multer,
    /// through axum).
    async fn multipart_files(body: &Body) -> Vec<Vec<u8>> {
        let Body::Bytes { content_type, data } = body else {
            panic!("not a bytes body");
        };
        let boundary = multer::parse_boundary(content_type).unwrap();
        let stream = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(data.clone())]);
        let mut multipart = multer::Multipart::new(stream, boundary);
        let mut files = Vec::new();
        while let Some(field) = multipart.next_field().await.unwrap() {
            assert_eq!(field.name(), Some("file"));
            files.push(field.bytes().await.unwrap().to_vec());
        }
        files
    }

    #[tokio::test]
    async fn uploads_a_book_poster_as_multipart() {
        let (api, fake) = api_answering(serde_json::json!({"data": "ok"}));
        // An image that holds line breaks, dashes and the usual boundary itself.
        let image = b"\xff\xd8\r\n--redseat-api-boundary--\r\n jpeg".to_vec();
        api.update_book_poster("b 1", &image).await.unwrap();

        let request = &fake.requests()[0];
        assert_eq!(request.method, Method::Post);
        assert_eq!(request.path, "/libraries/lib%201/books/b%201/image");
        assert!(request.query.is_empty());
        let body = request.body.as_ref().unwrap();
        assert_eq!(multipart_files(body).await, [image]);
    }

    #[tokio::test]
    async fn reads_changes_and_removes_medias() {
        let fake = FakeTransport::new(|request| {
            let media = media_json("m 1", 100);
            Ok(FakeTransport::json(match request.path.as_str() {
                "/libraries/lib%201/medias/m%201/metadata" => {
                    let mut media = media;
                    media["relations"] = serde_json::json!({"tags": [{"id": "t1"}]});
                    media["faces"] = serde_json::json!([]);
                    media
                }
                "/libraries/lib%201/medias/missing/metadata" => serde_json::Value::Null,
                "/libraries/lib%201/medias/exist" => {
                    let known = request.query[0].1 == "abc";
                    serde_json::json!({"exist": known, "media": known.then_some(media)})
                }
                "/libraries/lib%201/medias/m%201/progress" => serde_json::json!({
                    "mediaRef": "m 1", "userRef": "u1", "progress": 42, "modified": 5}),
                "/libraries/lib%201/medias" => serde_json::json!([media]),
                _ => media,
            }))
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let media = api.get_media_metadata("m 1").await.unwrap().unwrap();
        assert!(media.relations.is_some());
        assert_eq!(api.get_media_metadata("missing").await.unwrap(), None);
        let found = api.get_media_by_hash("abc").await.unwrap().unwrap();
        assert_eq!(found.item.id, "m 1");
        assert_eq!(api.get_media_by_hash("def").await.unwrap(), None);
        let update = MediaForUpdate {
            rating: Some(8),
            remove_tags: Some(vec!["t1".into()]),
            ..Default::default()
        };
        assert_eq!(api.update_media("m 1", &update).await.unwrap().id, "m 1");
        let progress = api.set_media_progress("m 1", 42).await.unwrap();
        assert_eq!(progress.progress, 42);
        let removed = api
            .remove_medias(&["m 1".to_owned(), "gone".to_owned()])
            .await
            .unwrap();
        assert_eq!(removed.len(), 1);

        let requests = fake.requests();
        let one = "/libraries/lib%201/medias/m%201";
        assert_sent(
            &requests[0],
            Method::Get,
            &format!("{one}/metadata"),
            &[],
            None,
        );
        assert_sent(
            &requests[2],
            Method::Get,
            "/libraries/lib%201/medias/exist",
            &[("hash", "abc")],
            None,
        );
        assert_eq!(requests[4].method, Method::Patch);
        assert_eq!(requests[4].path, one);
        let Some(Body::Json(sent)) = &requests[4].body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["rating"], 8);
        assert_eq!(sent["removeTags"], serde_json::json!(["t1"]));
        assert_sent(
            &requests[5],
            Method::Patch,
            &format!("{one}/progress"),
            &[],
            Some(serde_json::json!({"progress": 42})),
        );
        assert_sent(
            &requests[6],
            Method::Delete,
            "/libraries/lib%201/medias",
            &[],
            Some(serde_json::json!({"ids": ["m 1", "gone"]})),
        );
    }

    #[tokio::test]
    async fn gives_share_urls_of_medias() {
        let fake = FakeTransport::new(|request| {
            assert_eq!(request.path, "/libraries/lib%201/medias/m%201/sharetoken");
            // The token is the whole body, as text.
            Ok(FakeTransport::bytes(b"v4.local.a+b".to_vec()))
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        // Not an HTTP transport: no URL.
        assert!(api.media_share_url("m 1").await.is_err());

        fake.set_base_url("https://host:7080");
        assert_eq!(
            api.media_share_url("m 1").await.unwrap(),
            "https://host:7080/libraries/lib%201/medias/m%201?sharetoken=v4.local.a%2Bb"
        );
    }

    #[tokio::test]
    async fn downloads_medias_from_urls() {
        let fake = FakeTransport::new(|request| {
            let url = match &request.body {
                Some(Body::Json(body)) => body["requests"][0]["url"].as_str().unwrap().to_owned(),
                _ => panic!("no JSON body"),
            };
            Ok(FakeTransport::json(if !request.query.is_empty() {
                serde_json::json!({"downloading": true})
            } else if url.ends_with(".zip") {
                serde_json::json!({"needFileSelection": true, "request": {"url": url}})
            } else {
                serde_json::json!([media_json("m1", 100)])
            }))
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let download = |url: &str| RsGroupDownload {
            requests: vec![RsRequest {
                url: url.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let medias = api.download_medias(&download("https://e.com/a.jpg")).await;
        assert_eq!(medias.unwrap()[0].id, "m1");
        let error = api
            .download_medias(&download("https://e.com/a.zip"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("file selection"));
        api.download_medias_in_background(&download("https://e.com/a.jpg"))
            .await
            .unwrap();

        let requests = fake.requests();
        for request in &requests {
            assert_eq!(request.method, Method::Post);
            assert_eq!(request.path, "/libraries/lib%201/medias/download");
        }
        assert!(requests[0].query.is_empty());
        assert_eq!(requests[0].timeout, Some(DOWNLOAD_TIMEOUT));
        assert_eq!(requests[2].query, [("spawn".to_owned(), "true".to_owned())]);
        assert_eq!(requests[2].timeout, None);
    }

    #[tokio::test]
    async fn tags_channels_and_gives_their_stream_urls() {
        let (api, fake) = api_answering(serde_json::json!({"status": "ok"}));
        api.add_tag_to_channel("c 1", "t 1").await.unwrap();
        api.remove_tag_from_channel("c 1", "t 1").await.unwrap();
        api.stop_channel_hls("c 1").await.unwrap();

        let requests = fake.requests();
        let channel = "/libraries/lib%201/channels/c%201";
        assert_sent(
            &requests[0],
            Method::Post,
            &format!("{channel}/tags"),
            &[],
            Some(serde_json::json!({"tagId": "t 1"})),
        );
        assert_sent(
            &requests[1],
            Method::Delete,
            &format!("{channel}/tags/t%201"),
            &[],
            None,
        );
        assert_sent(
            &requests[2],
            Method::Delete,
            &format!("{channel}/hls"),
            &[],
            None,
        );

        // Not an HTTP transport: no URL.
        assert!(api.channel_stream_url("c 1", None).await.is_err());
        fake.set_base_url("https://host:7080");
        let stream = api.channel_stream_url("c 1", None).await.unwrap();
        assert_eq!(stream.url, format!("https://host:7080{channel}/stream"));
        assert_eq!(stream.authorization(), "Bearer t");
        let hls = api.channel_hls_url("c 1", Some("720p")).await.unwrap();
        assert_eq!(
            hls.with_token_query(),
            format!("https://host:7080{channel}/hls/playlist.m3u8?quality=720p&token=t")
        );
    }

    #[tokio::test]
    async fn processes_requests_through_plugins() {
        let fake = FakeTransport::new(|request| {
            Ok(match request.path.as_str() {
                "/libraries/lib%201/plugins/requests/process/stream" => {
                    FakeTransport::bytes(b"\xff\xd8 jpeg".to_vec())
                }
                "/libraries/lib%201/plugins/requests/url/sharetoken" => {
                    FakeTransport::bytes(b"v4.local.share".to_vec())
                }
                "/libraries/lib%201/plugins/requests/add" => {
                    FakeTransport::json(serde_json::json!({"id": "rp1", "processingId": "42",
                        "pluginId": "debrid", "progress": 0, "status": "pending",
                        "mediaRef": "m1", "modified": 2, "added": 1}))
                }
                _ => FakeTransport::json(serde_json::json!({"url": "https://cdn.e.com/f.mkv",
                    "status": "finalPublic", "permanent": true, "mime": "video/x-matroska"})),
            })
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let request = RsRequest {
            url: "https://e.com/f".into(),
            ..Default::default()
        };
        let processed = api.process_request(&request).await.unwrap();
        assert_eq!(processed.url, "https://cdn.e.com/f.mkv");
        assert_eq!(
            processed.status,
            rs_plugin_common_interfaces::request::RsRequestStatus::FinalPublic
        );
        let image = api.process_request_bytes(&request).await.unwrap();
        assert_eq!(image, b"\xff\xd8 jpeg");
        assert!(
            api.check_request_permanent(&request)
                .await
                .unwrap()
                .permanent
        );
        let task = api.add_request(&request, Some("m1")).await.unwrap();
        assert_eq!(task.id, "rp1");
        assert_eq!(task.media_ref.as_deref(), Some("m1"));
        api.add_request(&request, None).await.unwrap();

        let requests = fake.requests();
        let plugins = "/libraries/lib%201/plugins/requests";
        for (request, rest) in requests
            .iter()
            .zip(["process", "process/stream", "permanent"])
        {
            assert_eq!(request.method, Method::Post);
            assert_eq!(request.path, format!("{plugins}/{rest}"));
            let Some(Body::Json(sent)) = &request.body else {
                panic!("no JSON body");
            };
            assert_eq!(sent["url"], "https://e.com/f");
        }
        assert_eq!(requests[3].method, Method::Post);
        assert_eq!(requests[3].path, format!("{plugins}/add"));
        let Some(Body::Json(sent)) = &requests[3].body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["request"]["url"], "https://e.com/f");
        assert_eq!(sent["mediaRef"], "m1");
        let Some(Body::Json(sent)) = &requests[4].body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["mediaRef"], serde_json::Value::Null);

        // Not an HTTP transport: no URL.
        assert!(api.request_share_url("https://e.com/f?a=1").await.is_err());
        fake.set_base_url("https://host:7080");
        assert_eq!(
            api.request_share_url("https://e.com/f?a=1").await.unwrap(),
            format!(
                "https://host:7080{plugins}/url/stream?sharetoken=v4.local.share\
                 &url=https%3A%2F%2Fe.com%2Ff%3Fa%3D1"
            )
        );
        let token = fake.requests().pop().unwrap();
        assert_sent(
            &token,
            Method::Get,
            &format!("{plugins}/url/sharetoken"),
            &[("url", "https://e.com/f?a=1")],
            None,
        );
    }

    fn person_json(id: &str, name: &str) -> serde_json::Value {
        serde_json::json!({"id": id, "name": name, "socials": null, "portrait": null,
            "params": null, "birthday": null, "modified": 2, "added": 1, "posterv": 0,
            "generated": false, "type": "Actor"})
    }

    #[tokio::test]
    async fn creates_a_tag() {
        let (api, fake) = api_answering(tag_json("t 1", "beach"));
        let tag = TagForAdd {
            name: "beach".into(),
            parent: Some("t0".into()),
            alt: Some(vec!["sea".into()]),
            ..Default::default()
        };
        assert_eq!(api.create_tag(&tag).await.unwrap().id, "t 1");

        let request = &fake.requests()[0];
        assert_eq!(request.method, Method::Post);
        assert_eq!(request.path, "/libraries/lib%201/tags");
        let Some(Body::Json(sent)) = &request.body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["name"], "beach");
        assert_eq!(sent["parent"], "t0");
        assert_eq!(sent["alt"], serde_json::json!(["sea"]));
        assert_eq!(sent["generated"], false);
    }

    #[tokio::test]
    async fn creates_and_changes_people() {
        let (api, fake) = api_answering(person_json("p 1", "Alice"));
        let person = PersonForAdd {
            name: "Alice".into(),
            kind: Some(PersonType::Actor),
            birthday: Some(0),
            ..Default::default()
        };
        assert_eq!(api.create_person(&person).await.unwrap().id, "p 1");
        let update = PersonForUpdate {
            name: Some("Alicia".into()),
            add_alts: Some(vec!["Al".into()]),
            ..Default::default()
        };
        let updated = api.update_person("p 1", &update).await.unwrap();
        assert_eq!(updated.kind, Some(PersonType::Actor));

        let requests = fake.requests();
        assert_eq!(requests[0].method, Method::Post);
        assert_eq!(requests[0].path, "/libraries/lib%201/people");
        let Some(Body::Json(sent)) = &requests[0].body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["name"], "Alice");
        assert_eq!(sent["type"], "Actor");
        assert_eq!(sent["birthday"], 0);
        assert_eq!(requests[1].method, Method::Patch);
        assert_eq!(requests[1].path, "/libraries/lib%201/people/p%201");
        let Some(Body::Json(sent)) = &requests[1].body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["name"], "Alicia");
        assert_eq!(sent["addAlts"], serde_json::json!(["Al"]));
        assert_eq!(sent["removeAlts"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn changes_a_serie() {
        let (api, fake) = api_answering(serde_json::json!({"id": "s 1", "name": "Dark",
            "modified": 2, "added": 1, "posterv": 0, "backgroundv": 0, "cardv": 0,
            "relations": {"tags": [{"id": "t1"}]}}));
        let update = SerieForUpdate {
            name: Some("Dark".into()),
            add_alts: Some(vec!["Dunkel".into()]),
            year: Some(2017),
            ..Default::default()
        };
        let updated = api.update_serie("s 1", &update).await.unwrap();
        assert_eq!(updated.item.name, "Dark");
        assert!(updated.relations.is_some());

        let request = &fake.requests()[0];
        assert_eq!(request.method, Method::Patch);
        assert_eq!(request.path, "/libraries/lib%201/series/s%201");
        let Some(Body::Json(sent)) = &request.body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["name"], "Dark");
        assert_eq!(sent["addAlts"], serde_json::json!(["Dunkel"]));
        assert_eq!(sent["year"], 2017);
    }

    #[tokio::test]
    async fn lists_channels() {
        let (api, fake) = api_answering(serde_json::json!([{"id": "c1", "name": "TF1",
            "tvgId": "TF1.fr", "country": "FR", "tags": ["t1"], "channelNumber": 1,
            "posterv": 2, "modified": 2, "added": 1, "variants": [{"id": "v1",
            "channelRef": "c1", "quality": "HD", "streamUrl": "http://e.com/tf1"}]}]));
        let query = ChannelQuery {
            tag: Some("t1".into()),
            limit: Some(100),
            offset: Some(200),
            ..Default::default()
        };
        let channels = api.get_channels(&query).await.unwrap();
        assert_eq!(channels[0].name, "TF1");
        assert_eq!(channels[0].tags, Some(vec!["t1".to_owned()]));
        let variants = channels[0].variants.as_ref().unwrap();
        assert_eq!(variants[0].quality.as_deref(), Some("HD"));

        let request = &fake.requests()[0];
        assert_eq!(request.method, Method::Get);
        assert_eq!(request.path, "/libraries/lib%201/channels");
        let mut sent = request.query.clone();
        sent.sort();
        let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        assert_eq!(
            sent,
            [
                pair("limit", "100"),
                pair("offset", "200"),
                pair("tag", "t1")
            ]
        );
    }

    #[tokio::test]
    async fn fetches_images() {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::bytes(b"\xff\xd8 jpeg".to_vec())));
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let thumb = ImageRequestOptions {
            size: Some(ImageSize::Thumb),
            ..Default::default()
        };
        let backdrop = ImageRequestOptions {
            size: Some(ImageSize::Large),
            kind: Some(ImageType::Background),
            defaulting: true,
        };
        let original = ImageRequestOptions::default();
        assert_eq!(
            api.get_serie_image("s 1", &backdrop).await.unwrap(),
            b"\xff\xd8 jpeg"
        );
        api.get_episode_image("s 1", 2, 3, &thumb).await.unwrap();
        api.get_movie_image("m 1", &original).await.unwrap();
        api.get_book_image("b 1", &thumb).await.unwrap();
        api.get_person_image("p 1", &thumb).await.unwrap();
        api.get_channel_image("c 1", &thumb).await.unwrap();

        let requests = fake.requests();
        let sent: Vec<(&str, String)> = requests
            .iter()
            .map(|request| {
                assert_eq!(request.method, Method::Get);
                let mut query: Vec<String> = request
                    .query
                    .iter()
                    .map(|(name, value)| format!("{name}={value}"))
                    .collect();
                query.sort();
                (request.path.as_str(), query.join("&"))
            })
            .collect();
        let thumb_query = "defaulting=false&size=thumb".to_owned();
        assert_eq!(
            sent,
            [
                (
                    "/libraries/lib%201/series/s%201/image",
                    "defaulting=true&size=large&type=background".to_owned()
                ),
                (
                    "/libraries/lib%201/series/s%201/seasons/2/episodes/3/image",
                    thumb_query.clone()
                ),
                (
                    "/libraries/lib%201/movies/m%201/image",
                    "defaulting=false".to_owned()
                ),
                ("/libraries/lib%201/books/b%201/image", thumb_query.clone()),
                ("/libraries/lib%201/people/p%201/image", thumb_query.clone()),
                ("/libraries/lib%201/channels/c%201/image", thumb_query),
            ]
        );

        // The server reads no custom size or type from a query.
        let custom = ImageRequestOptions {
            size: Some(ImageSize::Custom(300)),
            ..Default::default()
        };
        assert!(api.get_movie_image("m 1", &custom).await.is_err());
        let custom = ImageRequestOptions {
            kind: Some(ImageType::Custom("fanart".into())),
            ..Default::default()
        };
        assert!(api.get_movie_image("m 1", &custom).await.is_err());
        assert_eq!(fake.requests().len(), 6);
    }

    #[tokio::test]
    async fn gives_the_url_of_a_channel_logo() {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::bytes(Vec::new())));
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let options = ImageRequestOptions {
            size: Some(ImageSize::Thumb),
            ..Default::default()
        };
        // Not an HTTP transport: no URL.
        assert!(api.channel_image_url("c 1", &options).await.is_err());

        fake.set_base_url("https://host:7080");
        let logo = api.channel_image_url("c 1", &options).await.unwrap();
        let url = url::Url::parse(&logo.url).unwrap();
        assert_eq!(url.path(), "/libraries/lib%201/channels/c%201/image");
        let mut query: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        query.sort();
        assert_eq!(
            query,
            [
                ("defaulting".to_owned(), "false".to_owned()),
                ("size".to_owned(), "thumb".to_owned())
            ]
        );
        assert_eq!(logo.authorization(), "Bearer t");
        assert!(fake.requests().is_empty());
    }

    fn results_event(data: serde_json::Value) -> Result<RawEvent> {
        Ok(RawEvent {
            event: "results".into(),
            data: data.to_string(),
            ..Default::default()
        })
    }

    /// A library on a server whose next event stream gives `events`.
    fn api_streaming(events: Vec<Result<RawEvent>>) -> (LibraryApi, Arc<FakeTransport>) {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::bytes(Vec::new())));
        fake.set_events(events);
        (LibraryApi::new(client(fake.clone()), library(false)), fake)
    }

    /// The path and the query of the last event stream opened.
    fn subscribed(fake: &FakeTransport) -> (String, Vec<(String, String)>) {
        let request = fake.subscriptions().pop().unwrap();
        assert!(
            request
                .headers
                .contains(&("Authorization".to_owned(), "Bearer t".to_owned()))
        );
        (request.path, request.query)
    }

    fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    #[tokio::test]
    async fn streams_the_results_of_a_movie_search() {
        let (api, fake) = api_streaming(vec![
            results_event(serde_json::json!({
                "sourceId": "plugin-1", "sourceName": "TMDB",
                "results": [{
                    "metadata": {"movie": {"id": "tmdb:348", "name": "Alien", "type": null,
                        "year": 1979, "modified": 0, "added": 0, "posterv": 0,
                        "backgroundv": 0, "cardv": 0}},
                    "relations": {"tags": [{"id": "t1"}]},
                    "matchType": "exactText"
                }],
                "nextPageKey": "2"
            })),
            // Not results: left out.
            Ok(RawEvent {
                event: "other".into(),
                data: "{}".into(),
                ..Default::default()
            }),
            // Results that cannot be read: an error, and the stream goes on.
            results_event(serde_json::json!({"sourceId": "plugin-2"})),
            results_event(serde_json::json!({
                "sourceId": "plugin-3", "sourceName": "IMDb", "results": []
            })),
            Err(Error::transport("connection lost")),
        ]);
        let lookup = RsLookupMovie {
            name: Some("Alien".into()),
            people: Some(vec![RsLookupPersonFilter {
                name: Some("Ridley Scott".into()),
                role: Some(PersonType::Director),
                ..Default::default()
            }]),
            page_key: Some("1".into()),
            ..Default::default()
        };
        let sources = ["plugin-1".to_owned()];
        let stream = api.search_movies_stream(&lookup, &sources).await.unwrap();
        let items: Vec<_> = stream.collect().await;

        assert_eq!(items.len(), 4);
        let first = items[0].as_ref().unwrap();
        assert_eq!(first.source_id, "plugin-1");
        assert_eq!(first.source_name, "TMDB");
        assert_eq!(first.data.next_page_key.as_deref(), Some("2"));
        let result = &first.data.results[0];
        let RsLookupMetadataResult::Movie(movie) = &result.metadata else {
            panic!("not a movie");
        };
        assert_eq!(movie.name, "Alien");
        assert_eq!(result.match_type, Some(RsLookupMatchType::ExactText));
        assert!(result.relations.is_some());
        assert!(items[1].is_err());
        let third = items[2].as_ref().unwrap();
        assert_eq!(third.source_name, "IMDb");
        assert_eq!(third.data.next_page_key, None);
        assert!(items[3].is_err());

        let (path, query) = subscribed(&fake);
        assert_eq!(path, "/libraries/lib%201/movies/searchstream");
        assert_eq!(query[0], ("name".to_owned(), "Alien".to_owned()));
        assert_eq!(query[1], ("pageKey".to_owned(), "1".to_owned()));
        assert_eq!(query[2].0, "filters");
        // The filters, as the server reads them: JSON in one parameter.
        let filters: serde_json::Value = serde_json::from_str(&query[2].1).unwrap();
        assert_eq!(
            filters,
            serde_json::json!({
                "people": [{"name": "Ridley Scott", "role": "Director"}],
                "series": null, "tags": null
            })
        );
        assert_eq!(query[3], ("source".to_owned(), "plugin-1".to_owned()));
        assert_eq!(query.len(), 4);
        assert!(fake.requests().is_empty());
    }

    #[tokio::test]
    async fn searches_series_books_and_people() {
        let serie = serde_json::json!({"serie": {"id": "s1", "name": "Dark", "modified": 0,
            "added": 0, "posterv": 0, "backgroundv": 0, "cardv": 0}});
        let book = serde_json::json!({"book": {"id": "b1", "name": "Dune", "year": 1965,
            "modified": 0, "added": 0}});
        let person = serde_json::json!({ "person": person_json("p1", "Frank Herbert") });
        let event = |metadata: &serde_json::Value| {
            vec![results_event(serde_json::json!({
                "sourceId": "plugin-1", "sourceName": "Source",
                "results": [{"metadata": metadata}]
            }))]
        };
        let (api, fake) = api_streaming(event(&serie));

        let lookup = RsLookupSerie {
            name: Some("Dark".into()),
            ..Default::default()
        };
        let stream = api.search_series_stream(&lookup, &[]).await.unwrap();
        let items: Vec<_> = stream.collect().await;
        let found = &items[0].as_ref().unwrap().data.results[0].metadata;
        assert!(matches!(found, RsLookupMetadataResult::Serie(serie) if serie.name == "Dark"));
        assert_eq!(
            subscribed(&fake),
            (
                "/libraries/lib%201/series/searchstream".to_owned(),
                pairs(&[("name", "Dark")])
            )
        );

        fake.set_events(event(&book));
        let mut ids = crate::types::rs_ids::RsIds::default();
        ids.set("isbn13", "9780441172719");
        let lookup = RsLookupBook {
            author: Some("Frank Herbert".into()),
            ids: Some(ids),
            tags: Some(vec![RsLookupTagFilter {
                name: Some("Science fiction".into()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let sources = ["plugin-1".to_owned(), "plugin-2".to_owned()];
        let stream = api.search_books_stream(&lookup, &sources).await.unwrap();
        let items: Vec<_> = stream.collect().await;
        let found = &items[0].as_ref().unwrap().data.results[0].metadata;
        assert!(matches!(found, RsLookupMetadataResult::Book(book) if book.name == "Dune"));
        let (path, query) = subscribed(&fake);
        assert_eq!(path, "/libraries/lib%201/books/searchstream");
        assert_eq!(
            query,
            pairs(&[
                ("author", "Frank Herbert"),
                ("isbn13", "9780441172719"),
                (
                    "filters",
                    r#"{"people":null,"series":null,"tags":[{"name":"Science fiction"}]}"#
                ),
                ("source", "plugin-1,plugin-2"),
            ])
        );

        fake.set_events(event(&person));
        let lookup = RsLookupPerson {
            name: Some("Frank Herbert".into()),
            page_key: Some("2".into()),
            ..Default::default()
        };
        let stream = api.search_people_stream(&lookup, &[]).await.unwrap();
        let items: Vec<_> = stream.collect().await;
        let found = &items[0].as_ref().unwrap().data.results[0].metadata;
        assert!(matches!(found, RsLookupMetadataResult::Person(person) if person.id == "p1"));
        assert_eq!(
            subscribed(&fake),
            (
                "/libraries/lib%201/people/searchstream".to_owned(),
                pairs(&[("name", "Frank Herbert"), ("pageKey", "2")])
            )
        );
    }

    #[tokio::test]
    async fn streams_the_files_found_for_a_movie_an_episode_and_a_book() {
        // One source's answer, as the server sends it: the downloads, and their
        // requests one by one.
        let found = || {
            vec![
                results_event(serde_json::json!({
                    "sourceId": "plugin-1", "sourceName": "Indexer",
                    "results": [
                        {"request": {"url": "https://e.com/a.cd1.mkv", "movie": "m 1"},
                            "matchType": "exactId"},
                        {"request": {"url": "https://e.com/a.cd2.mkv", "movie": "m 1"},
                            "matchType": "exactId"}
                    ],
                    "downloads": [{
                        "group": true,
                        "requests": [
                            {"url": "https://e.com/a.cd1.mkv", "movie": "m 1"},
                            {"url": "https://e.com/a.cd2.mkv", "movie": "m 1"}
                        ],
                        "infos": {"movie": "m 1"},
                        "matchType": "exactId"
                    }],
                    "nextPageKey": "cursor-2"
                })),
                results_event(serde_json::json!({
                    "sourceId": "plugin-2", "sourceName": "Other",
                    "results": [{"request": {"url": "https://e.com/b.mkv"}, "matchType": null}],
                    "downloads": [{"group": false, "requests": [{"url": "https://e.com/b.mkv"}]}]
                })),
            ]
        };
        let (api, fake) = api_streaming(found());

        let stream = api.search_movie_medias_stream("m 1", None, &[], None);
        let items: Vec<_> = stream.await.unwrap().collect().await;
        assert_eq!(items.len(), 2);
        let first = items[0].as_ref().unwrap();
        assert_eq!(first.source_name, "Indexer");
        assert_eq!(first.next_page_key.as_deref(), Some("cursor-2"));
        assert_eq!(first.results.len(), 2);
        assert_eq!(first.results[1].request.url, "https://e.com/a.cd2.mkv");
        assert_eq!(
            first.results[1].match_type,
            Some(RsLookupMatchType::ExactId)
        );
        assert!(first.downloads[0].group);
        assert_eq!(first.downloads[0].requests.len(), 2);
        let infos = first.downloads[0].infos.as_ref().unwrap();
        assert_eq!(infos.movie.as_deref(), Some("m 1"));
        let second = items[1].as_ref().unwrap();
        assert_eq!(second.results[0].match_type, None);
        assert_eq!(second.next_page_key, None);
        assert_eq!(
            subscribed(&fake),
            (
                "/libraries/lib%201/movies/m%201/searchstream".to_owned(),
                Vec::new()
            )
        );

        // The next results of one source, with another name.
        fake.set_events(found());
        let sources = ["plugin-1".to_owned()];
        let stream = api
            .search_episode_medias_stream("s 1", 2, 3, Some("Dark (2017)"), &sources, Some("c2"))
            .await
            .unwrap();
        assert_eq!(stream.collect::<Vec<_>>().await.len(), 2);
        assert_eq!(
            subscribed(&fake),
            (
                "/libraries/lib%201/series/s%201/seasons/2/episodes/3/searchstream".to_owned(),
                pairs(&[
                    ("name", "Dark (2017)"),
                    ("pageKey", "c2"),
                    ("source", "plugin-1")
                ])
            )
        );

        fake.set_events(found());
        let stream = api.search_book_medias_stream("b 1", None, &sources, None);
        assert_eq!(stream.await.unwrap().collect::<Vec<_>>().await.len(), 2);
        assert_eq!(
            subscribed(&fake),
            (
                "/libraries/lib%201/books/b%201/searchstream".to_owned(),
                pairs(&[("source", "plugin-1")])
            )
        );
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
