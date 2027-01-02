//! Calls on one library. Port of `@redseat/api` `library.ts`, for the calls the
//! Redseat apps use; the next-page key follows the web app's `MediasList.svelte`.
//! The server's routes are the reference for each call, not the TypeScript client.

use base64::Engine;
use futures_util::StreamExt;
use serde_json::Value;

use std::time::Duration;

use crate::client::{AuthorizedUrl, RedseatClient, url_at};
use crate::crypto::{Iv, Key};
use crate::encrypted::{EncryptedMediaReader, MediaForm};
use crate::error::{Error, Result};
use crate::library_keys::{KeyCell, LibraryKeys, open_keyring, parse_keyring};
use crate::record::{self, RecordChange, SealedFile};
use crate::transport::{Body, BoxStream, EventRequest, MaybeSend, Request, StreamBody};
use crate::types::ItemWithRelations;
use crate::types::backup::RestoreStatus;
use crate::types::book::{Book, BookForUpdate, BookQuery};
use crate::types::channel::{Channel, ChannelQuery};
use crate::types::deleted::{DeletedQuery, RsDeleted};
use crate::types::element_type::ElementType;
use crate::types::embedding::{MediaEmbeddingProcessResult, MediaEmbeddingStatus};
use crate::types::episode::{Episode, EpisodeQuery};
use crate::types::external_images::ImageType;
use crate::types::image::{ImageRequestOptions, ImageSize};
use crate::types::library::{
    LibraryEncryptionStatus, ServerLibraryForRead, ServerLibraryForUpdate,
};
use crate::types::library_stats::LibraryStats;
use crate::types::media::{
    DetectedFaceResult, FaceEmbedding, Media, MediaFileQuery, MediaFileReplacement, MediaForUpdate,
    MediaGeoCell, MediaQuery, RsSort,
};
use crate::types::media_progress::RsMediaProgress;
use crate::types::media_rating::RsMediaRating;
use crate::types::movie::{Movie, MovieForUpdate, MovieQuery};
use crate::types::person::{PeopleQuery, Person, PersonForAdd, PersonForUpdate, PersonWithRoles};
use crate::types::person_follow::{PersonFollow, PersonFollowMode, PersonQueued};
use crate::types::plugin_convert_queue::PluginConvertQueueItem;
use crate::types::request_processing::{MediaReadiness, RsRequestProcessing};
use crate::types::serie::{Serie, SerieForUpdate, SerieQuery};
use crate::types::tag::{Tag, TagForAdd, TagForUpdate, TagQuery};
use crate::types::tagging::{
    MediaTaggingProcessResult, MediaTaggingStatus, ModelTag, ModelTagsCopyResult, ModelTagsPage,
    ModelTagsQuery,
};
use rs_plugin_common_interfaces::domain::plugin::PagePlugin;
use rs_plugin_common_interfaces::lookup::{
    RsLookupBook, RsLookupMovie, RsLookupPerson, RsLookupPersonFilter, RsLookupSerie,
    RsLookupSerieFilter, RsLookupTagFilter, SearchResultGroup, SseLookupSearchEvent,
};
use rs_plugin_common_interfaces::request::{RsGroupDownload, RsRequest};
use rs_plugin_common_interfaces::url::RsLink;
use rs_plugin_common_interfaces::video::{VideoConvertPlugin, VideoConvertRequest};

/// The results of a search that the server runs through several sources (plugins): one
/// item per answer of a source, as it arrives. An item is an error for results that
/// could not be read (the stream goes on) or for a broken connection (the stream
/// ends). The stream ends when every source answered; drop it to stop the search.
pub type SearchStream<T> = BoxStream<Result<T>>;

/// What the server answers when it processes a request
/// ([`LibraryApi::process_request_answer`]).
#[derive(Debug, Clone, PartialEq)]
pub enum ProcessedRequest {
    /// The request processed: its status says what to do next.
    Request(Box<RsRequest>),
    /// Only the server can read the source: it reads it itself (it answers
    /// `{"stream": true}`), so a player cannot open it. Added to the library, the
    /// server downloads it.
    ServerOnly,
}

/// Timeout of [`LibraryApi::get_media`]: a whole file can take long to download.
pub const MEDIA_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Timeout of the calls that wait while the server downloads files itself (TS: 2 h).
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);

/// A media of a list, with its relations (tags, people, series...).
pub type MediaItem = ItemWithRelations<Media>;

/// Smallest map cell, in degrees (about 11 m), as the server.
pub const MEDIA_GEO_MIN_CELL: f64 = 0.0001;

/// A map cell size as the server takes it: refused unless a finite number above 0,
/// then kept between [`MEDIA_GEO_MIN_CELL`] and 180 degrees.
pub fn media_geo_cell(cell: f64) -> Result<f64> {
    if !cell.is_finite() || cell <= 0.0 {
        return Err(Error::transport(format!("invalid map cell size {cell}")));
    }
    Ok(cell.clamp(MEDIA_GEO_MIN_CELL, 180.0))
}

/// The video codecs with several spellings or a name of their own: the name to show, then
/// the spellings, ffprobe's (what the server writes) first. One list for what names a
/// codec and for what finds it, so two spellings shown alike are always found together.
#[cfg(any(feature = "app", feature = "sqlite"))]
pub(crate) const VIDEO_CODECS: [(&str, &[&str]); 8] = [
    ("H.264", &["h264", "avc", "avc1", "h.264"]),
    ("HEVC", &["hevc", "h265", "hvc1", "hev1", "h.265"]),
    ("AV1", &["av1", "av01"]),
    ("VP8", &["vp8", "vp08"]),
    ("VP9", &["vp9", "vp09"]),
    ("MPEG-4", &["mpeg4", "mpeg-4"]),
    ("MPEG-2", &["mpeg2video", "mpeg-2"]),
    ("ProRes", &["prores"]),
];

/// The name and the spellings of a video codec, from any of them and in any case. `None`
/// for one that has a single spelling and is shown as it is.
#[cfg(any(feature = "app", feature = "sqlite"))]
pub(crate) fn video_codec(codec: &str) -> Option<&'static (&'static str, &'static [&'static str])> {
    let codec = codec.trim();
    (VIDEO_CODECS.iter()).find(|(_, all)| all.iter().any(|one| one.eq_ignore_ascii_case(codec)))
}

/// Whether a media's file is encrypted, in either version of the format: only an encrypted
/// library's medias have an IV or a record.
pub fn is_media_encrypted(media: &Media) -> bool {
    media.iv.is_some() || media.record.is_some()
}

/// The size a media shows at before its file is read: its own, the sides swapped when its
/// EXIF orientation turns it a quarter (5 to 8). An AVIF's is already turned: the server
/// reads it from the decoded picture. (0, 0) without one.
pub fn shown_size(media: &Media) -> (u64, u64) {
    let (w, h) = (
        media.width.unwrap_or(0) as u64,
        media.height.unwrap_or(0) as u64,
    );
    let turned = media.orientation.is_some_and(|o| (5..=8).contains(&o));
    if turned && media.mimetype != "image/avif" {
        (h, w)
    } else {
        (w, h)
    }
}

/// The shape a media shows at, its width over its height, to the thousandth: that of
/// [`shown_size`], else the usual one of its type (16:9 for a video, a cover's for an
/// album, a square for the others).
pub fn media_shape(media: &Media) -> f32 {
    shape_or_usual(stored_shape(media), &media.kind.to_string())
}

/// What the copy keeps of a media's shape: the thousandths of [`media_shape`], `None`
/// without a size.
pub(crate) fn stored_shape(media: &Media) -> Option<i64> {
    let (w, h) = shown_size(media);
    (w > 0 && h > 0).then(|| ((1000. * w as f64 / h as f64).round() as i64).max(1))
}

/// [`media_shape`] from [`stored_shape`] and the media's type.
pub(crate) fn shape_or_usual(stored: Option<i64>, kind: &str) -> f32 {
    match stored {
        Some(shape) => shape as f32 / 1000.,
        None if kind == "video" => 16. / 9.,
        None if kind == "album" => 0.78,
        None => 1.,
    }
}

/// One page of medias.
#[derive(Debug, Clone)]
pub struct MediaPage {
    pub medias: Vec<MediaItem>,
    /// Put it in `MediaQuery::page_key` for the next page. `None`: no more pages.
    pub next_page_key: Option<String>,
}

/// Where a request URL streams from, in its library's path.
const REQUEST_STREAM: &str = "/plugins/requests/url/stream";

/// Calls on one library. Cheap to clone; clones share the passphrase, set
/// ([`Self::set_passphrase`]) and forgotten ([`Self::clear_passphrase`]) for all.
#[derive(Debug, Clone)]
pub struct LibraryApi {
    client: RedseatClient,
    library: ServerLibraryForRead,
    keys: KeyCell,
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
        // One without a duration is as the shortest, for the server too.
        RsSort::Duration => i64::try_from(last.duration.unwrap_or(0)).ok()?,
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

/// A file sent to a library ([`LibraryApi::upload_media`]): its bytes as they are read.
pub struct UploadFile {
    /// The name sent: the file's, encrypted in an encrypted library.
    pub filename: String,
    /// Its type: the file's, also in an encrypted library. Empty when unknown: the
    /// server guesses it from the name.
    pub mime: String,
    /// Its thumbnail, encrypted: of a library with a keyring only, whose files don't hold
    /// theirs.
    pub thumb: Option<Vec<u8>>,
    /// The bytes `chunks` gives in all.
    pub length: u64,
    pub chunks: BoxStream<Result<Vec<u8>>>,
}

impl std::fmt::Debug for UploadFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadFile")
            .field("filename", &self.filename)
            .field("mime", &self.mime)
            .field("length", &self.length)
            .finish_non_exhaustive()
    }
}

/// A random multipart boundary: a file's bytes are not searched for it.
fn upload_boundary() -> Result<String> {
    let random: String = (redseat_crypto::random_iv()?.iter())
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(format!("redseat-upload-{random}"))
}

/// What goes before and after a file's `length` bytes in the body of
/// [`LibraryApi::upload_media`]: an `info` part with `info` (JSON), a `thumb` part with the
/// file's `thumb` if any, then the `file` part.
/// The server reads `info` only when it comes first, and the file's size from the
/// part's `Content-Length` (its progress events) when given. The name is escaped as
/// browsers do.
/// Without `mime`, the part has no type: the server guesses it from the name.
fn upload_frame(
    boundary: &str,
    info: &str,
    thumb: Option<&[u8]>,
    filename: &str,
    mime: &str,
    length: Option<u64>,
) -> (Vec<u8>, Vec<u8>) {
    let filename = filename
        .replace('"', "%22")
        .replace('\r', "%0D")
        .replace('\n', "%0A");
    let mime = if mime.is_empty() {
        String::new()
    } else {
        format!("Content-Type: {mime}\r\n")
    };
    let length = length.map_or_else(String::new, |length| {
        format!("Content-Length: {length}\r\n")
    });
    let mut head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"info\"\r\n\
         Content-Type: application/json\r\n\r\n{info}\r\n"
    )
    .into_bytes();
    if let Some(thumb) = thumb {
        let start = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"thumb\"; filename=\"thumb\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        );
        head.extend_from_slice(start.as_bytes());
        head.extend_from_slice(thumb);
        head.extend_from_slice(b"\r\n");
    }
    let file = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
         {mime}{length}\r\n"
    );
    head.extend_from_slice(file.as_bytes());
    let tail = format!("\r\n--{boundary}--\r\n");
    (head, tail.into_bytes())
}

pub(crate) fn decode_iv(iv: &str) -> Result<Iv> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(iv)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(iv))
        .map_err(|e| Error::malformed(format!("media IV: {e}"), None))?;
    Ok(redseat_crypto::key::iv_from_slice(&bytes)?)
}

/// The path of `rest` in the library.
fn library_path(library: &str, rest: &str) -> String {
    format!("/libraries/{}{rest}", path_segment(library))
}

/// The path of a media's file.
fn media_path(library: &str, media_id: &str) -> String {
    library_path(library, &format!("/medias/{}", path_segment(media_id)))
}

/// The path of one item of a list (`kind`: `tags`, `people`...), or under it with
/// `rest` (`/merge`).
fn item_path(library: &str, kind: &str, id: &str, rest: &str) -> String {
    library_path(library, &format!("/{kind}/{}{rest}", path_segment(id)))
}

/// The path of one episode, or under it with `rest` (`/watched`).
fn episode_path(library: &str, serie_id: &str, season: u32, number: u32, rest: &str) -> String {
    let rest = format!("/seasons/{season}/episodes/{number}{rest}");
    item_path(library, "series", serie_id, &rest)
}

/// Decrypts data of `media` (its thumbnail, or its file sent without `raw`), in the first
/// version of the format, with `key` (from the library's passphrase,
/// [`crate::crypto::derive_key`]) and the media's IV. In the second one (the media has a
/// `record`), see `crypto::v2::decrypt_object`.
pub fn decrypt_media_data(key: &Key, media: &Media, data: &[u8]) -> Result<Vec<u8>> {
    let iv = media
        .iv
        .as_deref()
        .ok_or_else(|| Error::malformed("encrypted media without IV", None))?;
    Ok(redseat_crypto::decrypt_buffer(key, &decode_iv(iv)?, data)?)
}

/// Checks the key of a passphrase on a thumbnail of `media` (`data`, as the server
/// sends it): it must decrypt to an image. A wrong key decrypts to noise whose
/// padding still passes about one time in 256; noise that also starts like an image
/// is about one in millions.
pub(crate) fn check_passphrase(key: &Key, media: &Media, data: &[u8]) -> Result<()> {
    match decrypt_media_data(key, media, data) {
        Ok(thumb) if looks_like_image(&thumb) => Ok(()),
        _ => Err(Error::InvalidPassphrase),
    }
}

/// Whether `data` starts like an image file: JPEG, PNG, GIF, WebP, or an ISO media
/// file (AVIF, HEIC).
fn looks_like_image(data: &[u8]) -> bool {
    data.starts_with(b"\xff\xd8")
        || data.starts_with(b"\x89PNG")
        || data.starts_with(b"GIF8")
        || (data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP"))
        || data.get(4..8) == Some(b"ftyp")
}

/// A change of a media of the first version, in an encrypted library: its texts encrypted.
pub(crate) fn first_version_change(
    keys: &LibraryKeys,
    change: &MediaForUpdate,
) -> Result<MediaForUpdate> {
    let mut update = change.clone();
    let origin = update.origin.as_mut().and_then(|link| link.file.as_mut());
    let texts = (update.name.as_mut().into_iter())
        .chain(update.description.as_mut())
        .chain(origin);
    for text in texts {
        *text = keys.write_first_text(text)?;
    }
    Ok(update)
}

/// How many times a change of a record is tried on a media other devices change too.
const RECORD_TRIES: u32 = 5;

/// The plain file given to [`LibraryApi::replace_media_file`].
pub struct PlainFile<'a> {
    /// Its SHA-256, in hexadecimal.
    pub hash: &'a str,
    /// Its bytes in all.
    pub size: u64,
    /// A JPEG of it.
    pub thumb: Option<&'a [u8]>,
    pub chunks: BoxStream<Result<Vec<u8>>>,
}

/// `plain` encrypted as it comes: the header first.
pub(crate) fn sealed_chunks(
    encryptor: redseat_crypto::v2::ObjectEncryptor,
    plain: BoxStream<Result<Vec<u8>>>,
) -> BoxStream<Result<Vec<u8>>> {
    let state = Some((plain, encryptor));
    Box::pin(futures_util::stream::unfold(state, |state| async move {
        let (mut plain, mut encryptor) = state?;
        let mut out = Vec::new();
        match plain.next().await {
            Some(Ok(piece)) => {
                out.reserve(piece.len() + 512);
                match encryptor.update_into(&piece, &mut out) {
                    Ok(()) => Some((Ok(out), Some((plain, encryptor)))),
                    Err(error) => Some((Err(error.into()), None)),
                }
            }
            Some(Err(error)) => Some((Err(error), None)),
            None => match encryptor.finish_into(&mut out) {
                Ok(()) => Some((Ok(out), None)),
                Err(error) => Some((Err(error.into()), None)),
            },
        }
    }))
}

impl LibraryApi {
    pub fn new(client: RedseatClient, library: ServerLibraryForRead) -> Self {
        LibraryApi {
            client,
            library,
            keys: KeyCell::default(),
        }
    }

    /// The same library with the keys held in `keys`, shared with others.
    #[cfg(feature = "mirror")]
    pub(crate) fn sharing(mut self, keys: KeyCell) -> Self {
        self.keys = keys;
        self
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
        self.keys.is_set()
    }

    fn path(&self, rest: &str) -> String {
        library_path(self.id(), rest)
    }

    /// The path of a media's file.
    pub(crate) fn media_path(&self, media_id: &str) -> String {
        media_path(self.id(), media_id)
    }

    /// The path of one item of a list (`kind`: `tags`, `people`...), or under it with
    /// `rest` (`/merge`).
    fn item_path(&self, kind: &str, id: &str, rest: &str) -> String {
        item_path(self.id(), kind, id, rest)
    }

    /// The path of one episode, or under it with `rest` (`/watched`).
    fn episode_path(&self, serie_id: &str, season: u32, number: u32, rest: &str) -> String {
        episode_path(self.id(), serie_id, season, number, rest)
    }

    /// The URL of `path` on the server, with `query`. Needs an HTTP transport.
    async fn url(&self, path: &str, query: &[(String, String)]) -> Result<String> {
        Ok(self.client.authorized_url(path, query).await?.url)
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

    /// The keys, once the library is unlocked: what is sent to it is encrypted with them.
    #[cfg(any(feature = "mirror", feature = "photo-edit"))]
    pub(crate) fn keys(&self) -> &KeyCell {
        &self.keys
    }

    /// Sets the passphrase without a check.
    #[cfg(test)]
    pub(crate) fn set_unchecked(&self, passphrase: &str) {
        let keys = LibraryKeys::of_passphrase(self.id(), passphrase);
        self.keys.set(keys, self.keys.times_forgotten()).unwrap();
    }

    /// Medias matching `query`. Timestamps are Unix milliseconds.
    pub async fn get_medias(&self, query: &MediaQuery) -> Result<Vec<MediaItem>> {
        self.client.run(calls::get_medias(self.id(), query)?).await
    }

    /// A page of medias. Set `query.limit` to the page size, then pass
    /// `next_page_key` back in `query.page_key` for the next page.
    pub async fn get_medias_page(&self, query: &MediaQuery) -> Result<MediaPage> {
        self.client
            .run(calls::get_medias_page(self.id(), query)?)
            .await
    }

    /// The thumbnail as the server stores it: encrypted in an encrypted library.
    pub async fn get_thumb_raw(&self, media_id: &str) -> Result<Vec<u8>> {
        self.client
            .run(calls::get_thumb_raw(self.id(), media_id))
            .await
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
        self.keys.get()?.read_thumb(media, data)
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
        let call = calls::get_media_file(self.id(), &media.id, query);
        let data = self.client.run(call).await?;
        if decrypt {
            self.keys.get()?.read_file(media, &data)
        } else {
            Ok(data)
        }
    }

    /// The file of a media as the server sends it, encrypted in an encrypted library:
    /// to be kept on disk.
    #[cfg(feature = "mirror")]
    pub(crate) async fn get_media_stored(
        &self,
        media: &str,
        query: &MediaFileQuery,
    ) -> Result<Vec<u8>> {
        let call = calls::get_media_file(self.id(), media, query);
        self.client.run(call).await
    }

    /// The URL of a media file and a token to open it, for a player that streams it
    /// itself with HTTP range requests. The bytes are the stored ones: in an encrypted
    /// library they are encrypted, and the server does not answer range requests, so
    /// use [`Self::get_media`] there.
    pub async fn media_url(&self, media_id: &str, query: &MediaFileQuery) -> Result<AuthorizedUrl> {
        let path = self.media_path(media_id);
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
        // Locked, nothing is asked.
        self.keys.get()?;
        let form = if media.record.is_some() {
            MediaForm::Second(media.id.clone())
        } else {
            let iv = media
                .iv
                .as_deref()
                .ok_or_else(|| Error::malformed("encrypted media without IV", None))?;
            MediaForm::First {
                iv: decode_iv(iv)?,
                size: media.size,
            }
        };
        EncryptedMediaReader::open(self.clone(), media.id.clone(), self.keys.clone(), form).await
    }

    /// One media with its relations, its faces and its backups. `None` when the
    /// library has no media with this id.
    pub async fn get_media_metadata(&self, media_id: &str) -> Result<Option<MediaItem>> {
        self.client
            .run(calls::get_media_metadata(self.id(), media_id))
            .await
    }

    /// Whether a media can be read now, asked before playing a virtual library's media:
    /// ready, waiting for the user's choice (a service must fetch it, a person must act),
    /// or being prepared. Asking starts nothing. A media of any other library is always
    /// ready.
    pub async fn media_readiness(&self, media_id: &str) -> Result<MediaReadiness> {
        self.client
            .run(calls::media_readiness(self.id(), media_id))
            .await
    }

    /// The media whose file has this hash: the one the server keeps in `Media::md5`, or
    /// the hash of the original file when the server converted it. `None` when the
    /// library has none.
    pub async fn get_media_by_hash(&self, hash: &str) -> Result<Option<MediaItem>> {
        self.client
            .run(calls::get_media_by_hash(self.id(), hash))
            .await
    }

    /// Changes a media and returns it. Only the set fields change; `add_tags`,
    /// `remove_tags`, `add_people`, `add_series`... change its relations. Sent as given: in
    /// an encrypted library, see [`Self::change_media`].
    pub async fn update_media(&self, media_id: &str, update: &MediaForUpdate) -> Result<Media> {
        self.client
            .run(calls::update_media(self.id(), media_id, update)?)
            .await
    }

    /// Changes several medias alike and returns those changed: an id the library does
    /// not have is skipped (servers with redseat_rust #85).
    pub async fn update_medias(
        &self,
        media_ids: &[String],
        update: &MediaForUpdate,
    ) -> Result<Vec<Media>> {
        self.client
            .run(calls::update_medias(self.id(), media_ids, update)?)
            .await
    }

    /// The faces found in a media, each with the person it was given to, if any.
    pub async fn get_media_faces(&self, media_id: &str) -> Result<Vec<FaceEmbedding>> {
        self.client
            .run(calls::get_media_faces(self.id(), media_id))
            .await
    }

    /// Detects a media's faces again: the server deletes those it had, detects them and
    /// gives them to the people it recognizes. Answers the faces found, without their
    /// person: read them with [`Self::get_media_faces`]. Needs the write role.
    pub async fn detect_media_faces(&self, media_id: &str) -> Result<Vec<DetectedFaceResult>> {
        self.client
            .run(calls::detect_media_faces(self.id(), media_id))
            .await
    }

    /// Gives faces to a person (taking them from the one they had). Needs the write
    /// role.
    pub async fn assign_faces(&self, face_ids: &[String], person_id: &str) -> Result<()> {
        self.client
            .run(calls::assign_faces(self.id(), face_ids, person_id)?)
            .await
    }

    /// Takes faces from their person. Needs the write role.
    pub async fn unassign_faces(&self, face_ids: &[String]) -> Result<()> {
        self.client
            .run(calls::unassign_faces(self.id(), face_ids)?)
            .await
    }

    /// The image of a face (the part of its media around it), as the bytes of an image
    /// file.
    pub async fn get_face_image(&self, face_id: &str) -> Result<Vec<u8>> {
        self.client
            .run(calls::get_face_image(self.id(), face_id))
            .await
    }

    /// The faces given to a person, in every media of the library.
    pub async fn get_person_faces(&self, person_id: &str) -> Result<Vec<FaceEmbedding>> {
        self.client
            .run(calls::get_person_faces(self.id(), person_id))
            .await
    }

    /// Deletes a face (its person loses it; the media keeps its other faces).
    pub async fn delete_face(&self, face_id: &str) -> Result<()> {
        self.client
            .run(calls::delete_face(self.id(), face_id))
            .await
    }

    /// Has the server's model tag a media (the web app's "AI tag"): the tags it finds
    /// are added to the media as generated tags, with their confidence, and told by
    /// events.
    pub async fn predict_media_tags(&self, media_id: &str) -> Result<()> {
        self.client
            .run(calls::predict_media_tags(self.id(), media_id))
            .await
    }

    /// Reads a media's file again (its size, dimensions, codecs, EXIF...) and processes
    /// it again, then returns it.
    pub async fn refresh_media(&self, media_id: &str) -> Result<MediaItem> {
        self.client
            .run(calls::refresh_media(self.id(), media_id))
            .await
    }

    /// Has the server make a new video from a media's (trimmed, framed, re-encoded,
    /// with overlays...): `request` says how, and its `id` names the conversion in
    /// the server's [`ServerEvent::ConvertProgress`](crate::ServerEvent) events. The
    /// server's own converter (ffmpeg) runs it, or a video convert plugin
    /// (`plugin_id`), whose job is listed by [`Self::video_convert_jobs`]. The new
    /// video is added to the library when done. Needs the write role.
    pub async fn convert_media(
        &self,
        media_id: &str,
        request: &VideoConvertRequest,
        plugin_id: Option<&str>,
    ) -> Result<()> {
        self.client
            .run(calls::convert_media(
                self.id(),
                media_id,
                request,
                plugin_id,
            )?)
            .await
    }

    /// The conversions run by video convert plugins (queued, running and ended), as
    /// the server keeps them. Conversions by the server's own converter are only told
    /// by events.
    pub async fn video_convert_jobs(&self) -> Result<Vec<PluginConvertQueueItem>> {
        self.client.run(calls::video_convert_jobs(self.id())).await
    }

    /// Cancels a conversion under way, by its request's id: one waiting in the
    /// server's queue leaves it, the one the server runs stops (its `convert_progress`
    /// says `canceled`; one already past encoding ends anyway), a plugin's job is
    /// removed. `NotFound` when the server has no such conversion, or is older than
    /// the cancel. Needs the write role.
    pub async fn cancel_convert(&self, id: &str) -> Result<()> {
        self.client.run(calls::cancel_convert(self.id(), id)).await
    }

    /// Changes the library and returns it as it is now: only what `update` sets
    /// changes, `settings` merged into the stored ones. The password changes through
    /// [`Self::protect`]. Needs the admin role on the library.
    pub async fn update(&self, update: &ServerLibraryForUpdate) -> Result<ServerLibraryForRead> {
        self.client
            .run(calls::update_library(self.id(), update)?)
            .await
    }

    /// Asks the server to delete the library: it answers at once and reports its
    /// progress in `library-status` events (`delete-started`...`delete-completed`).
    /// With `delete_media`, the library's files are deleted too. Needs the server's
    /// admin role.
    pub async fn remove(&self, delete_media: bool) -> Result<()> {
        self.client
            .run(calls::remove_library(self.id(), delete_media))
            .await
    }

    /// Where the protection of the library's files stands. Needs the admin role.
    pub async fn encryption(&self) -> Result<LibraryEncryptionStatus> {
        self.client.run(calls::library_encryption(self.id())).await
    }

    /// Hides the library's files from the storage they are on: the server encrypts them
    /// with a key it makes and keeps, in the background (`library-status` events
    /// `encryption-*`). The library stays usable, and nobody is asked for a password.
    /// Asked again after a failure, it is tried again at once. Needs the admin role.
    pub async fn protect(&self) -> Result<LibraryEncryptionStatus> {
        self.client.run(calls::protect_library(self.id())).await
    }

    /// The opposite of [`Self::protect`], the same way.
    pub async fn stop_protecting(&self) -> Result<LibraryEncryptionStatus> {
        self.client
            .run(calls::stop_protecting_library(self.id()))
            .await
    }

    /// The key that opens the files of a protected library without its server, as text to
    /// keep apart. Needs the admin role.
    pub async fn recovery_key(&self) -> Result<String> {
        self.client
            .run(calls::library_recovery_key(self.id()))
            .await
    }

    /// Brings back from the library's backups its database, when it has none
    /// ([`ServerLibraryForRead::to_restore`]), and the files that are no longer there.
    /// Answers at once, the `restores` events tell how it goes; asked again after a stop
    /// or a failure, it goes on with what is left. Needs the server's admin role.
    pub async fn restore(&self) -> Result<RestoreStatus> {
        self.client.run(calls::restore_library(self.id())).await
    }

    /// Stops the restore of the library. Without one at work, the library is taken as it
    /// is, without the files left to bring back: refused (400) while it has no database.
    /// Needs the server's admin role.
    pub async fn stop_restore(&self) -> Result<()> {
        self.client
            .run(calls::stop_library_restore(self.id()))
            .await
    }

    /// Reads the library's files again in the background: new files are added, their
    /// metadata refreshed (an IPTV library reads its playlist again).
    pub async fn refresh(&self) -> Result<()> {
        self.client.run(calls::refresh_library(self.id())).await
    }

    /// Moves the files of the library's folder that no media uses to the server's
    /// trash, and clears its temporary files. Answers the files moved, with their
    /// size in bytes. Needs the admin role.
    pub async fn clean(&self) -> Result<Vec<(String, u64)>> {
        self.client.run(calls::clean_library(self.id())).await
    }

    /// Starts the face scan of the library's medias, at once.
    pub async fn scan_faces(&self) -> Result<()> {
        self.client.run(calls::scan_library_faces(self.id())).await
    }

    /// What the library holds and what is left to process. Needs the admin role.
    pub async fn stats(&self) -> Result<LibraryStats> {
        self.client.run(calls::library_stats(self.id())).await
    }

    /// Where the media embeddings (semantic search) of the library stand.
    pub async fn embeddings(&self) -> Result<MediaEmbeddingStatus> {
        self.client.run(calls::embeddings_status(self.id())).await
    }

    /// Starts an embedding pass now (with `retry_failed`, over the medias given up on
    /// too). Refused while embeddings are off or paused, and for an encrypted (`crypt`)
    /// library. Needs the admin role.
    pub async fn process_embeddings(
        &self,
        retry_failed: bool,
    ) -> Result<MediaEmbeddingProcessResult> {
        self.client
            .run(calls::process_embeddings(self.id(), retry_failed))
            .await
    }

    /// Pauses the library's embeddings, or resumes them: kept by the server, across
    /// restarts. Needs the admin role.
    pub async fn set_embeddings_paused(&self, paused: bool) -> Result<MediaEmbeddingStatus> {
        self.client
            .run(calls::set_embeddings_paused(self.id(), paused))
            .await
    }

    /// Where the background tagging of the library stands: its image classification
    /// models, each with its counts, and whether a pass runs on the server.
    pub async fn tagging(&self) -> Result<MediaTaggingStatus> {
        self.client.run(calls::tagging_status(self.id())).await
    }

    /// Queues a tagging pass over the library now (with `retry_failed`, the medias
    /// given up on are forgotten first and tried again). Refused when no model is
    /// assigned to the library. Needs the admin role.
    pub async fn process_tagging(&self, retry_failed: bool) -> Result<MediaTaggingProcessResult> {
        self.client
            .run(calls::process_tagging(self.id(), retry_failed))
            .await
    }

    /// Clears the start date of a model (`plugin`, its plugin id) in the library, so
    /// the medias added before it get tagged too: a pass is queued. Needs the admin
    /// role.
    pub async fn clear_tagging_start(&self, plugin: &str) -> Result<MediaTaggingStatus> {
        self.client
            .run(calls::clear_tagging_start(self.id(), plugin))
            .await
    }

    /// Tags medias again with a model: those an older version of it tagged, or with
    /// `all` every media it tagged. A pass is queued. Needs the admin role.
    pub async fn retag(&self, plugin: &str, all: bool) -> Result<MediaTaggingStatus> {
        self.client.run(calls::retag(self.id(), plugin, all)).await
    }

    /// Removes the tags a model gave in the library (never tags added by hand or
    /// edited by a person), and the AI tags left without medias. Refused while the
    /// model is assigned to the library: take it off first. Needs the admin role.
    pub async fn remove_model_tags(&self, plugin: &str) -> Result<MediaTaggingStatus> {
        self.client
            .run(calls::remove_model_tags(self.id(), plugin))
            .await
    }

    /// The tags of the library holding a model's ids (`plugin`, its plugin id, assigned
    /// or not), one row per tag and id, most medias first: generated, validated (a
    /// person's, still in the model's folder) or merged (anywhere else), and with
    /// `all` the ids of the model's tag list no tag holds. Paged by `offset` and
    /// `limit` (100 by default, 500 at most). Needs the admin role.
    pub async fn model_tags(&self, plugin: &str, query: &ModelTagsQuery) -> Result<ModelTagsPage> {
        self.client
            .run(calls::model_tags(self.id(), plugin, query)?)
            .await
    }

    /// Moves a model's id (`model_tag`, `wd-v3:444`) to the tag `tag`: the model's own
    /// tag holding only that id is merged into it (its medias follow); any other tag
    /// holding it keeps its medias and loses the id, so the model's next predictions
    /// go to `tag`. Answers the id's row, held by `tag`. Needs the admin role.
    pub async fn move_model_tag(
        &self,
        plugin: &str,
        model_tag: &str,
        tag: &str,
    ) -> Result<ModelTag> {
        self.client
            .run(calls::move_model_tag(self.id(), plugin, model_tag, tag)?)
            .await
    }

    /// Gives the model `plugin` the choices people made on the tags of the model
    /// `from`, matched by name; with `dry_run`, only what would be done. A 409 when
    /// the model's tag list can't be read. Needs the admin role.
    pub async fn copy_model_tags(
        &self,
        plugin: &str,
        from: &str,
        dry_run: bool,
    ) -> Result<ModelTagsCopyResult> {
        self.client
            .run(calls::copy_model_tags(self.id(), plugin, from, dry_run)?)
            .await
    }

    /// The plugins that can convert this library's videos
    /// ([`Self::convert_media`]'s `plugin_id`).
    pub async fn video_convert_plugins(&self) -> Result<Vec<VideoConvertPlugin>> {
        self.client
            .run(calls::video_convert_plugins(self.id()))
            .await
    }

    /// The library's plugins that read the pages of some sites, for an app with a browser
    /// ([`PageCapture::plugins`](crate::app::page_capture::PageCapture::plugins)): for who
    /// can add to the library. An older server answers `NotFound`.
    pub async fn page_plugins(&self) -> Result<Vec<PagePlugin>> {
        self.client.run(calls::page_plugins(self.id())).await
    }

    /// Removes a plugin's conversion from the server's list, cancelling it while it
    /// runs. Needs the write role.
    pub async fn remove_video_convert_job(&self, id: &str) -> Result<()> {
        self.client
            .run(calls::remove_video_convert_job(self.id(), id))
            .await
    }

    /// The names of the library's watermarks, the images a conversion can put over a
    /// video (`VideoOverlay::path`). `default` is the library's unnamed one.
    pub async fn watermarks(&self) -> Result<Vec<String>> {
        self.client.run(calls::watermarks(self.id())).await
    }

    /// A watermark's image, as the bytes of a PNG file.
    pub async fn get_watermark(&self, name: &str) -> Result<Vec<u8>> {
        self.client.run(calls::get_watermark(self.id(), name)).await
    }

    /// Sets the thumbnail of `media` to `image`, the bytes of an image file (JPEG, PNG,
    /// WebP...): the server makes it 512 pixels wide. In an encrypted library it is
    /// encrypted as the thumbnail its file embeds ([`Self::encrypt_thumb`]) and kept as
    /// sent, so give one of a thumbnail's size (servers with the encrypted thumbnail
    /// upload; an older one fails to read it).
    pub async fn update_media_image(&self, media: &Media, image: &[u8]) -> Result<()> {
        let image = self.encrypt_thumb(media, image)?;
        self.client
            .run(calls::update_media_image(self.id(), &media.id, &image))
            .await
    }

    /// Encrypts a thumbnail of `media` as the library's are, for [`Self::decrypt_thumb`]. Returns it unchanged when the library is not encrypted.
    pub fn encrypt_thumb(&self, media: &Media, data: &[u8]) -> Result<Vec<u8>> {
        if !self.is_encrypted() {
            return Ok(data.to_vec());
        }
        self.keys.get()?.write_thumb(media, data)
    }

    /// Saves how far the user is in a media (a position in a video, a page of a
    /// book...). The server stores `progress` as given.
    pub async fn set_media_progress(
        &self,
        media_id: &str,
        progress: u64,
    ) -> Result<RsMediaProgress> {
        self.client
            .run(calls::set_media_progress(self.id(), media_id, progress))
            .await
    }

    /// Removes medias, with their files. Returns those removed: an id the library does
    /// not have is skipped.
    pub async fn remove_medias(&self, media_ids: &[String]) -> Result<Vec<Media>> {
        self.client
            .run(calls::remove_medias(self.id(), media_ids))
            .await
    }

    /// A URL of a media file that opens for 6 hours without the user's token, at the
    /// address this device reaches the server at, which may be the home network's: for
    /// a player or a download manager of this device, or a cast device next to it. To
    /// send to someone, use [`Self::media_public_url`]. Needs an HTTP transport.
    pub async fn media_share_url(&self, media_id: &str) -> Result<String> {
        let path = self.media_path(media_id);
        let token = self.media_share_token(&path).await?;
        self.url(&path, &token).await
    }

    /// A URL of a media file that anyone, anywhere, can open for 6 hours: to share. At
    /// the server's public address ([`Transport::public_base_url`]), whatever address
    /// this device uses; [`Error::NoPublicAddress`] when it has none. Refused in an
    /// encrypted library, whose files open only with its passphrase.
    ///
    /// [`Transport::public_base_url`]: crate::Transport::public_base_url
    pub async fn media_public_url(&self, media_id: &str) -> Result<String> {
        if self.is_encrypted() {
            return Err(Error::transport(
                "The files of an encrypted library can't be shared with a link: they open only with its passphrase.",
            ));
        }
        let base = self.public_base()?;
        let path = self.media_path(media_id);
        let token = self.media_share_token(&path).await?;
        url_at(&base, &path, &token)
    }

    /// The query that opens the media at `path` without the user's token.
    async fn media_share_token(&self, path: &str) -> Result<Vec<(String, String)>> {
        let token = calls::share_token(Request::get(format!("{path}/sharetoken")));
        let token = self.client.run(token).await?;
        Ok(vec![("sharetoken".to_owned(), token)])
    }

    /// The server's public address.
    fn public_base(&self) -> Result<String> {
        (self.client.transport().public_base_url()).ok_or(Error::NoPublicAddress)
    }

    /// Adds medias from URLs: the server downloads the requests of `download` (as one
    /// media with `group`) and returns the medias created. It can take long: see
    /// [`Self::download_medias_in_background`]. When a request holds several files and
    /// none is selected, the server asks for a selection and this is an error.
    pub async fn download_medias(&self, download: &RsGroupDownload) -> Result<Vec<Media>> {
        self.client
            .run(calls::download_medias(self.id(), download)?)
            .await
    }

    /// Like [`Self::download_medias`], without waiting: the server downloads in the
    /// background. Gives the ids of the medias it makes, given up front, in the requests'
    /// order (an album is one); its `upload_progress` events carry them (`media`), and
    /// end with `finished`, `duplicate`, `failed` or `needFileSelection`. An older server
    /// gives none.
    pub async fn download_medias_in_background(
        &self,
        download: &RsGroupDownload,
    ) -> Result<Vec<String>> {
        self.client
            .run(calls::download_medias_in_background(self.id(), download)?)
            .await
    }

    /// The media of the library whose file has this hash (`md5`: the SHA-256 of the
    /// file as added, hex, lower case: `app::hash::file_hash`), if one has:
    /// a file found there need not be sent again.
    pub async fn media_exists(&self, hash: &str) -> Result<Option<Media>> {
        self.client.run(calls::media_exists(self.id(), hash)).await
    }

    /// Adds a file to the library (`POST .../medias`). `info` describes it: its name,
    /// kind, dates, what it goes with (`movie`, `add_series`, `add_tags`...), and `upload_id`
    /// to follow it in the server's `upload_progress` events. In an encrypted library it
    /// says all the server cannot read: `size`, `width`, `height`, `duration` (whole
    /// seconds), `iv`, `thumbsize`, `md5`; the file is then sent already encrypted. With a
    /// keyring, it says it in its `record`; a media the server names instead is checked by
    /// its own.
    /// `file` is sent as it is read; `progress` is told its bytes sent and their total.
    /// The server answers the media added, or the one with the same hash already there.
    /// Needs a transport that streams ([`crate::Transport::send_stream`]); a refused
    /// token is not retried.
    pub async fn upload_media(
        &self,
        info: &MediaForUpdate,
        file: UploadFile,
        progress: impl Fn(u64, u64) + MaybeSend + 'static,
    ) -> Result<Media> {
        let body = self.upload_body(info, file, progress)?;
        let request = Request::post(self.uploads_path());
        let added: Media = match self.client.send_stream(request, body).await {
            Ok(answer) => answer.json()?,
            Err(error) => {
                if let Error::Duplicate { id, .. } = &error {
                    self.check_duplicate(info, id).await?;
                }
                return Err(error);
            }
        };
        self.check_added(info, &added)?;
        Ok(added)
    }

    /// Checks the media the server answers to a file sent encrypted with `info`: another
    /// one than asked must have the same file, as its record proves. Else the file is
    /// taken as not sent.
    fn check_added(&self, info: &MediaForUpdate, added: &Media) -> Result<()> {
        let (Some(id), Some(sent)) = (&info.id, &info.record) else {
            return Ok(());
        };
        if *id == added.id {
            return Ok(());
        }
        let keys = self.keys.get()?;
        let sent = record::open(&keys, id, sent)?;
        match record::sha256(&sent) {
            Some(hash) if record::has_file(&keys, added, hash) => Ok(()),
            _ => Err(Error::malformed(
                "the server says it has this file, but the media it names has another one",
                None,
            )),
        }
    }

    /// Checks the media the server names as having already the file sent with `info`
    /// ([`Error::Duplicate`]), as [`Self::check_added`].
    async fn check_duplicate(&self, info: &MediaForUpdate, id: &str) -> Result<()> {
        if info.record.is_none() {
            return Ok(());
        }
        match self.get_media_metadata(id).await? {
            Some(media) => self.check_added(info, &media.item),
            None => Err(Error::malformed(
                "the server says it has this file, in a media it does not have",
                None,
            )),
        }
    }

    /// The media that has the file of this SHA-256 (`hash`, in hexadecimal), as
    /// [`Self::get_media_by_hash`]. An encrypted library with a keyring is asked for the
    /// hash its server has instead, then for the plain one while files of the first
    /// version may be left; a media whose record says another file is none.
    pub async fn find_file(&self, hash: &str) -> Result<Option<MediaItem>> {
        let keys = match self.is_encrypted() {
            true => self.keys.get()?,
            false => return self.get_media_by_hash(hash).await,
        };
        if keys.ring().is_none() {
            return self.get_media_by_hash(hash).await;
        }
        let asked = record::keyed_hash(&keys, hash)?;
        if let Some(media) = self.get_media_by_hash(&asked).await?
            && record::has_file(&keys, &media.item, hash)
        {
            return Ok(Some(media));
        }
        match keys.v1() {
            Some(_) => {
                let media = self.get_media_by_hash(hash).await?;
                Ok(media.filter(|media| {
                    media.item.record.is_none() || record::has_file(&keys, &media.item, hash)
                }))
            }
            None => Ok(None),
        }
    }

    /// Changes a media and returns it, as [`Self::update_media`], with `change` in clear:
    /// in an encrypted library, its name, description, place... are encrypted here. With a
    /// record, what it says is changed in the one the server has now, so what another
    /// device changed meanwhile stays.
    pub async fn change_media(&self, media_id: &str, change: &MediaForUpdate) -> Result<Media> {
        if !self.is_encrypted() {
            return self.update_media(media_id, change).await;
        }
        let keys = self.keys.get()?;
        // Without a keyring no media has a record.
        if keys.ring().is_none() {
            let update = first_version_change(&keys, change)?;
            return self.update_media(media_id, &update).await;
        }
        // A restored library is not written before an admin confirms it.
        keys.writing_key()?;
        let hidden = RecordChange::new(change.clone())?;
        if !hidden.changes_record() {
            return self.update_media(media_id, &hidden.in_clear).await;
        }
        let mut tries = 0;
        loop {
            let media = self.get_media_metadata(media_id).await?;
            let media = media.ok_or_else(|| Error::NotFound {
                message: format!("no media {media_id} on the server"),
                path: None,
            })?;
            let update = match &media.item.record {
                Some(_) => hidden.on(&keys, &media.item)?,
                None => first_version_change(&keys, change)?,
            };
            tries += 1;
            match self.update_media(media_id, &update).await {
                // Changed by another device since it was read.
                Err(Error::ChangedSinceRead { .. }) if tries < RECORD_TRIES => {}
                answer => return answer,
            }
        }
    }

    /// Replaces the file of `media`, read in clear, by `file`, encrypted with the
    /// library's current key: the same file (its SHA-256, `hash`, and its `size`) in the
    /// second version of the format, or encrypted again with a new key. What is known of
    /// the media stays. `thumb` is a JPEG of it; without one, a thumbnail of the second
    /// version stays. `file` gives the plain bytes, and `progress` is told the bytes sent
    /// and their total. [`Error::ChangedSinceRead`] when the media changed since it was
    /// read: read it again. Needs the admin role, and a keyring.
    pub async fn replace_media_file(
        &self,
        media: &Media,
        file: PlainFile<'_>,
        progress: impl Fn(u64, u64) + MaybeSend + 'static,
    ) -> Result<Media> {
        let PlainFile {
            hash,
            size,
            thumb,
            chunks,
        } = file;
        let sealed = {
            let keys = self.keys.get()?;
            SealedFile::replacing(&keys, media, hash, size, thumb)?
        };
        let missing = || Error::transport("the file was not encrypted");
        let info = MediaFileReplacement {
            modified: media.modified.unwrap_or(0),
            record: sealed.infos.record.clone().ok_or_else(missing)?,
            md5: sealed.infos.md5.clone().ok_or_else(missing)?,
            original_hash: sealed.infos.original_hash.clone(),
        };
        let (_, file) = sealed.upload(chunks);
        let body = self.form_body(&info, file, progress)?;
        let request = Request::put(format!("{}/file", self.media_path(&media.id)));
        self.client.send_stream(request, body).await?.json()
    }

    /// The path files are added to ([`Self::upload_media`]).
    pub(crate) fn uploads_path(&self) -> String {
        self.path("/medias")
    }

    /// The body of [`Self::upload_media`], read as it is sent.
    pub(crate) fn upload_body(
        &self,
        info: &MediaForUpdate,
        file: UploadFile,
        progress: impl Fn(u64, u64) + MaybeSend + 'static,
    ) -> Result<StreamBody> {
        self.form_body(info, file, progress)
    }

    fn form_body(
        &self,
        info: &impl serde::Serialize,
        file: UploadFile,
        progress: impl Fn(u64, u64) + MaybeSend + 'static,
    ) -> Result<StreamBody> {
        let info = serde_json::to_string(info)
            .map_err(|e| Error::transport(format!("invalid media infos: {e}")))?;
        let boundary = upload_boundary()?;
        // In an encrypted library the server would keep the part's length as the media's
        // size, which there is its encrypted data's alone: left out, as browsers do.
        let part_length = (!self.is_encrypted()).then_some(file.length);
        let (head, tail) = upload_frame(
            &boundary,
            &info,
            file.thumb.as_deref(),
            &file.filename,
            &file.mime,
            part_length,
        );
        let length = head.len() as u64 + file.length + tail.len() as u64;
        let total = file.length;
        let mut sent = 0u64;
        let chunks = (file.chunks).map(move |chunk| {
            if let Ok(chunk) = &chunk {
                sent += chunk.len() as u64;
                progress(sent.min(total), total);
            }
            chunk
        });
        let chunks = futures_util::stream::iter([Ok(head)])
            .chain(chunks)
            .chain(futures_util::stream::iter([Ok(tail)]));
        Ok(StreamBody {
            content_type: format!("multipart/form-data; boundary={boundary}"),
            length,
            chunks: Box::pin(chunks),
        })
    }

    /// The number of medias matching `query` (its `limit` and `page_key` are ignored).
    pub async fn count_medias(&self, query: &MediaQuery) -> Result<u64> {
        self.client
            .run(calls::count_medias(self.id(), query)?)
            .await
    }

    /// The medias matching `query` that have a position, grouped into the cells of a
    /// map grid of `cell` degrees (`GET .../medias/geo`): each cell's average position,
    /// number of medias and most recent media, the most crowded first. Cells are
    /// aligned on a world grid, so the same `cell` gives the same cells while a map
    /// pans; `query.gps_square` (`[west, south, east, north]`) limits them to the area
    /// shown. The query's order, `limit` and `page_key` are not used.
    pub async fn get_medias_geo(&self, query: &MediaQuery, cell: f64) -> Result<Vec<MediaGeoCell>> {
        self.client
            .run(calls::get_medias_geo(self.id(), query, cell)?)
            .await
    }

    /// The tags of the library matching `query`. With `after`, only those modified
    /// strictly after it (Unix milliseconds); page with `limit` and `offset`.
    pub async fn get_tags(&self, query: &TagQuery) -> Result<Vec<Tag>> {
        self.client.run(calls::get_tags(self.id(), query)?).await
    }

    /// One tag, `None` when the library has no tag with this id.
    pub async fn get_tag(&self, tag_id: &str) -> Result<Option<Tag>> {
        self.client.run(calls::get_tag(self.id(), tag_id)).await
    }

    /// Adds a tag to the library and returns it as created. The server chooses its
    /// `id`; `parent` puts it under another tag.
    pub async fn create_tag(&self, tag: &TagForAdd) -> Result<Tag> {
        self.client.run(calls::create_tag(self.id(), tag)?).await
    }

    /// Changes a tag and returns it. Only the set fields change: `name` renames it,
    /// `parent` moves it under another tag (an empty id moves it to the root), and
    /// `add_alts`, `remove_alts`, `add_otherids` and `remove_otherids` change its
    /// alternative names and external ids. Needs the admin role on the library.
    pub async fn update_tag(&self, tag_id: &str, update: &TagForUpdate) -> Result<Tag> {
        self.client
            .run(calls::update_tag(self.id(), tag_id, update)?)
            .await
    }

    /// Merges the tag `tag_id` into the tag `into` and removes it. Returns the tag
    /// kept.
    pub async fn merge_tag(&self, tag_id: &str, into: &str) -> Result<Tag> {
        self.client
            .run(calls::merge_tag(self.id(), tag_id, into))
            .await
    }

    /// Removes a tag and returns it as it was.
    pub async fn remove_tag(&self, tag_id: &str) -> Result<Tag> {
        self.client.run(calls::remove_tag(self.id(), tag_id)).await
    }

    /// The people of the library matching `query`, like [`Self::get_tags`].
    pub async fn get_people(&self, query: &PeopleQuery) -> Result<Vec<Person>> {
        self.client.run(calls::get_people(self.id(), query)?).await
    }

    /// One person, `None` when the library has no person with this id.
    pub async fn get_person(&self, person_id: &str) -> Result<Option<Person>> {
        self.client
            .run(calls::get_person(self.id(), person_id))
            .await
    }

    /// Adds a person to the library and returns them as created. The server chooses
    /// their `id`.
    pub async fn create_person(&self, person: &PersonForAdd) -> Result<Person> {
        self.client
            .run(calls::create_person(self.id(), person)?)
            .await
    }

    /// Changes a person and returns them. Only the set fields change; `add_alts`,
    /// `remove_alts`, `add_socials`, `add_otherids`... change their alternative names,
    /// links and external ids.
    pub async fn update_person(&self, person_id: &str, update: &PersonForUpdate) -> Result<Person> {
        self.client
            .run(calls::update_person(self.id(), person_id, update)?)
            .await
    }

    /// Sets the portrait of a person to `image`, the bytes of an image file (JPEG,
    /// PNG, WebP...): the server converts it.
    pub async fn update_person_image(&self, person_id: &str, image: &[u8]) -> Result<()> {
        self.client
            .run(calls::update_person_image(self.id(), person_id, image))
            .await
    }

    /// The portrait of a person, as the bytes of an image file. The server has no
    /// other image for a person: it does not read `defaulting`.
    pub async fn get_person_image(
        &self,
        person_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Vec<u8>> {
        self.client
            .run(calls::get_person_image(self.id(), person_id, options)?)
            .await
    }

    /// Removes a person and returns them as they were. Needs the admin role on the
    /// library.
    pub async fn remove_person(&self, person_id: &str) -> Result<Person> {
        self.client
            .run(calls::remove_person(self.id(), person_id))
            .await
    }

    /// Merges the person `source` into the person `target`, who gets their faces;
    /// `source` is then removed. Returns the number of faces moved. Needs the admin
    /// role on the library.
    pub async fn merge_people(&self, source: &str, target: &str) -> Result<u64> {
        self.client
            .run(calls::merge_people(self.id(), source, target))
            .await
    }

    /// The people of a movie (cast and crew), with their roles in it.
    pub async fn get_movie_people(&self, movie_id: &str) -> Result<Vec<PersonWithRoles>> {
        self.client
            .run(calls::get_movie_people(self.id(), movie_id))
            .await
    }

    /// The people of a series (cast and crew), with their roles in it.
    pub async fn get_serie_people(&self, serie_id: &str) -> Result<Vec<PersonWithRoles>> {
        self.client
            .run(calls::get_serie_people(self.id(), serie_id))
            .await
    }

    /// The people of a book (authors...), with their roles in it.
    pub async fn get_book_people(&self, book_id: &str) -> Result<Vec<PersonWithRoles>> {
        self.client
            .run(calls::get_book_people(self.id(), book_id))
            .await
    }

    /// The series of the library matching `query`, with their relations, like
    /// [`Self::get_tags`].
    pub async fn get_series(&self, query: &SerieQuery) -> Result<Vec<ItemWithRelations<Serie>>> {
        self.client.run(calls::get_series(self.id(), query)?).await
    }

    /// Adds a series to the library, with its relations (tags, people), and returns it
    /// as created. The server chooses its `id`, and refuses a series whose external
    /// ids (imdb, tmdb...) the library already has.
    pub async fn create_serie(
        &self,
        serie: &ItemWithRelations<Serie>,
    ) -> Result<ItemWithRelations<Serie>> {
        self.client
            .run(calls::create_serie(self.id(), serie)?)
            .await
    }

    /// Changes a series and returns it, with its relations. Only the set fields
    /// change. Needs the admin role on the library.
    pub async fn update_serie(
        &self,
        serie_id: &str,
        update: &SerieForUpdate,
    ) -> Result<ItemWithRelations<Serie>> {
        self.client
            .run(calls::update_serie(self.id(), serie_id, update)?)
            .await
    }

    /// Sets an image of a series (`kind`: its poster, background, card...) to `image`,
    /// the bytes of an image file (JPEG, PNG, WebP...): the server converts it. A
    /// `Custom` type is refused.
    pub async fn update_serie_image(
        &self,
        serie_id: &str,
        kind: ImageType,
        image: &[u8],
    ) -> Result<()> {
        self.client
            .run(calls::update_serie_image(self.id(), serie_id, kind, image)?)
            .await
    }

    /// An image of a series, as the bytes of an image file: its poster, or the
    /// `options.kind` asked. With `defaulting`, the background stands in for a missing
    /// card.
    pub async fn get_serie_image(
        &self,
        serie_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Vec<u8>> {
        self.client
            .run(calls::get_serie_image(self.id(), serie_id, options)?)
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
        let call = calls::get_episode_image(self.id(), serie_id, season, number, options)?;
        self.client.run(call).await
    }

    /// Removes a series and returns it as it was. With `delete_medias`, its medias are
    /// removed too, with their files (a virtual file's source stays).
    pub async fn remove_serie(&self, serie_id: &str, delete_medias: bool) -> Result<Serie> {
        self.client
            .run(calls::remove_serie(self.id(), serie_id, delete_medias))
            .await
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
        let call = calls::set_episode_watched(self.id(), serie_id, season, number, date)?;
        self.client.run(call).await
    }

    /// Saves how far the user is in an episode. The server stores `progress` as given.
    pub async fn set_episode_progress(
        &self,
        serie_id: &str,
        season: u32,
        number: u32,
        progress: u64,
    ) -> Result<()> {
        let call = calls::set_episode_progress(self.id(), serie_id, season, number, progress)?;
        self.client.run(call).await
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
        let call = calls::add_searched_episode_media(self.id(), serie_id, season, number, request)?;
        self.client.run(call).await
    }

    /// Like [`Self::add_searched_episode_media`], without waiting: see
    /// [`Self::download_medias_in_background`].
    pub async fn add_searched_episode_media_in_background(
        &self,
        serie_id: &str,
        season: u32,
        number: u32,
        request: &RsRequest,
    ) -> Result<Vec<String>> {
        let path = self.episode_path(serie_id, season, number, "/search");
        self.client
            .run(calls::post_searched_media_in_background(path, request)?)
            .await
    }

    /// The movies of the library matching `query`, with their relations, like
    /// [`Self::get_tags`].
    pub async fn get_movies(&self, query: &MovieQuery) -> Result<Vec<ItemWithRelations<Movie>>> {
        self.client.run(calls::get_movies(self.id(), query)?).await
    }

    /// Adds a movie to the library, with its relations (tags, people), and returns it
    /// as created. The server chooses its `id`, and refuses a movie whose external
    /// ids (imdb, tmdb...) the library already has.
    pub async fn create_movie(
        &self,
        movie: &ItemWithRelations<Movie>,
    ) -> Result<ItemWithRelations<Movie>> {
        self.client
            .run(calls::create_movie(self.id(), movie)?)
            .await
    }

    /// Changes a movie and returns it, with its relations. Only the set fields change.
    pub async fn update_movie(
        &self,
        movie_id: &str,
        update: &MovieForUpdate,
    ) -> Result<ItemWithRelations<Movie>> {
        self.client
            .run(calls::update_movie(self.id(), movie_id, update)?)
            .await
    }

    /// An image of a movie, as the bytes of an image file: its poster, or the
    /// `options.kind` asked. With `defaulting`, the background stands in for a missing
    /// card.
    pub async fn get_movie_image(
        &self,
        movie_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Vec<u8>> {
        self.client
            .run(calls::get_movie_image(self.id(), movie_id, options)?)
            .await
    }

    /// Removes a movie and returns it as it was. With `delete_medias`, its medias are
    /// removed too, with their files (a virtual file's source stays).
    pub async fn remove_movie(&self, movie_id: &str, delete_medias: bool) -> Result<Movie> {
        self.client
            .run(calls::remove_movie(self.id(), movie_id, delete_medias))
            .await
    }

    /// Marks a movie watched by the user at `date` (Unix milliseconds), or not watched
    /// with a `date` of 0.
    pub async fn set_movie_watched(&self, movie_id: &str, date: i64) -> Result<()> {
        self.client
            .run(calls::set_movie_watched(self.id(), movie_id, date)?)
            .await
    }

    /// Saves how far the user is in a movie. The server stores `progress` as given.
    pub async fn set_movie_progress(&self, movie_id: &str, progress: u64) -> Result<()> {
        self.client
            .run(calls::set_movie_progress(self.id(), movie_id, progress)?)
            .await
    }

    /// Adds a file found by a source search to a movie: the server downloads
    /// `request` and returns the media created.
    pub async fn add_searched_movie_media(
        &self,
        movie_id: &str,
        request: &RsRequest,
    ) -> Result<Media> {
        self.client
            .run(calls::add_searched_movie_media(
                self.id(),
                movie_id,
                request,
            )?)
            .await
    }

    /// Like [`Self::add_searched_movie_media`], without waiting: see
    /// [`Self::download_medias_in_background`].
    pub async fn add_searched_movie_media_in_background(
        &self,
        movie_id: &str,
        request: &RsRequest,
    ) -> Result<Vec<String>> {
        let path = self.item_path("movies", movie_id, "/search");
        self.client
            .run(calls::post_searched_media_in_background(path, request)?)
            .await
    }

    /// The episodes of the library matching `query` (of all series without
    /// `serie_ref`), like [`Self::get_tags`]. An episode's id is
    /// [`Episode::id`]: series, season and number.
    pub async fn get_episodes(&self, query: &EpisodeQuery) -> Result<Vec<Episode>> {
        self.client
            .run(calls::get_episodes(self.id(), query)?)
            .await
    }

    /// The books of the library matching `query`, with their relations, like
    /// [`Self::get_tags`].
    pub async fn get_books(&self, query: &BookQuery) -> Result<Vec<ItemWithRelations<Book>>> {
        self.client.run(calls::get_books(self.id(), query)?).await
    }

    /// One book, with its relations.
    pub async fn get_book(&self, book_id: &str) -> Result<ItemWithRelations<Book>> {
        self.client.run(calls::get_book(self.id(), book_id)).await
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
        let call = calls::create_book(self.id(), book, upsert_tags, upsert_people, upsert_serie)?;
        self.client.run(call).await
    }

    /// Changes a book and returns it, with its relations. Only the set fields change.
    pub async fn update_book(
        &self,
        book_id: &str,
        update: &BookForUpdate,
    ) -> Result<ItemWithRelations<Book>> {
        self.client
            .run(calls::update_book(self.id(), book_id, update)?)
            .await
    }

    /// An image of a book, as the bytes of an image file: its poster, or the
    /// `options.kind` asked. With `defaulting`, the poster stands in for a missing
    /// image of another type.
    pub async fn get_book_image(
        &self,
        book_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Vec<u8>> {
        self.client
            .run(calls::get_book_image(self.id(), book_id, options)?)
            .await
    }

    /// Removes a book and returns it as it was. With `delete_medias`, its medias are
    /// removed too, with their files (a virtual file's source stays).
    pub async fn remove_book(&self, book_id: &str, delete_medias: bool) -> Result<Book> {
        self.client
            .run(calls::remove_book(self.id(), book_id, delete_medias))
            .await
    }

    /// Marks a book read by the user at `date` (Unix milliseconds), or not read with a
    /// `date` of 0.
    pub async fn set_book_watched(&self, book_id: &str, date: i64) -> Result<()> {
        self.client
            .run(calls::set_book_watched(self.id(), book_id, date)?)
            .await
    }

    /// Sets the poster of a book to `image`, the bytes of an image file (JPEG, PNG,
    /// WebP...): the server converts it.
    pub async fn update_book_poster(&self, book_id: &str, image: &[u8]) -> Result<()> {
        self.client
            .run(calls::update_book_poster(self.id(), book_id, image))
            .await
    }

    /// The channels of the library matching `query`, with their tags and their
    /// variants (one per quality). Page with `limit` and `offset`.
    pub async fn get_channels(&self, query: &ChannelQuery) -> Result<Vec<Channel>> {
        self.client
            .run(calls::get_channels(self.id(), query)?)
            .await
    }

    /// One channel, with its tags and its variants.
    pub async fn get_channel(&self, channel_id: &str) -> Result<Channel> {
        self.client
            .run(calls::get_channel(self.id(), channel_id))
            .await
    }

    /// The logo of a channel, as the bytes of an image file. The server has no other
    /// image for a channel: it does not read `defaulting`.
    pub async fn get_channel_image(
        &self,
        channel_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Vec<u8>> {
        self.client
            .run(calls::get_channel_image(self.id(), channel_id, options)?)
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
        self.client
            .run(calls::add_tag_to_channel(self.id(), channel_id, tag_id))
            .await
    }

    /// Removes a tag from a channel.
    pub async fn remove_tag_from_channel(&self, channel_id: &str, tag_id: &str) -> Result<()> {
        self.client
            .run(calls::remove_tag_from_channel(
                self.id(),
                channel_id,
                tag_id,
            ))
            .await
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
        self.client
            .run(calls::stop_channel_hls(self.id(), channel_id))
            .await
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

    /// Searches the library's sources for files of a whole season (packs of its
    /// episodes, mostly), like [`Self::search_movie_medias_stream`]; `name` replaces the
    /// name of the series. A file of one is added to its episode with
    /// [`Self::add_searched_episode_media`].
    pub async fn search_season_medias_stream(
        &self,
        serie_id: &str,
        season: u32,
        name: Option<&str>,
        sources: &[String],
        page_key: Option<&str>,
    ) -> Result<SearchStream<SseLookupSearchEvent>> {
        let query = search_params(&[("name", name), ("pageKey", page_key)], sources);
        let rest = format!("/seasons/{season}/searchstream");
        let path = self.item_path("series", serie_id, &rest);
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

    /// Searches the library's sources (plugins) for media of a person: photos and
    /// videos they posted, found from their links (an Instagram profile...). Like
    /// [`Self::search_movie_medias_stream`]; every result is tagged with the person.
    /// Add one with [`Self::add_searched_person_media`]. The server keeps what a source
    /// found for a day or so ([`SseLookupSearchEvent::checked`] says when it was read):
    /// `refresh` reads the sources again.
    pub async fn search_person_medias_stream(
        &self,
        person_id: &str,
        name: Option<&str>,
        sources: &[String],
        page_key: Option<&str>,
        refresh: bool,
    ) -> Result<SearchStream<SseLookupSearchEvent>> {
        let refresh = refresh.then_some("true");
        let fields = [("name", name), ("pageKey", page_key), ("refresh", refresh)];
        let query = search_params(&fields, sources);
        self.search_stream(self.item_path("people", person_id, "/searchstream"), query)
            .await
    }

    /// The lookup plugins the person (saved in the library) is followed on.
    pub async fn get_person_follows(&self, person_id: &str) -> Result<Vec<PersonFollow>> {
        self.client
            .run(calls::get_person_follows(self.id(), person_id))
            .await
    }

    /// Follows the person (saved in the library) on a plugin: a source id of
    /// [`Self::search_person_medias_stream`] in a library of photos, of the person's
    /// titles search (Found Online) in a library of books, movies or shows. The server
    /// checks it once a day: what it finds new is queued (`mode` `Queue`, see
    /// [`Self::get_person_queue`]) or added at once (`Import`); what it finds now
    /// counts as seen. Following again answers the same follow, in the mode asked. The
    /// server tells its checks with [`crate::events::ServerEvent::PersonFollows`].
    pub async fn follow_person(
        &self,
        person_id: &str,
        plugin: &str,
        mode: PersonFollowMode,
    ) -> Result<PersonFollow> {
        self.client
            .run(calls::follow_person(self.id(), person_id, plugin, mode)?)
            .await
    }

    /// The library's people import queue: what follows found, waiting for the user to
    /// import or dismiss it, oldest found first. The server tells its changes with
    /// [`crate::events::ServerEvent::PersonQueue`].
    pub async fn get_person_queue(&self) -> Result<Vec<PersonQueued>> {
        self.client.run(calls::get_person_queue(self.id())).await
    }

    /// Imports queued items, one after the other in the background: the items being
    /// imported (those importing already left out). Each one is removed from the
    /// queue once imported, or stays with why it failed.
    pub async fn import_person_queued(&self, ids: &[String]) -> Result<Vec<PersonQueued>> {
        self.client
            .run(calls::person_queue(self.id(), "import", ids)?)
            .await
    }

    /// Takes queued items out of the queue, but those being imported: the items
    /// dismissed. They stay seen: no check queues them again.
    pub async fn dismiss_person_queued(&self, ids: &[String]) -> Result<Vec<PersonQueued>> {
        self.client
            .run(calls::person_queue(self.id(), "dismiss", ids)?)
            .await
    }

    /// Stops following the person on the plugin of `follow_id`.
    pub async fn unfollow_person(&self, person_id: &str, follow_id: &str) -> Result<PersonFollow> {
        self.client
            .run(calls::unfollow_person(self.id(), person_id, follow_id))
            .await
    }

    /// Adds a file found by [`Self::search_person_medias_stream`] to the library,
    /// tagged with the person (saved in the library): the server downloads
    /// `request` and returns the media created.
    pub async fn add_searched_person_media(
        &self,
        person_id: &str,
        request: &RsRequest,
    ) -> Result<Media> {
        self.client
            .run(calls::add_searched_person_media(
                self.id(),
                person_id,
                request,
            )?)
            .await
    }

    /// Like [`Self::add_searched_person_media`], without waiting: see
    /// [`Self::download_medias_in_background`].
    pub async fn add_searched_person_media_in_background(
        &self,
        person_id: &str,
        request: &RsRequest,
    ) -> Result<Vec<String>> {
        let path = self.item_path("people", person_id, "/search");
        self.client
            .run(calls::post_searched_media_in_background(path, request)?)
            .await
    }

    /// Runs a request through the library's plugins and returns it processed: a link
    /// turned into a direct one, a status that says what to do next
    /// ([`RsRequest::status`])... A source only the server can read is an error here:
    /// [`Self::process_request_answer`] tells it apart.
    pub async fn process_request(&self, request: &RsRequest) -> Result<RsRequest> {
        match self.process_request_answer(request).await? {
            ProcessedRequest::Request(request) => Ok(*request),
            ProcessedRequest::ServerOnly => Err(Error::malformed(
                "Only your server can read this source: add it to the library.",
                None,
            )),
        }
    }

    /// [`Self::process_request`], with the answer of a source only the server can
    /// read ([`ProcessedRequest::ServerOnly`]).
    pub async fn process_request_answer(&self, request: &RsRequest) -> Result<ProcessedRequest> {
        self.client
            .run(calls::process_request(self.id(), request)?)
            .await
    }

    /// Runs a request through the library's plugins and returns what it gives, whole:
    /// an image behind a protected link, for example.
    pub async fn process_request_bytes(&self, request: &RsRequest) -> Result<Vec<u8>> {
        self.client
            .run(calls::process_request_bytes(self.id(), request)?)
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
        self.client
            .run(calls::add_request(self.id(), request, media_ref))
            .await
    }

    /// The address a link points to, made by the library's URL plugins: a person's
    /// social link (`instagram` and an account) becomes its page's URL. `NotFound`
    /// when no plugin knows its platform.
    pub async fn expand_link(&self, link: &RsLink) -> Result<String> {
        self.client.run(calls::expand_link(self.id(), link)?).await
    }

    /// A link read from a URL by the library's URL plugins (its platform and id). A
    /// URL no plugin knows comes back as a `link` with the URL as its id.
    pub async fn parse_url(&self, url: &str) -> Result<RsLink> {
        self.client.run(calls::parse_url(self.id(), url)).await
    }

    /// A URL that streams what the request URL `url` gives, through the server and
    /// its plugins, for 6 hours without the user's token, at the address this device
    /// reaches the server at: for its player or a cast device next to it. To send to
    /// someone, use [`Self::request_public_url`]. Needs an HTTP transport.
    pub async fn request_share_url(&self, url: &str) -> Result<String> {
        let query = self.request_share_token(url).await?;
        self.url(&self.path(REQUEST_STREAM), &query).await
    }

    /// [`Self::request_share_url`] at the server's public address, for anyone,
    /// anywhere, as [`Self::media_public_url`]: [`Error::NoPublicAddress`] without one.
    pub async fn request_public_url(&self, url: &str) -> Result<String> {
        let base = self.public_base()?;
        let query = self.request_share_token(url).await?;
        url_at(&base, &self.path(REQUEST_STREAM), &query)
    }

    /// The query that streams the request URL `url` without the user's token.
    async fn request_share_token(&self, url: &str) -> Result<Vec<(String, String)>> {
        let token = Request::get(self.path("/plugins/requests/url/sharetoken")).query("url", url);
        let token = self.client.run(calls::share_token(token)).await?;
        Ok(vec![
            ("sharetoken".to_owned(), token),
            ("url".to_owned(), url.to_owned()),
        ])
    }

    /// A URL that streams `request`, a request the server processed (`finalPrivate`),
    /// as it is: its link, headers, cookies and manifest, without running the plugins
    /// again. Anyone can open it for 6 hours without the user's token: for a player.
    /// A server without this route gets [`Self::request_share_url`] of its link. Needs
    /// an HTTP transport.
    pub async fn request_share_stream_url(&self, request: &RsRequest) -> Result<String> {
        let token = match self
            .client
            .run(calls::request_share_token(self.id(), request)?)
            .await
        {
            Ok(token) => token,
            // An older server: the link only.
            Err(error) if matches!(error.status(), Some(404 | 405)) => {
                return self.request_share_url(&request.url).await;
            }
            Err(error) => return Err(error),
        };
        let query = [("sharetoken".to_owned(), token)];
        self.url(&self.path("/plugins/requests/shared/stream"), &query)
            .await
    }

    /// What was deleted from the library: with `after`, strictly after it (Unix
    /// milliseconds). Page with `limit` and `offset`.
    pub async fn get_deleted(&self, query: &DeletedQuery) -> Result<Vec<RsDeleted>> {
        self.client.run(calls::get_deleted(self.id(), query)?).await
    }

    /// The user's ratings in the library (of medias, movies, shows, books...), the
    /// oldest change first: with `after`, those changed strictly after it (Unix
    /// milliseconds); with `kind`, of that kind only. The server sends them all at
    /// once.
    pub async fn get_ratings(
        &self,
        after: Option<i64>,
        kind: Option<ElementType>,
    ) -> Result<Vec<RsMediaRating>> {
        self.client
            .run(calls::get_ratings(self.id(), after, kind)?)
            .await
    }

    /// How far the user is in the medias of the library, the oldest change first: with
    /// `after`, those changed strictly after it (Unix milliseconds). The server sends
    /// them all at once.
    pub async fn get_progresses(&self, after: Option<i64>) -> Result<Vec<RsMediaProgress>> {
        self.client
            .run(calls::get_progresses(self.id(), after)?)
            .await
    }

    /// Sets the user's rating of a movie, a show or a book (`kind` `Movie`, `Serie` or
    /// `Book`), 0 to 10; the server answers with it and tells it by a `media_rating`
    /// event. A media's rating goes with its update ([`Self::update_media`]).
    pub async fn set_rating(
        &self,
        kind: &ElementType,
        id: &str,
        rating: f64,
    ) -> Result<RsMediaRating> {
        self.client
            .run(calls::set_rating(self.id(), kind, id, rating)?)
            .await
    }

    /// Sets the passphrase of an encrypted library: [`Error::InvalidPassphrase`] when it is
    /// a wrong one. With a keyring, it opens it. Without one, it is checked on the
    /// thumbnail of one media when there is one, and a failure to fetch that thumbnail
    /// gives its own error. [`Error::PassphraseRequired`] when it was cleared meanwhile.
    ///
    /// Nothing is remembered here of the keyring: an app that keeps a copy unlocks its
    /// libraries with `Mirror::set_passphrase`, which refuses an older one.
    pub async fn set_passphrase(&self, passphrase: &str) -> Result<()> {
        let forgotten = self.keys.times_forgotten();
        let keys = match &self.library.keyring {
            Some(keyring) => {
                let ring = open_keyring(parse_keyring(keyring)?, passphrase).await?;
                LibraryKeys::of_keyring(self.id(), ring)
            }
            None => {
                let keys = LibraryKeys::of_passphrase(self.id(), passphrase);
                if let Some(first) = keys.v1() {
                    self.check_key(first.file).await?;
                }
                keys
            }
        };
        self.keys.set(keys, forgotten)
    }

    /// Sets the library's keyring, its first one or the one that follows
    /// ([`crate::types::library::LibraryKeyringUpdate`]): [`Error::ChangedSinceRead`] when
    /// another device did it first. Needs the admin role. `Mirror` has what changes a
    /// keyring: `create_keyring`, `change_passphrase`...
    pub async fn set_keyring(&self, keyring: &str) -> Result<ServerLibraryForRead> {
        self.client
            .run(calls::set_keyring(self.id(), keyring)?)
            .await
    }

    /// Checks the files' key of a passphrase of the first version on the thumbnail of one
    /// of the last medias, if any has one.
    pub(crate) async fn check_key(&self, key: Key) -> Result<()> {
        if !self.is_encrypted() {
            return Ok(());
        }
        let query = MediaQuery {
            limit: Some(50),
            ..Default::default()
        };
        let medias = self.get_medias(&query).await?;
        let sample = (medias.iter())
            .map(|m| &m.item)
            .find(|media| media.thumbsize.unwrap_or(0) > 0 && media.iv.is_some());
        if let Some(media) = sample {
            let data = self.get_thumb_raw(&media.id).await?;
            check_passphrase(&key, media, &data)?;
        }
        Ok(())
    }

    /// Forgets the passphrase: this handle and its clones read the library as locked at
    /// once, and what they were fetching to decrypt fails with
    /// [`Error::PassphraseRequired`], as do the open readers of
    /// [`Self::open_encrypted_media`]. A library of a copy is locked with
    /// `Mirror::forget_passphrase`, which also tells the copy's listeners.
    pub fn clear_passphrase(&self) {
        self.keys.forget();
    }
}

/// The calls of [`LibraryApi`] as [`Call`](crate::Call)s, for a host that sends
/// requests itself (see [`crate::call`]). Each takes the library id first and is the
/// request of the [`LibraryApi`] method of the same name; their requests carry no token.
///
/// Files come as the server sends them: in an encrypted library, decrypt a thumbnail
/// ([`calls::get_thumb_raw`]) or a file ([`calls::get_media_file`] without `raw`) with
/// `crypto::v2::decrypt_object` and the keys of its keyring, or, of a media without a
/// `record`, with [`decrypt_media_data`] and the key of the passphrase
/// ([`crate::crypto::derive_key`]).
pub mod calls {
    use serde_json::Value;

    use super::{
        DOWNLOAD_TIMEOUT, MEDIA_TIMEOUT, MediaItem, MediaPage, ProcessedRequest, episode_path,
        image_params, item_path, library_path, media_file_params, media_geo_cell, media_path,
        multipart_file, next_page_key, path_segment, query_params, with_json,
    };
    use crate::call::Call;
    use crate::error::{Error, Result};
    use crate::transport::Method;
    use crate::transport::Request;
    use crate::types::ItemWithRelations;
    use crate::types::backup::RestoreStatus;
    use crate::types::book::{Book, BookForUpdate, BookQuery};
    use crate::types::channel::{Channel, ChannelQuery};
    use crate::types::deleted::{DeletedQuery, RsDeleted};
    use crate::types::element_type::ElementType;
    use crate::types::embedding::{MediaEmbeddingProcessResult, MediaEmbeddingStatus};
    use crate::types::episode::{Episode, EpisodeQuery};
    use crate::types::external_images::ImageType;
    use crate::types::image::ImageRequestOptions;
    use crate::types::library::{
        LibraryEncryptionStatus, LibraryKeyringUpdate, ServerLibraryForRead, ServerLibraryForUpdate,
    };
    use crate::types::library_stats::LibraryStats;
    use crate::types::media::{
        DetectedFaceResult, FaceAssign, FaceEmbedding, FaceUnassign, Media, MediaFileQuery,
        MediaForUpdate, MediaGeoCell, MediaQuery, SqlOrder,
    };
    use crate::types::media_progress::RsMediaProgress;
    use crate::types::media_rating::RsMediaRating;
    use crate::types::movie::{Movie, MovieForUpdate, MovieQuery};
    use crate::types::person::{
        PeopleQuery, Person, PersonForAdd, PersonForUpdate, PersonWithRoles,
    };
    use crate::types::person_follow::{
        PersonFollow, PersonFollowForAdd, PersonFollowMode, PersonQueueIds, PersonQueued,
    };
    use crate::types::plugin_convert_queue::PluginConvertQueueItem;
    use crate::types::request_processing::{MediaReadiness, RsRequestProcessing};
    use crate::types::serie::{Serie, SerieForUpdate, SerieQuery};
    use crate::types::tag::{Tag, TagForAdd, TagForUpdate, TagQuery};
    use crate::types::tagging::{
        MediaTaggingProcessResult, MediaTaggingStatus, ModelTag, ModelTagMove,
        ModelTagsCopyRequest, ModelTagsCopyResult, ModelTagsPage, ModelTagsQuery,
    };
    use crate::types::view_progress::ViewProgressLigh;
    use crate::types::watched::WatchedLight;
    use rs_plugin_common_interfaces::domain::plugin::PagePlugin;
    use rs_plugin_common_interfaces::request::{RsGroupDownload, RsRequest};
    use rs_plugin_common_interfaces::url::RsLink;
    use rs_plugin_common_interfaces::video::{VideoConvertPlugin, VideoConvertRequest};

    /// `GET <path>` of the library with the fields of `query` as parameters, read as
    /// JSON.
    fn list<T: serde::de::DeserializeOwned + 'static>(
        library: &str,
        path: &str,
        query: &impl serde::Serialize,
    ) -> Result<Call<T>> {
        let mut request = Request::get(library_path(library, path));
        request.query = query_params(query)?;
        Ok(Call::json(request))
    }

    /// `GET path` of medias with `query` as JSON in `filter`.
    fn media_filter(library: &str, path: &str, query: &MediaQuery) -> Result<Request> {
        let filter = serde_json::to_string(query)
            .map_err(|e| Error::transport(format!("invalid media query: {e}")))?;
        Ok(Request::get(library_path(library, path)).query("filter", filter))
    }

    /// `POST path` with `date` as a watched date. The server answers with no body.
    fn post_watched(path: String, date: i64) -> Result<Call<()>> {
        Ok(Call::empty(with_json(
            Request::post(path),
            &WatchedLight { date },
        )?))
    }

    /// `POST path` with `progress` as a view progress. The server answers with no body.
    fn post_progress(path: String, progress: u64) -> Result<Call<()>> {
        Ok(Call::empty(with_json(
            Request::post(path),
            &ViewProgressLigh { progress },
        )?))
    }

    /// `POST path` with a request found by a source search: the server downloads it
    /// and answers with the media created.
    fn post_searched_media(path: String, request: &RsRequest) -> Result<Call<Media>> {
        let mut http = with_json(Request::post(path), request)?;
        http.timeout = Some(DOWNLOAD_TIMEOUT);
        Ok(Call::json(http))
    }

    /// [`post_searched_media`] without waiting (`spawn`): the ids of the medias the
    /// server makes.
    pub(super) fn post_searched_media_in_background(
        path: String,
        request: &RsRequest,
    ) -> Result<Call<Vec<String>>> {
        Ok(downloading(with_json(
            Request::post(path).query("spawn", "true"),
            request,
        )?))
    }

    /// The answer of a download in the background: `{"downloading": true, "medias":
    /// [...]}`, the ids of the medias it makes (none from an older server).
    fn downloading(request: Request) -> Call<Vec<String>> {
        #[derive(serde::Deserialize)]
        struct Downloading {
            #[serde(default)]
            medias: Vec<String>,
        }
        Call::json(request).map(|answer: Downloading| Ok(answer.medias))
    }

    /// `DELETE` of a title (`kind`: `series`, `movies` or `books`), the answer read as
    /// the title removed.
    fn remove_title<T: serde::de::DeserializeOwned + 'static>(
        library: &str,
        kind: &str,
        id: &str,
        delete_medias: bool,
    ) -> Call<T> {
        let request = Request::delete(item_path(library, kind, id, ""))
            .query("deleteMedias", delete_medias.to_string());
        Call::json(request)
    }

    /// `GET path` with `options` as its query: the bytes of an image.
    fn image(path: String, options: &ImageRequestOptions) -> Result<Call<Vec<u8>>> {
        let mut request = Request::get(path);
        request.query = image_params(options)?;
        Ok(Call::bytes(request))
    }

    /// `request`, its answer read as text: a share token.
    pub(crate) fn share_token(request: Request) -> Call<String> {
        let path = request.path.clone();
        Call::new(request, move |result| {
            String::from_utf8(result?.body)
                .map_err(|e| Error::malformed(format!("share token: {e}"), Some(&path)))
        })
    }

    /// [`super::LibraryApi::get_medias`].
    pub fn get_medias(library: &str, query: &MediaQuery) -> Result<Call<Vec<MediaItem>>> {
        Ok(Call::json(media_filter(library, "/medias", query)?))
    }

    /// [`super::LibraryApi::get_medias_page`].
    pub fn get_medias_page(library: &str, query: &MediaQuery) -> Result<Call<MediaPage>> {
        let limit = query.limit;
        let sort = query.sort.clone();
        Ok(get_medias(library, query)?.map(move |medias| {
            let full = limit.is_some_and(|limit| medias.len() >= limit && limit > 0);
            let next_page_key = if full {
                medias
                    .last()
                    .and_then(|last| next_page_key(&sort, &last.item))
            } else {
                None
            };
            Ok(MediaPage {
                medias,
                next_page_key,
            })
        }))
    }

    /// [`super::LibraryApi::get_thumb_raw`]: encrypted in an encrypted library.
    pub fn get_thumb_raw(library: &str, media_id: &str) -> Call<Vec<u8>> {
        let path = format!("{}/image", media_path(library, media_id));
        Call::bytes(Request::get(path).query("size", "thumb"))
    }

    /// [`super::LibraryApi::media_exists`]: `{"exist": bool, "media": Media?}`.
    pub fn media_exists(library: &str, hash: &str) -> Call<Option<Media>> {
        #[derive(serde::Deserialize)]
        struct Exist {
            #[serde(default)]
            media: Option<Media>,
        }
        let request = Request::get(library_path(library, "/medias/exist")).query("hash", hash);
        Call::json(request).map(|answer: Exist| Ok(answer.media))
    }

    /// The file of a media as the server sends it: [`super::LibraryApi::get_media`]
    /// without the decryption.
    pub fn get_media_file(library: &str, media_id: &str, query: &MediaFileQuery) -> Call<Vec<u8>> {
        let mut request = Request::get(media_path(library, media_id));
        request.query = media_file_params(query);
        request.timeout = Some(MEDIA_TIMEOUT);
        Call::bytes(request)
    }

    /// [`super::LibraryApi::get_media_metadata`].
    pub fn get_media_metadata(library: &str, media_id: &str) -> Call<Option<MediaItem>> {
        let path = format!("{}/metadata", media_path(library, media_id));
        Call::json(Request::get(path))
    }

    /// [`super::LibraryApi::media_readiness`]: a 409 with a readiness (a read's answer)
    /// is read as the same answer.
    pub fn media_readiness(library: &str, media_id: &str) -> Call<MediaReadiness> {
        let path = format!("{}/readiness", media_path(library, media_id));
        let call: Call<MediaReadiness> = Call::json(Request::get(path));
        let (request, read) = call.into_parts();
        Call::new(request, move |result| match read(result) {
            Err(Error::NotReady(readiness)) => Ok(*readiness),
            other => other,
        })
    }

    /// [`super::LibraryApi::get_media_by_hash`].
    pub fn get_media_by_hash(library: &str, hash: &str) -> Call<Option<MediaItem>> {
        #[derive(serde::Deserialize)]
        struct Exist {
            media: Option<MediaItem>,
        }
        let request = Request::get(library_path(library, "/medias/exist")).query("hash", hash);
        Call::json(request).map(|exist: Exist| Ok(exist.media))
    }

    /// [`super::LibraryApi::update_media`].
    pub fn update_media(
        library: &str,
        media_id: &str,
        update: &MediaForUpdate,
    ) -> Result<Call<Media>> {
        let request = Request::patch(media_path(library, media_id));
        Ok(Call::json(with_json(request, update)?))
    }

    /// [`super::LibraryApi::update_medias`].
    pub fn update_medias(
        library: &str,
        media_ids: &[String],
        update: &MediaForUpdate,
    ) -> Result<Call<Vec<Media>>> {
        let update = serde_json::to_value(update)
            .map_err(|e| Error::transport(format!("invalid request body: {e}")))?;
        let request = Request::patch(library_path(library, "/medias"))
            .json(serde_json::json!({ "ids": media_ids, "update": update }));
        Ok(Call::json(request))
    }

    /// [`super::LibraryApi::set_media_progress`].
    pub fn set_media_progress(
        library: &str,
        media_id: &str,
        progress: u64,
    ) -> Call<RsMediaProgress> {
        let request = Request::patch(format!("{}/progress", media_path(library, media_id)))
            .json(serde_json::json!({ "progress": progress }));
        Call::json(request)
    }

    /// [`super::LibraryApi::get_media_faces`].
    pub fn get_media_faces(library: &str, media_id: &str) -> Call<Vec<FaceEmbedding>> {
        Call::json(Request::get(format!(
            "{}/faces",
            media_path(library, media_id)
        )))
    }

    /// [`super::LibraryApi::detect_media_faces`]. A video can take minutes.
    pub fn detect_media_faces(library: &str, media_id: &str) -> Call<Vec<DetectedFaceResult>> {
        let mut request = Request::post(format!("{}/faces", media_path(library, media_id)));
        request.timeout = Some(MEDIA_TIMEOUT);
        Call::json(request)
    }

    /// [`super::LibraryApi::assign_faces`]. The server's answer (counts) is not read.
    pub fn assign_faces(library: &str, face_ids: &[String], person_id: &str) -> Result<Call<()>> {
        let body = FaceAssign {
            face_ids: face_ids.to_vec(),
            person_id: person_id.to_owned(),
        };
        let path = library_path(library, "/people/faces/assign");
        Ok(Call::empty(with_json(Request::post(path), &body)?))
    }

    /// [`super::LibraryApi::unassign_faces`]. The server's answer (a count) is not read.
    pub fn unassign_faces(library: &str, face_ids: &[String]) -> Result<Call<()>> {
        let body = FaceUnassign {
            face_ids: face_ids.to_vec(),
        };
        let path = library_path(library, "/people/faces/unassign");
        Ok(Call::empty(with_json(Request::post(path), &body)?))
    }

    /// [`super::LibraryApi::get_face_image`].
    pub fn get_face_image(library: &str, face_id: &str) -> Call<Vec<u8>> {
        let rest = format!("/people/faces/{}/image", path_segment(face_id));
        Call::bytes(Request::get(library_path(library, &rest)))
    }

    /// [`super::LibraryApi::get_person_faces`].
    pub fn get_person_faces(library: &str, person_id: &str) -> Call<Vec<FaceEmbedding>> {
        Call::json(Request::get(item_path(
            library, "people", person_id, "/faces",
        )))
    }

    /// [`super::LibraryApi::delete_face`]. The server's answer (a status) is not read.
    pub fn delete_face(library: &str, face_id: &str) -> Call<()> {
        let rest = format!("/people/faces/{}", path_segment(face_id));
        Call::empty(Request::delete(library_path(library, &rest)))
    }

    /// [`super::LibraryApi::predict_media_tags`]: with `tag=true`, the server adds the
    /// tags it finds. Its answer (the predictions, a type of its own) is not read. A
    /// video can take minutes.
    pub fn predict_media_tags(library: &str, media_id: &str) -> Call<()> {
        let path = format!("{}/predict", media_path(library, media_id));
        let mut request = Request::get(path).query("tag", "true");
        request.timeout = Some(MEDIA_TIMEOUT);
        Call::empty(request)
    }

    /// [`super::LibraryApi::refresh_media`]. A media the server does not have is
    /// [`Error::NotFound`].
    pub fn refresh_media(library: &str, media_id: &str) -> Call<MediaItem> {
        let path = format!("{}/metadata/refresh", media_path(library, media_id));
        let mut request = Request::get(path.clone());
        request.timeout = Some(MEDIA_TIMEOUT);
        Call::json(request).map(move |media: Option<MediaItem>| {
            media.ok_or_else(|| Error::from_status(404, Some(&path), b""))
        })
    }

    /// [`super::LibraryApi::convert_media`]. The server answers the request back; it
    /// is not read.
    pub fn convert_media(
        library: &str,
        media_id: &str,
        request: &VideoConvertRequest,
        plugin_id: Option<&str>,
    ) -> Result<Call<()>> {
        let mut path = format!("{}/convert", media_path(library, media_id));
        if let Some(plugin) = plugin_id {
            path = format!("{path}/plugin/{}", path_segment(plugin));
        }
        Ok(Call::empty(with_json(Request::post(path), request)?))
    }

    /// [`super::LibraryApi::video_convert_jobs`].
    pub fn video_convert_jobs(library: &str) -> Call<Vec<PluginConvertQueueItem>> {
        Call::json(Request::get(library_path(
            library,
            "/plugins/videoconvert/jobs",
        )))
    }

    /// [`super::LibraryApi::cancel_convert`]. Its answer is not read.
    pub fn cancel_convert(library: &str, id: &str) -> Call<()> {
        let rest = format!("/medias/convert/{}", path_segment(id));
        Call::empty(Request::delete(library_path(library, &rest)))
    }

    /// [`super::LibraryApi::update`].
    pub fn update_library(
        library: &str,
        update: &ServerLibraryForUpdate,
    ) -> Result<Call<ServerLibraryForRead>> {
        Ok(Call::json(with_json(
            Request::patch(library_path(library, "")),
            update,
        )?))
    }

    /// [`super::LibraryApi::set_keyring`].
    pub fn set_keyring(library: &str, keyring: &str) -> Result<Call<ServerLibraryForRead>> {
        let update = LibraryKeyringUpdate {
            keyring: keyring.to_owned(),
        };
        let request = Request::put(library_path(library, "/keyring"));
        Ok(Call::json(with_json(request, &update)?))
    }

    /// [`super::LibraryApi::remove`]. Its answer is not read.
    pub fn remove_library(library: &str, delete_media: bool) -> Call<()> {
        let request = Request::delete(library_path(library, ""))
            .query("deleteMediaContent", delete_media.to_string());
        Call::empty(request)
    }

    /// [`super::LibraryApi::encryption`].
    pub fn library_encryption(library: &str) -> Call<LibraryEncryptionStatus> {
        Call::json(Request::get(library_path(library, "/encryption")))
    }

    /// [`super::LibraryApi::protect`].
    pub fn protect_library(library: &str) -> Call<LibraryEncryptionStatus> {
        Call::json(Request::new(
            Method::Put,
            library_path(library, "/encryption"),
        ))
    }

    /// [`super::LibraryApi::stop_protecting`].
    pub fn stop_protecting_library(library: &str) -> Call<LibraryEncryptionStatus> {
        Call::json(Request::delete(library_path(library, "/encryption")))
    }

    /// [`super::LibraryApi::recovery_key`].
    pub fn library_recovery_key(library: &str) -> Call<String> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Key {
            recovery_key: String,
        }
        let request = Request::get(library_path(library, "/encryption/key"));
        Call::json(request).map(|key: Key| Ok(key.recovery_key))
    }

    /// [`super::LibraryApi::restore`].
    pub fn restore_library(library: &str) -> Call<RestoreStatus> {
        Call::json(Request::post(library_path(library, "/restore")))
    }

    /// [`super::LibraryApi::stop_restore`]. Its answer is not read.
    pub fn stop_library_restore(library: &str) -> Call<()> {
        Call::empty(Request::delete(library_path(library, "/restore")))
    }

    /// [`super::LibraryApi::refresh`]. Its answer is not read.
    pub fn refresh_library(library: &str) -> Call<()> {
        Call::empty(Request::get(library_path(library, "/refresh")))
    }

    /// [`super::LibraryApi::clean`].
    pub fn clean_library(library: &str) -> Call<Vec<(String, u64)>> {
        Call::json(Request::get(library_path(library, "/clean")))
    }

    /// [`super::LibraryApi::scan_faces`]. Its answer is not read.
    pub fn scan_library_faces(library: &str) -> Call<()> {
        let request = Request::post(library_path(library, "/people/tasks/face-recognition"))
            .json(serde_json::json!({}));
        Call::empty(request)
    }

    /// [`super::LibraryApi::stats`].
    pub fn library_stats(library: &str) -> Call<LibraryStats> {
        Call::json(Request::get(library_path(library, "/stats")))
    }

    /// [`super::LibraryApi::embeddings`].
    pub fn embeddings_status(library: &str) -> Call<MediaEmbeddingStatus> {
        Call::json(Request::get(library_path(
            library,
            "/medias/embeddings/status",
        )))
    }

    /// [`super::LibraryApi::process_embeddings`].
    pub fn process_embeddings(
        library: &str,
        retry_failed: bool,
    ) -> Call<MediaEmbeddingProcessResult> {
        let mut request = Request::post(library_path(library, "/medias/embeddings/process"));
        if retry_failed {
            request = request.query("retryFailed", "true");
        }
        Call::json(request)
    }

    /// [`super::LibraryApi::set_embeddings_paused`].
    pub fn set_embeddings_paused(library: &str, paused: bool) -> Call<MediaEmbeddingStatus> {
        let action = if paused { "pause" } else { "resume" };
        let rest = format!("/medias/embeddings/{action}");
        Call::json(Request::post(library_path(library, &rest)))
    }

    /// [`super::LibraryApi::tagging`].
    pub fn tagging_status(library: &str) -> Call<MediaTaggingStatus> {
        Call::json(Request::get(library_path(
            library,
            "/medias/tagging/status",
        )))
    }

    /// [`super::LibraryApi::process_tagging`].
    pub fn process_tagging(library: &str, retry_failed: bool) -> Call<MediaTaggingProcessResult> {
        let mut request = Request::post(library_path(library, "/medias/tagging/process"));
        if retry_failed {
            request = request.query("retryFailed", "true");
        }
        Call::json(request)
    }

    fn tagging_model(library: &str, plugin: &str, rest: &str) -> String {
        let rest = format!("/medias/tagging/models/{}/{rest}", path_segment(plugin));
        library_path(library, &rest)
    }

    /// [`super::LibraryApi::clear_tagging_start`].
    pub fn clear_tagging_start(library: &str, plugin: &str) -> Call<MediaTaggingStatus> {
        Call::json(Request::delete(tagging_model(library, plugin, "start")))
    }

    /// [`super::LibraryApi::retag`].
    pub fn retag(library: &str, plugin: &str, all: bool) -> Call<MediaTaggingStatus> {
        let mut request = Request::post(tagging_model(library, plugin, "retag"));
        if all {
            request = request.query("all", "true");
        }
        Call::json(request)
    }

    /// [`super::LibraryApi::remove_model_tags`]: the server cleans the whole library
    /// before it answers, which can take minutes.
    pub fn remove_model_tags(library: &str, plugin: &str) -> Call<MediaTaggingStatus> {
        let mut request = Request::delete(tagging_model(library, plugin, "tags"));
        request.timeout = Some(MEDIA_TIMEOUT);
        Call::json(request)
    }

    /// [`super::LibraryApi::model_tags`].
    pub fn model_tags(
        library: &str,
        plugin: &str,
        query: &ModelTagsQuery,
    ) -> Result<Call<ModelTagsPage>> {
        let mut request = Request::get(tagging_model(library, plugin, "tags"));
        request.query = query_params(query)?;
        Ok(Call::json(request))
    }

    /// [`super::LibraryApi::move_model_tag`]: the model's id is one path segment (its
    /// `:` encoded). A merge moves the tag's medias, which can take a while.
    pub fn move_model_tag(
        library: &str,
        plugin: &str,
        model_tag: &str,
        tag: &str,
    ) -> Result<Call<ModelTag>> {
        let rest = format!("tags/{}", path_segment(model_tag));
        let mut request = Request::put(tagging_model(library, plugin, &rest));
        request.timeout = Some(MEDIA_TIMEOUT);
        let body = ModelTagMove {
            tag: tag.to_owned(),
        };
        Ok(Call::json(with_json(request, &body)?))
    }

    /// [`super::LibraryApi::copy_model_tags`]: applied, it merges tags, which can
    /// take a while on a large library.
    pub fn copy_model_tags(
        library: &str,
        plugin: &str,
        from: &str,
        dry_run: bool,
    ) -> Result<Call<ModelTagsCopyResult>> {
        let mut request = Request::post(tagging_model(library, plugin, "tags/copy"));
        request.timeout = Some(MEDIA_TIMEOUT);
        let body = ModelTagsCopyRequest {
            from: from.to_owned(),
            dry_run,
        };
        Ok(Call::json(with_json(request, &body)?))
    }

    /// [`super::LibraryApi::video_convert_plugins`].
    pub fn video_convert_plugins(library: &str) -> Call<Vec<VideoConvertPlugin>> {
        Call::json(Request::get(library_path(library, "/plugins/videoconvert")))
    }

    /// [`super::LibraryApi::page_plugins`].
    pub fn page_plugins(library: &str) -> Call<Vec<PagePlugin>> {
        Call::json(Request::get(library_path(library, "/plugins/pages")))
    }

    /// [`super::LibraryApi::remove_video_convert_job`]. Its answer is not read.
    pub fn remove_video_convert_job(library: &str, id: &str) -> Call<()> {
        let rest = format!("/plugins/videoconvert/jobs/{}", path_segment(id));
        Call::empty(Request::delete(library_path(library, &rest)))
    }

    /// [`super::LibraryApi::watermarks`].
    pub fn watermarks(library: &str) -> Call<Vec<String>> {
        Call::json(Request::get(library_path(library, "/watermarks")))
    }

    /// [`super::LibraryApi::get_watermark`].
    pub fn get_watermark(library: &str, name: &str) -> Call<Vec<u8>> {
        let rest = format!("/watermarks/{}", path_segment(name));
        Call::bytes(Request::get(library_path(library, &rest)))
    }

    /// The upload of [`super::LibraryApi::update_media_image`], `image` sent as it is
    /// given: in an encrypted library, encrypted by the caller
    /// ([`super::LibraryApi::encrypt_thumb`]).
    pub fn update_media_image(library: &str, media_id: &str, image: &[u8]) -> Call<()> {
        let mut request = Request::post(format!("{}/image", media_path(library, media_id)));
        request.body = Some(multipart_file(image));
        Call::empty(request)
    }

    /// [`super::LibraryApi::remove_medias`].
    pub fn remove_medias(library: &str, media_ids: &[String]) -> Call<Vec<Media>> {
        let request = Request::delete(library_path(library, "/medias"))
            .json(serde_json::json!({ "ids": media_ids }));
        Call::json(request)
    }

    /// [`super::LibraryApi::download_medias`].
    pub fn download_medias(library: &str, download: &RsGroupDownload) -> Result<Call<Vec<Media>>> {
        let path = library_path(library, "/medias/download");
        let mut request = with_json(Request::post(path.clone()), download)?;
        request.timeout = Some(DOWNLOAD_TIMEOUT);
        Ok(Call::json(request).map(move |answer: Value| {
            if answer.get("needFileSelection").is_some() {
                return Err(Error::malformed(
                    "the server needs a file selection: set selected_file on the request",
                    Some(&path),
                ));
            }
            serde_json::from_value(answer)
                .map_err(|e| Error::malformed(format!("unexpected answer: {e}"), Some(&path)))
        }))
    }

    /// [`super::LibraryApi::download_medias_in_background`].
    pub fn download_medias_in_background(
        library: &str,
        download: &RsGroupDownload,
    ) -> Result<Call<Vec<String>>> {
        let request =
            Request::post(library_path(library, "/medias/download")).query("spawn", "true");
        Ok(downloading(with_json(request, download)?))
    }

    /// [`super::LibraryApi::count_medias`].
    pub fn count_medias(library: &str, query: &MediaQuery) -> Result<Call<u64>> {
        #[derive(serde::Deserialize)]
        struct Count {
            count: u64,
        }
        let request = media_filter(library, "/medias/count", query)?;
        Ok(Call::json(request).map(|count: Count| Ok(count.count)))
    }

    /// [`super::LibraryApi::get_medias_geo`].
    pub fn get_medias_geo(
        library: &str,
        query: &MediaQuery,
        cell: f64,
    ) -> Result<Call<Vec<MediaGeoCell>>> {
        let cell = media_geo_cell(cell)?;
        if query.gps_square.iter().any(|value| !value.is_finite()) {
            return Err(Error::transport(format!(
                "invalid map area {:?}",
                query.gps_square
            )));
        }
        let request = media_filter(library, "/medias/geo", query)?.query("cell", cell.to_string());
        Ok(Call::json(request))
    }

    /// [`super::LibraryApi::get_tags`].
    pub fn get_tags(library: &str, query: &TagQuery) -> Result<Call<Vec<Tag>>> {
        list(library, "/tags", query)
    }

    /// [`super::LibraryApi::get_tag`].
    pub fn get_tag(library: &str, tag_id: &str) -> Call<Option<Tag>> {
        Call::json(Request::get(item_path(library, "tags", tag_id, "")))
    }

    /// [`super::LibraryApi::create_tag`].
    pub fn create_tag(library: &str, tag: &TagForAdd) -> Result<Call<Tag>> {
        Ok(Call::json(with_json(
            Request::post(library_path(library, "/tags")),
            tag,
        )?))
    }

    /// [`super::LibraryApi::update_tag`].
    pub fn update_tag(library: &str, tag_id: &str, update: &TagForUpdate) -> Result<Call<Tag>> {
        let request = Request::patch(item_path(library, "tags", tag_id, ""));
        Ok(Call::json(with_json(request, update)?))
    }

    /// [`super::LibraryApi::merge_tag`].
    pub fn merge_tag(library: &str, tag_id: &str, into: &str) -> Call<Tag> {
        let request = Request::patch(item_path(library, "tags", tag_id, "/merge"))
            .json(serde_json::json!({ "into": into }));
        Call::json(request)
    }

    /// [`super::LibraryApi::remove_tag`].
    pub fn remove_tag(library: &str, tag_id: &str) -> Call<Tag> {
        Call::json(Request::delete(item_path(library, "tags", tag_id, "")))
    }

    /// [`super::LibraryApi::get_people`].
    pub fn get_people(library: &str, query: &PeopleQuery) -> Result<Call<Vec<Person>>> {
        list(library, "/people", query)
    }

    /// [`super::LibraryApi::get_person`].
    pub fn get_person(library: &str, person_id: &str) -> Call<Option<Person>> {
        Call::json(Request::get(item_path(library, "people", person_id, "")))
    }

    /// [`super::LibraryApi::create_person`].
    pub fn create_person(library: &str, person: &PersonForAdd) -> Result<Call<Person>> {
        Ok(Call::json(with_json(
            Request::post(library_path(library, "/people")),
            person,
        )?))
    }

    /// [`super::LibraryApi::update_person`].
    pub fn update_person(
        library: &str,
        person_id: &str,
        update: &PersonForUpdate,
    ) -> Result<Call<Person>> {
        let request = Request::patch(item_path(library, "people", person_id, ""));
        Ok(Call::json(with_json(request, update)?))
    }

    /// [`super::LibraryApi::get_person_image`].
    pub fn get_person_image(
        library: &str,
        person_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Call<Vec<u8>>> {
        image(item_path(library, "people", person_id, "/image"), options)
    }

    /// [`super::LibraryApi::update_person_image`].
    pub fn update_person_image(library: &str, person_id: &str, image: &[u8]) -> Call<()> {
        let mut request = Request::post(item_path(library, "people", person_id, "/image"));
        request.body = Some(multipart_file(image));
        Call::empty(request)
    }

    /// [`super::LibraryApi::remove_person`].
    pub fn remove_person(library: &str, person_id: &str) -> Call<Person> {
        Call::json(Request::delete(item_path(library, "people", person_id, "")))
    }

    /// [`super::LibraryApi::merge_people`].
    pub fn merge_people(library: &str, source: &str, target: &str) -> Call<u64> {
        #[derive(serde::Deserialize)]
        struct Merged {
            faces_transferred: u64,
        }
        let request = Request::post(library_path(library, "/people/merge"))
            .json(serde_json::json!({ "sourcePersonId": source, "targetPersonId": target }));
        Call::json(request).map(|merged: Merged| Ok(merged.faces_transferred))
    }

    /// [`super::LibraryApi::get_movie_people`].
    pub fn get_movie_people(library: &str, movie_id: &str) -> Call<Vec<PersonWithRoles>> {
        Call::json(Request::get(item_path(
            library, "movies", movie_id, "/people",
        )))
    }

    /// [`super::LibraryApi::get_serie_people`].
    pub fn get_serie_people(library: &str, serie_id: &str) -> Call<Vec<PersonWithRoles>> {
        Call::json(Request::get(item_path(
            library, "series", serie_id, "/people",
        )))
    }

    /// [`super::LibraryApi::get_book_people`].
    pub fn get_book_people(library: &str, book_id: &str) -> Call<Vec<PersonWithRoles>> {
        Call::json(Request::get(item_path(
            library, "books", book_id, "/people",
        )))
    }

    /// [`super::LibraryApi::get_series`].
    pub fn get_series(
        library: &str,
        query: &SerieQuery,
    ) -> Result<Call<Vec<ItemWithRelations<Serie>>>> {
        list(library, "/series", query)
    }

    /// [`super::LibraryApi::create_serie`].
    pub fn create_serie(
        library: &str,
        serie: &ItemWithRelations<Serie>,
    ) -> Result<Call<ItemWithRelations<Serie>>> {
        Ok(Call::json(with_json(
            Request::post(library_path(library, "/series")),
            serie,
        )?))
    }

    /// [`super::LibraryApi::update_serie`].
    pub fn update_serie(
        library: &str,
        serie_id: &str,
        update: &SerieForUpdate,
    ) -> Result<Call<ItemWithRelations<Serie>>> {
        let request = Request::patch(item_path(library, "series", serie_id, ""));
        Ok(Call::json(with_json(request, update)?))
    }

    /// [`super::LibraryApi::get_serie_image`].
    pub fn get_serie_image(
        library: &str,
        serie_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Call<Vec<u8>>> {
        image(item_path(library, "series", serie_id, "/image"), options)
    }

    /// [`super::LibraryApi::update_serie_image`].
    pub fn update_serie_image(
        library: &str,
        serie_id: &str,
        kind: ImageType,
        image: &[u8],
    ) -> Result<Call<()>> {
        let kind = match serde_json::to_value(&kind) {
            Ok(Value::String(kind)) => kind,
            _ => return Err(Error::transport("an image upload takes no custom type")),
        };
        let mut request =
            Request::post(item_path(library, "series", serie_id, "/image")).query("type", kind);
        request.body = Some(multipart_file(image));
        Ok(Call::empty(request))
    }

    /// [`super::LibraryApi::get_episode_image`].
    pub fn get_episode_image(
        library: &str,
        serie_id: &str,
        season: u32,
        number: u32,
        options: &ImageRequestOptions,
    ) -> Result<Call<Vec<u8>>> {
        let path = episode_path(library, serie_id, season, number, "/image");
        image(path, options)
    }

    /// [`super::LibraryApi::remove_serie`].
    pub fn remove_serie(library: &str, serie_id: &str, delete_medias: bool) -> Call<Serie> {
        remove_title(library, "series", serie_id, delete_medias)
    }

    /// [`super::LibraryApi::set_episode_watched`].
    pub fn set_episode_watched(
        library: &str,
        serie_id: &str,
        season: u32,
        number: u32,
        date: i64,
    ) -> Result<Call<()>> {
        let path = episode_path(library, serie_id, season, number, "/watched");
        post_watched(path, date)
    }

    /// [`super::LibraryApi::set_episode_progress`].
    pub fn set_episode_progress(
        library: &str,
        serie_id: &str,
        season: u32,
        number: u32,
        progress: u64,
    ) -> Result<Call<()>> {
        let path = episode_path(library, serie_id, season, number, "/progress");
        post_progress(path, progress)
    }

    /// [`super::LibraryApi::add_searched_episode_media`].
    pub fn add_searched_episode_media(
        library: &str,
        serie_id: &str,
        season: u32,
        number: u32,
        request: &RsRequest,
    ) -> Result<Call<Media>> {
        let path = episode_path(library, serie_id, season, number, "/search");
        post_searched_media(path, request)
    }

    /// [`super::LibraryApi::get_movies`].
    pub fn get_movies(
        library: &str,
        query: &MovieQuery,
    ) -> Result<Call<Vec<ItemWithRelations<Movie>>>> {
        list(library, "/movies", query)
    }

    /// [`super::LibraryApi::create_movie`].
    pub fn create_movie(
        library: &str,
        movie: &ItemWithRelations<Movie>,
    ) -> Result<Call<ItemWithRelations<Movie>>> {
        Ok(Call::json(with_json(
            Request::post(library_path(library, "/movies")),
            movie,
        )?))
    }

    /// [`super::LibraryApi::update_movie`].
    pub fn update_movie(
        library: &str,
        movie_id: &str,
        update: &MovieForUpdate,
    ) -> Result<Call<ItemWithRelations<Movie>>> {
        let request = Request::patch(item_path(library, "movies", movie_id, ""));
        Ok(Call::json(with_json(request, update)?))
    }

    /// [`super::LibraryApi::get_movie_image`].
    pub fn get_movie_image(
        library: &str,
        movie_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Call<Vec<u8>>> {
        image(item_path(library, "movies", movie_id, "/image"), options)
    }

    /// [`super::LibraryApi::remove_movie`].
    pub fn remove_movie(library: &str, movie_id: &str, delete_medias: bool) -> Call<Movie> {
        remove_title(library, "movies", movie_id, delete_medias)
    }

    /// [`super::LibraryApi::set_movie_watched`].
    pub fn set_movie_watched(library: &str, movie_id: &str, date: i64) -> Result<Call<()>> {
        post_watched(item_path(library, "movies", movie_id, "/watched"), date)
    }

    /// [`super::LibraryApi::set_movie_progress`].
    pub fn set_movie_progress(library: &str, movie_id: &str, progress: u64) -> Result<Call<()>> {
        post_progress(
            item_path(library, "movies", movie_id, "/progress"),
            progress,
        )
    }

    /// [`super::LibraryApi::add_searched_movie_media`].
    pub fn add_searched_movie_media(
        library: &str,
        movie_id: &str,
        request: &RsRequest,
    ) -> Result<Call<Media>> {
        post_searched_media(item_path(library, "movies", movie_id, "/search"), request)
    }

    /// [`super::LibraryApi::add_searched_person_media`].
    pub fn add_searched_person_media(
        library: &str,
        person_id: &str,
        request: &RsRequest,
    ) -> Result<Call<Media>> {
        post_searched_media(item_path(library, "people", person_id, "/search"), request)
    }

    /// [`super::LibraryApi::get_person_follows`].
    pub fn get_person_follows(library: &str, person_id: &str) -> Call<Vec<PersonFollow>> {
        Call::json(Request::get(item_path(
            library, "people", person_id, "/follows",
        )))
    }

    /// [`super::LibraryApi::follow_person`].
    pub fn follow_person(
        library: &str,
        person_id: &str,
        plugin: &str,
        mode: PersonFollowMode,
    ) -> Result<Call<PersonFollow>> {
        let body = PersonFollowForAdd {
            plugin: plugin.to_owned(),
            mode,
        };
        let path = item_path(library, "people", person_id, "/follows");
        Ok(Call::json(with_json(Request::post(path), &body)?))
    }

    /// [`super::LibraryApi::get_person_queue`].
    pub fn get_person_queue(library: &str) -> Call<Vec<PersonQueued>> {
        Call::json(Request::get(library_path(library, "/people/queue")))
    }

    /// [`super::LibraryApi::import_person_queued`] (`action` `import`) and
    /// [`super::LibraryApi::dismiss_person_queued`] (`dismiss`).
    pub fn person_queue(
        library: &str,
        action: &str,
        ids: &[String],
    ) -> Result<Call<Vec<PersonQueued>>> {
        let body = PersonQueueIds { ids: ids.to_vec() };
        let path = library_path(library, &format!("/people/queue/{action}"));
        Ok(Call::json(with_json(Request::post(path), &body)?))
    }

    /// [`super::LibraryApi::unfollow_person`].
    pub fn unfollow_person(library: &str, person_id: &str, follow_id: &str) -> Call<PersonFollow> {
        let tail = format!("/follows/{}", path_segment(follow_id));
        Call::json(Request::delete(item_path(
            library, "people", person_id, &tail,
        )))
    }

    /// [`super::LibraryApi::get_episodes`].
    pub fn get_episodes(library: &str, query: &EpisodeQuery) -> Result<Call<Vec<Episode>>> {
        list(library, "/series/episodes", query)
    }

    /// [`super::LibraryApi::get_books`].
    pub fn get_books(
        library: &str,
        query: &BookQuery,
    ) -> Result<Call<Vec<ItemWithRelations<Book>>>> {
        list(library, "/books", query)
    }

    /// [`super::LibraryApi::get_book`].
    pub fn get_book(library: &str, book_id: &str) -> Call<ItemWithRelations<Book>> {
        Call::json(Request::get(item_path(library, "books", book_id, "")))
    }

    /// [`super::LibraryApi::create_book`].
    pub fn create_book(
        library: &str,
        book: &ItemWithRelations<Book>,
        upsert_tags: bool,
        upsert_people: bool,
        upsert_serie: bool,
    ) -> Result<Call<ItemWithRelations<Book>>> {
        let mut request = with_json(Request::post(library_path(library, "/books")), book)?;
        let options = [
            ("upsertTags", upsert_tags),
            ("upsertPeople", upsert_people),
            ("upsertSerie", upsert_serie),
        ];
        for (name, _) in options.iter().filter(|(_, set)| *set) {
            request = request.query(*name, "true");
        }
        Ok(Call::json(request))
    }

    /// [`super::LibraryApi::update_book`].
    pub fn update_book(
        library: &str,
        book_id: &str,
        update: &BookForUpdate,
    ) -> Result<Call<ItemWithRelations<Book>>> {
        let request = Request::patch(item_path(library, "books", book_id, ""));
        Ok(Call::json(with_json(request, update)?))
    }

    /// [`super::LibraryApi::get_book_image`].
    pub fn get_book_image(
        library: &str,
        book_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Call<Vec<u8>>> {
        image(item_path(library, "books", book_id, "/image"), options)
    }

    /// [`super::LibraryApi::remove_book`].
    pub fn remove_book(library: &str, book_id: &str, delete_medias: bool) -> Call<Book> {
        remove_title(library, "books", book_id, delete_medias)
    }

    /// [`super::LibraryApi::set_book_watched`].
    pub fn set_book_watched(library: &str, book_id: &str, date: i64) -> Result<Call<()>> {
        post_watched(item_path(library, "books", book_id, "/watched"), date)
    }

    /// [`super::LibraryApi::update_book_poster`].
    pub fn update_book_poster(library: &str, book_id: &str, image: &[u8]) -> Call<()> {
        let mut request = Request::post(item_path(library, "books", book_id, "/image"));
        request.body = Some(multipart_file(image));
        Call::empty(request)
    }

    /// [`super::LibraryApi::get_channels`].
    pub fn get_channels(library: &str, query: &ChannelQuery) -> Result<Call<Vec<Channel>>> {
        list(library, "/channels", query)
    }

    /// [`super::LibraryApi::get_channel`].
    pub fn get_channel(library: &str, channel_id: &str) -> Call<Channel> {
        Call::json(Request::get(item_path(library, "channels", channel_id, "")))
    }

    /// [`super::LibraryApi::get_channel_image`].
    pub fn get_channel_image(
        library: &str,
        channel_id: &str,
        options: &ImageRequestOptions,
    ) -> Result<Call<Vec<u8>>> {
        image(
            item_path(library, "channels", channel_id, "/image"),
            options,
        )
    }

    /// [`super::LibraryApi::add_tag_to_channel`].
    pub fn add_tag_to_channel(library: &str, channel_id: &str, tag_id: &str) -> Call<()> {
        let request = Request::post(item_path(library, "channels", channel_id, "/tags"))
            .json(serde_json::json!({ "tagId": tag_id }));
        Call::empty(request)
    }

    /// [`super::LibraryApi::remove_tag_from_channel`].
    pub fn remove_tag_from_channel(library: &str, channel_id: &str, tag_id: &str) -> Call<()> {
        let rest = format!("/tags/{}", path_segment(tag_id));
        Call::empty(Request::delete(item_path(
            library, "channels", channel_id, &rest,
        )))
    }

    /// [`super::LibraryApi::stop_channel_hls`].
    pub fn stop_channel_hls(library: &str, channel_id: &str) -> Call<()> {
        Call::empty(Request::delete(item_path(
            library, "channels", channel_id, "/hls",
        )))
    }

    /// [`super::LibraryApi::expand_link`]: the server answers the URL as a JSON text.
    pub fn expand_link(library: &str, link: &RsLink) -> Result<Call<String>> {
        let path = library_path(library, "/plugins/url/expand");
        Ok(Call::json(with_json(Request::post(path), link)?))
    }

    /// [`super::LibraryApi::parse_url`].
    pub fn parse_url(library: &str, url: &str) -> Call<RsLink> {
        Call::json(Request::get(library_path(library, "/plugins/url/parse")).query("url", url))
    }

    /// [`super::LibraryApi::process_request_answer`]: `{"stream": true}` is a source
    /// only the server can read, anything else the request processed.
    pub fn process_request(library: &str, request: &RsRequest) -> Result<Call<ProcessedRequest>> {
        let path = library_path(library, "/plugins/requests/process");
        let call: Call<Value> = Call::json(with_json(Request::post(path.clone()), request)?);
        Ok(call.map(move |answer| {
            if answer.get("stream") == Some(&Value::Bool(true)) {
                return Ok(ProcessedRequest::ServerOnly);
            }
            serde_json::from_value(answer)
                .map(|request| ProcessedRequest::Request(Box::new(request)))
                .map_err(|e| Error::malformed(format!("unexpected answer: {e}"), Some(&path)))
        }))
    }

    /// [`super::LibraryApi::request_share_stream_url`]: the share token of a request.
    pub fn request_share_token(library: &str, request: &RsRequest) -> Result<Call<String>> {
        let path = library_path(library, "/plugins/requests/sharetoken");
        Ok(share_token(with_json(Request::post(path), request)?))
    }

    /// [`super::LibraryApi::process_request_bytes`].
    pub fn process_request_bytes(library: &str, request: &RsRequest) -> Result<Call<Vec<u8>>> {
        let path = library_path(library, "/plugins/requests/process/stream");
        let mut http = with_json(Request::post(path), request)?;
        http.timeout = Some(MEDIA_TIMEOUT);
        Ok(Call::bytes(http))
    }

    /// [`super::LibraryApi::add_request`].
    pub fn add_request(
        library: &str,
        request: &RsRequest,
        media_ref: Option<&str>,
    ) -> Call<RsRequestProcessing> {
        let body = serde_json::json!({ "request": request, "mediaRef": media_ref });
        Call::json(Request::post(library_path(library, "/plugins/requests/add")).json(body))
    }

    /// [`super::LibraryApi::get_deleted`].
    pub fn get_deleted(library: &str, query: &DeletedQuery) -> Result<Call<Vec<RsDeleted>>> {
        list(library, "/deleted", query)
    }

    /// [`super::LibraryApi::get_ratings`].
    pub fn get_ratings(
        library: &str,
        after: Option<i64>,
        kind: Option<ElementType>,
    ) -> Result<Call<Vec<RsMediaRating>>> {
        #[derive(serde::Serialize)]
        struct Query {
            #[serde(skip_serializing_if = "Option::is_none")]
            after: Option<i64>,
            #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
            kind: Option<ElementType>,
            order: SqlOrder,
        }
        // The server's own order is the newest first.
        let order = SqlOrder::ASC;
        list(library, "/ratings", &Query { after, kind, order })
    }

    /// [`super::LibraryApi::get_progresses`].
    pub fn get_progresses(library: &str, after: Option<i64>) -> Result<Call<Vec<RsMediaProgress>>> {
        #[derive(serde::Serialize)]
        struct Query {
            #[serde(skip_serializing_if = "Option::is_none")]
            after: Option<i64>,
            order: SqlOrder,
        }
        // The server's own order is the newest first.
        let order = SqlOrder::ASC;
        list(library, "/progresses", &Query { after, order })
    }

    /// [`super::LibraryApi::set_rating`].
    pub fn set_rating(
        library: &str,
        kind: &ElementType,
        id: &str,
        rating: f64,
    ) -> Result<Call<RsMediaRating>> {
        let path = match kind {
            ElementType::Movie => "movies",
            ElementType::Serie => "series",
            ElementType::Book => "books",
            other => {
                return Err(Error::transport(format!(
                    "a {other} has no rating of its own"
                )));
            }
        };
        let request = Request::patch(item_path(library, path, id, "/rating"));
        let body = serde_json::json!({ "rating": rating });
        Ok(Call::json(with_json(request, &body)?))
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

    #[test]
    fn a_map_cell_size_is_a_finite_number_above_0() {
        for cell in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(super::media_geo_cell(cell).is_err(), "{cell}");
        }
        assert_eq!(
            super::media_geo_cell(0.00001).unwrap(),
            super::MEDIA_GEO_MIN_CELL
        );
        assert_eq!(super::media_geo_cell(360.0).unwrap(), 180.0);
        assert_eq!(super::media_geo_cell(2.5).unwrap(), 2.5);
        let area = MediaQuery {
            gps_square: vec![f64::NAN, 0.0, 1.0, 1.0],
            ..Default::default()
        };
        assert!(super::calls::get_medias_geo("lib", &area, 1.0).is_err());
    }

    #[tokio::test]
    async fn reads_the_map_cells_of_an_area() {
        let fake = FakeTransport::new(|request| {
            assert_eq!(request.path, "/libraries/lib%201/medias/geo");
            Ok(FakeTransport::json(serde_json::json!([
                {"lat": 48.85, "long": 2.35, "count": 12, "media": "m1"}
            ])))
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let query = MediaQuery {
            gps_square: vec![170.0, -30.0, -160.0, 0.0],
            ..Default::default()
        };
        let cells = api.get_medias_geo(&query, 0.5).await.unwrap();
        assert_eq!(
            cells,
            [MediaGeoCell {
                lat: 48.85,
                long: 2.35,
                count: 12,
                media: "m1".into()
            }]
        );
        let requests = fake.requests();
        assert_eq!(
            filter_of(&requests[0])["gpsSquare"],
            serde_json::json!([170.0, -30.0, -160.0, 0.0])
        );
        let cell = requests[0].query.iter().find(|(k, _)| k == "cell").unwrap();
        assert_eq!(cell.1, "0.5");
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
            duration: Some(5),
            ..Default::default()
        };
        assert_eq!(next_page_key(&RsSort::Added, &media).unwrap(), "1|m");
        assert_eq!(next_page_key(&RsSort::Created, &media).unwrap(), "2|m");
        assert_eq!(next_page_key(&RsSort::Modified, &media).unwrap(), "3|m");
        assert_eq!(next_page_key(&RsSort::Size, &media).unwrap(), "4|m");
        assert_eq!(next_page_key(&RsSort::Duration, &media).unwrap(), "5|m");
        assert_eq!(next_page_key(&RsSort::Name, &media), None);
        let photo = Media {
            size: None,
            duration: None,
            ..media
        };
        assert_eq!(next_page_key(&RsSort::Duration, &photo).unwrap(), "0|m");
        assert_eq!(next_page_key(&RsSort::Size, &photo), None);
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

        api.set_unchecked("secret");
        assert_eq!(api.get_media(&media, &query).await.unwrap(), content);
        let request = &fake.requests()[0];
        assert!(request.query.is_empty());
        assert_eq!(request.timeout, Some(MEDIA_TIMEOUT));

        // Forgotten for every clone.
        api.clone().clear_passphrase();
        assert!(!api.has_passphrase());
        let error = api.get_media(&media, &query).await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::PassphraseRequired);
    }

    /// The key is read once the file came: cleared meanwhile, nothing is decrypted.
    #[tokio::test]
    async fn a_passphrase_cleared_during_a_request_wins() {
        let cleared: Arc<std::sync::Mutex<Option<LibraryApi>>> = Arc::default();
        let clears = cleared.clone();
        let server = encrypted_server("secret", b"\xff\xd8 a jpeg");
        let fake = FakeTransport::new(move |request| {
            if request.path.ends_with("/image")
                && let Some(api) = &*clears.lock().unwrap()
            {
                api.clear_passphrase();
            }
            server.answer(request)
        });
        let api = LibraryApi::new(client(fake), library(true));
        api.set_passphrase("secret").await.unwrap();
        let medias = api.get_medias(&MediaQuery::default()).await.unwrap();
        *cleared.lock().unwrap() = Some(api.clone());
        let error = api.get_thumb(&medias[0].item).await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::PassphraseRequired);
        // Its check fetches a thumbnail: the passphrase being set is not kept.
        let error = api.set_passphrase("secret").await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::PassphraseRequired);
        assert!(!api.has_passphrase());
    }

    #[test]
    fn a_passphrase_is_checked_on_a_thumbnail_that_decrypts_to_an_image() {
        let key = [7u8; redseat_crypto::KEY_SIZE];
        let iv = [3u8; 16];
        let media = Media {
            iv: Some(base64::engine::general_purpose::STANDARD.encode(iv)),
            ..Default::default()
        };
        let thumb = redseat_crypto::encrypt_buffer(&key, &iv, b"\xff\xd8 a jpeg thumbnail");
        check_passphrase(&key, &media, &thumb).unwrap();
        // About 1 wrong key in 256 decrypts with a valid padding: none may pass.
        for i in 0u32..4096 {
            let mut wrong = [0u8; redseat_crypto::KEY_SIZE];
            wrong[..4].copy_from_slice(&i.to_le_bytes());
            let error = check_passphrase(&wrong, &media, &thumb).unwrap_err();
            assert_eq!(error.kind(), crate::ErrorKind::InvalidPassphrase);
        }
        // The right key on a thumbnail that is not an image (another file's data).
        let other = redseat_crypto::encrypt_buffer(&key, &iv, b"not an image");
        let error = check_passphrase(&key, &media, &other).unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::InvalidPassphrase);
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
    async fn a_file_sent_is_framed_as_the_server_reads_it() {
        let data = b"\r\n--redseat-upload--\r\n data".to_vec();
        let (head, tail) = upload_frame(
            "redseat-upload-x",
            r#"{"name":"a"}"#,
            Some(b"thumb"),
            "a \"b\"\r\n.jpg",
            "",
            Some(data.len() as u64),
        );
        let mut body = head;
        body.extend(&data);
        body.extend(tail);
        let boundary =
            multer::parse_boundary("multipart/form-data; boundary=redseat-upload-x").unwrap();
        let stream = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(body)]);
        let mut multipart = multer::Multipart::new(stream, boundary);
        let info = multipart.next_field().await.unwrap().unwrap();
        assert_eq!(info.name(), Some("info"));
        assert_eq!(info.text().await.unwrap(), r#"{"name":"a"}"#);
        // Before the file: the server reads them in their order.
        let thumb = multipart.next_field().await.unwrap().unwrap();
        assert_eq!(thumb.name(), Some("thumb"));
        assert_eq!(thumb.bytes().await.unwrap().to_vec(), b"thumb");
        let file = multipart.next_field().await.unwrap().unwrap();
        assert_eq!(file.name(), Some("file"));
        // Escaped as browsers do: the name cannot end the header.
        assert_eq!(file.file_name(), Some("a %22b%22%0D%0A.jpg"));
        assert_eq!(file.content_type(), None, "no type: the server guesses it");
        let length = file
            .headers()
            .get("content-length")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(length, data.len().to_string());
        assert_eq!(file.bytes().await.unwrap().to_vec(), data);
        assert!(multipart.next_field().await.unwrap().is_none());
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
    async fn uploads_media_person_and_serie_images_as_multipart() {
        let (api, fake) = api_answering(serde_json::json!({"data": "ok"}));
        let image = b"\xff\xd8 jpeg".to_vec();
        let media = Media {
            id: "m 1".into(),
            ..Default::default()
        };
        api.update_media_image(&media, &image).await.unwrap();
        api.update_person_image("p 1", &image).await.unwrap();
        api.update_serie_image("s 1", ImageType::Background, &image)
            .await
            .unwrap();
        let custom = ImageType::Custom("x".into());
        assert!(api.update_serie_image("s 1", custom, &image).await.is_err());

        let requests = fake.requests();
        assert_eq!(requests.len(), 3);
        let sent: Vec<(&str, Vec<(String, String)>)> = (requests.iter())
            .map(|r| (r.path.as_str(), r.query.clone()))
            .collect();
        assert_eq!(
            sent,
            [
                ("/libraries/lib%201/medias/m%201/image", vec![]),
                ("/libraries/lib%201/people/p%201/image", vec![]),
                (
                    "/libraries/lib%201/series/s%201/image",
                    vec![("type".to_owned(), "background".to_owned())]
                ),
            ]
        );
        for request in &requests {
            assert_eq!(request.method, Method::Post);
            let body = request.body.as_ref().unwrap();
            assert_eq!(multipart_files(body).await, std::slice::from_ref(&image));
        }
    }

    #[tokio::test]
    async fn encrypts_a_media_thumbnail_in_an_encrypted_library() {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::json(serde_json::json!({}))));
        let api = LibraryApi::new(client(fake.clone()), library(true));
        let iv = redseat_crypto::random_iv().unwrap();
        let media = Media {
            id: "m1".into(),
            iv: Some(base64::engine::general_purpose::STANDARD.encode(iv)),
            ..Default::default()
        };
        // Without the passphrase, nothing is sent.
        let error = api.update_media_image(&media, b"jpeg").await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::PassphraseRequired);
        assert!(fake.requests().is_empty());

        // Sent encrypted with the media's IV, as its embedded thumbnail.
        api.set_unchecked("secret");
        api.update_media_image(&media, b"jpeg").await.unwrap();
        let body = fake.requests()[0].body.clone().unwrap();
        let sent = multipart_files(&body).await.remove(0);
        assert_ne!(sent, b"jpeg");
        assert_eq!(api.decrypt_thumb(&media, &sent).unwrap(), b"jpeg");
    }

    #[tokio::test]
    async fn reads_detects_and_assigns_faces() {
        let fake = FakeTransport::new(|request| {
            let lib = "/libraries/lib%201";
            Ok(match (request.method, request.path.as_str()) {
                (Method::Get, p) if p == format!("{lib}/medias/m%201/faces") => {
                    FakeTransport::json(serde_json::json!([
                        {"id": "f1", "embedding": [0.5], "mediaRef": "m 1", "confidence": 0.92,
                         "bbox": {"x1": 0.0, "y1": 0.0, "x2": 1.0, "y2": 1.0},
                         "pose": null, "personId": "p1"},
                        {"id": "f2", "embedding": [], "mediaRef": "m 1", "bbox": null,
                         "confidence": null, "pose": null, "personId": null}
                    ]))
                }
                (Method::Post, p) if p == format!("{lib}/medias/m%201/faces") => {
                    FakeTransport::json(serde_json::json!([
                        {"faceId": "f3", "confidence": 0.8,
                         "bbox": {"x1": 0.1, "y1": 0.2, "x2": 0.3, "y2": 0.4}}
                    ]))
                }
                (Method::Get, p) if p == format!("{lib}/people/faces/f%201/image") => {
                    FakeTransport::bytes(b"face".to_vec())
                }
                _ => FakeTransport::json(serde_json::json!({"status": "assigned", "count": 1})),
            })
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let faces = api.get_media_faces("m 1").await.unwrap();
        assert_eq!(faces.len(), 2);
        assert_eq!(faces[0].person_id.as_deref(), Some("p1"));
        assert_eq!(faces[1].person_id, None);
        let found = api.detect_media_faces("m 1").await.unwrap();
        assert_eq!(found[0].face_id.as_deref(), Some("f3"));
        assert_eq!(api.get_face_image("f 1").await.unwrap(), b"face");
        let ids = ["f1".to_owned(), "f2".to_owned()];
        api.assign_faces(&ids, "p 2").await.unwrap();
        api.unassign_faces(&ids[..1]).await.unwrap();

        let requests = fake.requests();
        assert_eq!(requests[1].timeout, Some(MEDIA_TIMEOUT));
        assert_sent(
            &requests[3],
            Method::Post,
            "/libraries/lib%201/people/faces/assign",
            &[],
            Some(serde_json::json!({"faceIds": ["f1", "f2"], "personId": "p 2"})),
        );
        assert_sent(
            &requests[4],
            Method::Post,
            "/libraries/lib%201/people/faces/unassign",
            &[],
            Some(serde_json::json!({"faceIds": ["f1"]})),
        );
    }

    #[tokio::test]
    async fn reads_and_deletes_a_person_s_faces() {
        let fake = FakeTransport::new(|request| {
            Ok(match request.method {
                Method::Get => FakeTransport::json(serde_json::json!([
                    {"id": "f1", "embedding": [0.5], "mediaRef": "m1", "confidence": 0.92,
                     "bbox": {"x1": 0.0, "y1": 0.0, "x2": 1.0, "y2": 1.0},
                     "pose": null, "personId": "p 1"}
                ])),
                _ => FakeTransport::json(serde_json::json!({"status": "deleted"})),
            })
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let faces = api.get_person_faces("p 1").await.unwrap();
        assert_eq!(faces[0].media_ref.as_deref(), Some("m1"));
        assert_eq!(faces[0].person_id.as_deref(), Some("p 1"));
        api.delete_face("f 1").await.unwrap();

        let requests = fake.requests();
        let lib = "/libraries/lib%201/people";
        assert_sent(
            &requests[0],
            Method::Get,
            &format!("{lib}/p%201/faces"),
            &[],
            None,
        );
        assert_sent(
            &requests[1],
            Method::Delete,
            &format!("{lib}/faces/f%201"),
            &[],
            None,
        );
    }

    #[tokio::test]
    async fn expands_and_parses_links_through_plugins() {
        let fake = FakeTransport::new(|request| {
            Ok(FakeTransport::json(match request.method {
                Method::Post => serde_json::json!("https://www.instagram.com/alice"),
                _ => serde_json::json!({"platform": "instagram", "type": "profile",
                    "id": "alice"}),
            }))
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let link = RsLink {
            platform: "instagram".into(),
            id: "alice".into(),
            ..Default::default()
        };
        let url = api.expand_link(&link).await.unwrap();
        assert_eq!(url, "https://www.instagram.com/alice");
        let parsed = api
            .parse_url("https://www.instagram.com/alice")
            .await
            .unwrap();
        assert_eq!(
            (parsed.platform.as_str(), parsed.id.as_str()),
            ("instagram", "alice")
        );

        let requests = fake.requests();
        assert_sent(
            &requests[0],
            Method::Post,
            "/libraries/lib%201/plugins/url/expand",
            &[],
            Some(serde_json::json!({"platform": "instagram", "type": null, "id": "alice"})),
        );
        assert_sent(
            &requests[1],
            Method::Get,
            "/libraries/lib%201/plugins/url/parse",
            &[("url", "https://www.instagram.com/alice")],
            None,
        );
    }

    #[tokio::test]
    async fn lists_the_plugins_reading_pages() {
        let fake = FakeTransport::new(|request| {
            assert_eq!(request.path, "/libraries/lib%201/plugins/pages");
            Ok(FakeTransport::json(serde_json::json!([{
                "id": "p1", "name": "Site", "domains": ["site.example"]
            }])))
        });
        let api = LibraryApi::new(client(fake), library(false));
        let plugins = api.page_plugins().await.unwrap();
        assert_eq!(plugins[0].name, "Site");
        assert_eq!(plugins[0].domains, ["site.example"]);
    }

    #[tokio::test]
    async fn converts_a_video_and_lists_jobs_and_watermarks() {
        let fake = FakeTransport::new(|request| {
            Ok(match request.path.as_str() {
                "/libraries/lib%201/plugins/videoconvert/jobs" => {
                    FakeTransport::json(serde_json::json!([{
                        "id": "j1", "pluginId": "p1", "libraryId": "lib 1", "mediaId": "m1",
                        "filename": "clip.mp4", "request": {"id": "j1", "format": "mp4"},
                        "status": "processing", "pluginJobId": null, "progress": 0.5,
                        "convertedId": null, "error": null, "requestedBy": null,
                        "modified": 2, "added": 1
                    }]))
                }
                "/libraries/lib%201/watermarks" => {
                    FakeTransport::json(serde_json::json!(["default", "logo"]))
                }
                "/libraries/lib%201/plugins/videoconvert" => {
                    FakeTransport::json(serde_json::json!([{
                        "id": "p1", "name": "Cloud", "credential": null, "capabilities": null
                    }]))
                }
                "/libraries/lib%201/watermarks/logo%201" => FakeTransport::bytes(b"png".to_vec()),
                _ => FakeTransport::json(serde_json::Value::Null),
            })
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let request = VideoConvertRequest {
            id: "c1".into(),
            crf: Some(28),
            ..Default::default()
        };
        api.convert_media("m 1", &request, None).await.unwrap();
        api.convert_media("m 1", &request, Some("p 1"))
            .await
            .unwrap();
        let jobs = api.video_convert_jobs().await.unwrap();
        assert_eq!(jobs[0].progress, 0.5);
        api.remove_video_convert_job("j 1").await.unwrap();
        assert_eq!(api.watermarks().await.unwrap(), ["default", "logo"]);
        assert_eq!(api.get_watermark("logo 1").await.unwrap(), b"png");
        api.cancel_convert("c 1").await.unwrap();
        let plugins = api.video_convert_plugins().await.unwrap();
        assert_eq!(
            (plugins[0].id.as_str(), plugins[0].name.as_str()),
            ("p1", "Cloud")
        );

        let requests = fake.requests();
        let body = serde_json::to_value(&request).unwrap();
        assert_sent(
            &requests[0],
            Method::Post,
            "/libraries/lib%201/medias/m%201/convert",
            &[],
            Some(body.clone()),
        );
        assert_sent(
            &requests[1],
            Method::Post,
            "/libraries/lib%201/medias/m%201/convert/plugin/p%201",
            &[],
            Some(body),
        );
        assert_sent(
            &requests[3],
            Method::Delete,
            "/libraries/lib%201/plugins/videoconvert/jobs/j%201",
            &[],
            None,
        );
        assert_sent(
            &requests[6],
            Method::Delete,
            "/libraries/lib%201/medias/convert/c%201",
            &[],
            None,
        );
    }

    #[tokio::test]
    async fn tags_and_refreshes_a_media() {
        let fake = FakeTransport::new(|request| {
            Ok(FakeTransport::json(match request.path.as_str() {
                "/libraries/lib%201/medias/m%201/predict" => {
                    serde_json::json!([{"probability": 0.9, "tag": {"name": "cat"}}])
                }
                "/libraries/lib%201/medias/m%201/metadata/refresh" => media_json("m 1", 5),
                _ => serde_json::Value::Null,
            }))
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        api.predict_media_tags("m 1").await.unwrap();
        let media = api.refresh_media("m 1").await.unwrap();
        assert_eq!(media.item.id, "m 1");
        let gone = api.refresh_media("gone").await.unwrap_err();
        assert_eq!(gone.kind(), crate::ErrorKind::NotFound);

        let requests = fake.requests();
        assert_sent(
            &requests[0],
            Method::Get,
            "/libraries/lib%201/medias/m%201/predict",
            &[("tag", "true")],
            None,
        );
        assert_sent(
            &requests[1],
            Method::Get,
            "/libraries/lib%201/medias/m%201/metadata/refresh",
            &[],
            None,
        );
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
        let updated = api
            .update_medias(&["m 1".to_owned(), "gone".to_owned()], &update)
            .await
            .unwrap();
        assert_eq!(updated.len(), 1);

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
        assert_eq!(requests[7].method, Method::Patch);
        assert_eq!(requests[7].path, "/libraries/lib%201/medias");
        let Some(Body::Json(sent)) = &requests[7].body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["ids"], serde_json::json!(["m 1", "gone"]));
        assert_eq!(sent["update"]["rating"], 8);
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
        // Connected at home, a link to share needs a public address: said before any
        // request.
        fake.set_base_url("https://192-168-1-10.abc.redseat.direct:7080");
        let asked = fake.requests().len();
        let error = api.media_public_url("m 1").await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::NoPublicAddress);
        assert_eq!(fake.requests().len(), asked);
        fake.set_public_url("https://203-0-113-5.abc.redseat.direct:7080");
        assert_eq!(
            api.media_public_url("m 1").await.unwrap(),
            "https://203-0-113-5.abc.redseat.direct:7080/libraries/lib%201/medias/m%201?sharetoken=v4.local.a%2Bb"
        );
        // Its bytes would be encrypted.
        let vault = LibraryApi::new(client(fake.clone()), library(true));
        assert!(vault.media_public_url("m 1").await.is_err());
    }

    #[tokio::test]
    async fn adds_searched_files_in_the_background() {
        let (api, fake) = api_answering(serde_json::json!({"downloading": true, "medias": ["m1"]}));
        let request = RsRequest {
            url: "https://example.com/m.mkv".into(),
            ..Default::default()
        };
        let movie = api.add_searched_movie_media_in_background("m 1", &request);
        assert_eq!(movie.await.unwrap(), ["m1"]);
        let episode = api.add_searched_episode_media_in_background("s 1", 2, 3, &request);
        assert_eq!(episode.await.unwrap(), ["m1"]);
        let person = api.add_searched_person_media_in_background("p 1", &request);
        assert_eq!(person.await.unwrap(), ["m1"]);

        let requests = fake.requests();
        let paths: Vec<&str> = requests.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/libraries/lib%201/movies/m%201/search",
                "/libraries/lib%201/series/s%201/seasons/2/episodes/3/search",
                "/libraries/lib%201/people/p%201/search",
            ]
        );
        for sent in &requests {
            assert_eq!(sent.method, Method::Post);
            assert_eq!(sent.query, [("spawn".to_owned(), "true".to_owned())]);
            // Answered at once: no download's wait.
            assert_eq!(sent.timeout, None);
        }
    }

    #[tokio::test]
    async fn downloads_medias_from_urls() {
        let fake = FakeTransport::new(|request| {
            let url = match &request.body {
                Some(Body::Json(body)) => body["requests"][0]["url"].as_str().unwrap().to_owned(),
                _ => panic!("no JSON body"),
            };
            Ok(FakeTransport::json(if !request.query.is_empty() {
                if url.ends_with(".old") {
                    // An older server: no ids.
                    serde_json::json!({"downloading": true})
                } else {
                    serde_json::json!({"downloading": true, "medias": ["m9"]})
                }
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
        let given = api
            .download_medias_in_background(&download("https://e.com/a.jpg"))
            .await
            .unwrap();
        assert_eq!(given, ["m9"]);
        let given = api
            .download_medias_in_background(&download("https://e.com/a.old"))
            .await
            .unwrap();
        assert!(given.is_empty());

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
    async fn processing_tells_a_source_only_the_server_reads() {
        let fake =
            FakeTransport::new(|_| Ok(FakeTransport::json(serde_json::json!({"stream": true}))));
        let api = LibraryApi::new(client(fake), library(false));
        let request = RsRequest {
            url: "https://e.com/f".into(),
            ..Default::default()
        };
        assert_eq!(
            api.process_request_answer(&request).await.unwrap(),
            ProcessedRequest::ServerOnly
        );
        let error = api.process_request(&request).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Only your server can read this source"),
            "{error}"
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
        let task = api.add_request(&request, Some("m1")).await.unwrap();
        assert_eq!(task.id, "rp1");
        assert_eq!(task.media_ref.as_deref(), Some("m1"));
        api.add_request(&request, None).await.unwrap();

        let requests = fake.requests();
        let plugins = "/libraries/lib%201/plugins/requests";
        for (request, rest) in requests.iter().zip(["process", "process/stream"]) {
            assert_eq!(request.method, Method::Post);
            assert_eq!(request.path, format!("{plugins}/{rest}"));
            let Some(Body::Json(sent)) = &request.body else {
                panic!("no JSON body");
            };
            assert_eq!(sent["url"], "https://e.com/f");
        }
        assert_eq!(requests[2].method, Method::Post);
        assert_eq!(requests[2].path, format!("{plugins}/add"));
        let Some(Body::Json(sent)) = &requests[2].body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["request"]["url"], "https://e.com/f");
        assert_eq!(sent["mediaRef"], "m1");
        let Some(Body::Json(sent)) = &requests[3].body else {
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

        let public = api.request_public_url("https://e.com/f").await;
        assert_eq!(
            public.unwrap_err().kind(),
            crate::ErrorKind::NoPublicAddress
        );
        fake.set_public_url("https://media.example.org");
        assert_eq!(
            api.request_public_url("https://e.com/f").await.unwrap(),
            format!(
                "https://media.example.org{plugins}/url/stream?sharetoken=v4.local.share\
                 &url=https%3A%2F%2Fe.com%2Ff"
            )
        );
    }

    #[tokio::test]
    async fn shares_a_processed_request_as_it_is() {
        use rs_plugin_common_interfaces::request::{
            RsManifestKind, RsRequestManifest, RsRequestStatus,
        };
        let fake = FakeTransport::new(|request| {
            Ok(match request.path.as_str() {
                "/libraries/lib%201/plugins/requests/sharetoken" => {
                    FakeTransport::bytes(b"v4.local.share".to_vec())
                }
                path => panic!("unexpected {path}"),
            })
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        fake.set_base_url("https://host:7080");
        let request = RsRequest {
            url: "https://www.site.example/p/abc/1.mp4".into(),
            status: RsRequestStatus::FinalPrivate,
            headers: Some(vec![("User-Agent".into(), "Mozilla/5.0".into())]),
            manifest: Some(RsRequestManifest {
                kind: RsManifestKind::Dash,
                data: Some("<MPD/>".into()),
                fallback: Some("https://cdn.site.example/720.mp4".into()),
            }),
            ..Default::default()
        };
        let plugins = "/libraries/lib%201/plugins/requests";
        assert_eq!(
            api.request_share_stream_url(&request).await.unwrap(),
            format!("https://host:7080{plugins}/shared/stream?sharetoken=v4.local.share")
        );
        let sent = fake.requests().pop().unwrap();
        assert_eq!(sent.method, Method::Post);
        assert_eq!(sent.path, format!("{plugins}/sharetoken"));
        let Some(Body::Json(sent)) = &sent.body else {
            panic!("no JSON body");
        };
        // The whole request, its manifest and headers with it.
        assert_eq!(
            serde_json::from_value::<RsRequest>(sent.clone()).unwrap(),
            request
        );
    }

    #[tokio::test]
    async fn an_older_server_shares_the_link_only() {
        let fake = FakeTransport::new(|request| match request.path.as_str() {
            "/libraries/lib%201/plugins/requests/url/sharetoken" => {
                Ok(FakeTransport::bytes(b"v4.local.share".to_vec()))
            }
            path => Err(Error::from_status(404, Some(path), b"")),
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        fake.set_base_url("https://host:7080");
        let request = RsRequest {
            url: "https://e.com/f".into(),
            ..Default::default()
        };
        assert_eq!(
            api.request_share_stream_url(&request).await.unwrap(),
            "https://host:7080/libraries/lib%201/plugins/requests/url/stream\
             ?sharetoken=v4.local.share&url=https%3A%2F%2Fe.com%2Ff"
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
    async fn searches_and_adds_media_of_a_person() {
        let event = results_event(serde_json::json!({
            "sourceId": "instagram", "sourceName": "instagram", "checked": 1000,
            "results": [{"request": {"url": "https://www.instagram.com/p/A1/",
                "people": ["p 1"], "permanent": true}}],
            "downloads": [{"group": false,
                "requests": [{"url": "https://www.instagram.com/p/A1/", "people": ["p 1"]}],
                "infos": {"addPeople": [{"id": "p 1", "conf": 100}]}}]
        }));
        let (api, fake) = api_streaming(vec![event]);
        let stream = api.search_person_medias_stream("p 1", None, &[], None, false);
        let items: Vec<_> = stream.await.unwrap().collect().await;
        let found = items[0].as_ref().unwrap();
        assert_eq!(
            found.results[0].request.people,
            Some(vec!["p 1".to_owned()])
        );
        assert!(found.results[0].request.permanent);
        assert_eq!(found.checked, Some(1000));
        let path = "/libraries/lib%201/people/p%201/searchstream";
        assert_eq!(subscribed(&fake), (path.to_owned(), Vec::new()));

        // Read again, whatever the server keeps.
        let (api, fake) = api_streaming(vec![]);
        let stream = api.search_person_medias_stream("p 1", None, &[], None, true);
        let items: Vec<_> = stream.await.unwrap().collect().await;
        assert!(items.is_empty());
        let refresh = vec![("refresh".to_owned(), "true".to_owned())];
        assert_eq!(subscribed(&fake), (path.to_owned(), refresh));

        let fake = FakeTransport::new(|_| Ok(FakeTransport::json(media_json("m1", 100))));
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let request = RsRequest {
            url: "https://cdn.example.com/a1.jpg".into(),
            ..Default::default()
        };
        let media = api
            .add_searched_person_media("p 1", &request)
            .await
            .unwrap();
        assert_eq!(media.id, "m1");
        let sent = &fake.requests()[0];
        assert_eq!(sent.method, Method::Post);
        assert_eq!(sent.path, "/libraries/lib%201/people/p%201/search");
        assert_eq!(sent.timeout, Some(DOWNLOAD_TIMEOUT));
    }

    #[tokio::test]
    async fn follows_unfollows_and_lists_the_follows_of_a_person() {
        let follow = serde_json::json!({"id": "f 1", "person": "p 1", "plugin": "ig",
            "created": 1, "added": 2, "failures": 0});
        let answer = follow.clone();
        let fake = FakeTransport::new(move |request| {
            Ok(FakeTransport::json(match request.method {
                Method::Get => serde_json::json!([answer]),
                _ => answer.clone(),
            }))
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));

        let follows = api.get_person_follows("p 1").await.unwrap();
        assert_eq!(follows[0].added, 2);
        let followed = api
            .follow_person("p 1", "ig", PersonFollowMode::Queue)
            .await
            .unwrap();
        assert_eq!(followed.id, "f 1");
        api.unfollow_person("p 1", "f 1").await.unwrap();

        let sent = fake.requests();
        assert_eq!(
            sent.iter()
                .map(|r| (r.method, r.path.as_str()))
                .collect::<Vec<_>>(),
            [
                (Method::Get, "/libraries/lib%201/people/p%201/follows"),
                (Method::Post, "/libraries/lib%201/people/p%201/follows"),
                (
                    Method::Delete,
                    "/libraries/lib%201/people/p%201/follows/f%201"
                ),
            ]
        );
        let Some(Body::Json(body)) = &sent[1].body else {
            panic!("a JSON body")
        };
        assert_eq!(body, &serde_json::json!({"plugin": "ig", "mode": "queue"}));
    }

    #[tokio::test]
    async fn lists_imports_and_dismisses_the_people_queue() {
        let item = serde_json::json!({"id": "q1", "person": "p1", "follow": "f1",
            "plugin": "ig", "key": "https://www.instagram.com/p/A/", "found": 1,
            "content": {"type": "requests", "requests": [{"url": "https://www.instagram.com/p/A/"}]}});
        let fake = FakeTransport::new(move |_| Ok(FakeTransport::json(serde_json::json!([item]))));
        let api = LibraryApi::new(client(fake.clone()), library(false));

        let queue = api.get_person_queue().await.unwrap();
        assert_eq!(queue[0].key, "https://www.instagram.com/p/A/");
        let ids = vec!["q1".to_owned()];
        api.import_person_queued(&ids).await.unwrap();
        api.dismiss_person_queued(&ids).await.unwrap();

        let sent = fake.requests();
        assert_eq!(
            sent.iter()
                .map(|r| (r.method, r.path.as_str()))
                .collect::<Vec<_>>(),
            [
                (Method::Get, "/libraries/lib%201/people/queue"),
                (Method::Post, "/libraries/lib%201/people/queue/import"),
                (Method::Post, "/libraries/lib%201/people/queue/dismiss"),
            ]
        );
        let Some(Body::Json(body)) = &sent[2].body else {
            panic!("a JSON body")
        };
        assert_eq!(body, &serde_json::json!({"ids": ["q1"]}));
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

    fn answer(status: u16, body: &[u8]) -> crate::transport::Response {
        crate::transport::Response {
            status,
            headers: Vec::new(),
            body: body.to_vec(),
        }
    }

    #[test]
    fn calls_build_requests_and_read_answers_without_a_transport() {
        // A list.
        let query = TagQuery {
            after: Some(41),
            limit: Some(10),
            ..Default::default()
        };
        let call = calls::get_tags("lib 1", &query).unwrap();
        assert_sent(
            &call.request,
            Method::Get,
            "/libraries/lib%201/tags",
            &[("after", "41"), ("limit", "10")],
            None,
        );
        assert!(
            call.request.headers.is_empty(),
            "no token in a built request"
        );
        let body = serde_json::json!([tag_json("t1", "sea")]).to_string();
        let tags = call.parse(answer(200, body.as_bytes())).unwrap();
        assert_eq!(tags[0].name, "sea");

        // An update with a JSON body.
        let update = TagForUpdate {
            name: Some("beach".into()),
            ..Default::default()
        };
        let call = calls::update_tag("lib 1", "t 1", &update).unwrap();
        assert_eq!(call.request.method, Method::Patch);
        assert_eq!(call.request.path, "/libraries/lib%201/tags/t%201");
        let Some(Body::Json(sent)) = &call.request.body else {
            panic!("no JSON body");
        };
        assert_eq!(sent["name"], "beach");
        let body = tag_json("t 1", "beach").to_string();
        assert_eq!(
            call.parse(answer(200, body.as_bytes())).unwrap().name,
            "beach"
        );

        // Bytes.
        let call = calls::get_thumb_raw("lib 1", "m 1");
        assert_sent(
            &call.request,
            Method::Get,
            "/libraries/lib%201/medias/m%201/image",
            &[("size", "thumb")],
            None,
        );
        assert_eq!(call.parse(answer(200, b"jpeg")).unwrap(), b"jpeg");
        assert_eq!(
            call.parse(answer(404, b"")).unwrap_err().kind(),
            crate::ErrorKind::NotFound
        );

        // An optional answer.
        let call = calls::get_media_by_hash("lib 1", "abc");
        assert_sent(
            &call.request,
            Method::Get,
            "/libraries/lib%201/medias/exist",
            &[("hash", "abc")],
            None,
        );
        assert!(call.parse(answer(200, b"{}")).unwrap().is_none());
        let body = serde_json::json!({ "media": media_json("m1", 5) }).to_string();
        let found = call.parse(answer(200, body.as_bytes())).unwrap();
        assert_eq!(found.unwrap().item.id, "m1");
        let call = calls::get_person("lib 1", "p1");
        assert!(call.parse(answer(200, b"null")).unwrap().is_none());

        // A page, read with the query's limit and sort.
        let query = MediaQuery {
            limit: Some(1),
            ..Default::default()
        };
        let call = calls::get_medias_page("lib 1", &query).unwrap();
        let body = serde_json::json!([media_json("m1", 5)]).to_string();
        let page = call.parse(answer(200, body.as_bytes())).unwrap();
        assert_eq!(page.next_page_key.as_deref(), Some("5|m1"));
    }

    #[test]
    fn a_host_adds_the_token_and_sends_again_after_a_refusal() {
        let call = calls::get_person("lib 1", "p1");
        let first = call.request.clone().bearer("old");
        assert!(
            first
                .headers
                .contains(&("Authorization".into(), "Bearer old".into()))
        );
        let refused = call.parse(answer(401, b"")).unwrap_err();
        assert_eq!(refused.kind(), crate::ErrorKind::Unauthorized);
        // The same call reads the answer to the request sent again with a new token.
        let body = person_json("p1", "Ann").to_string();
        let person = call.parse(answer(200, body.as_bytes())).unwrap();
        assert_eq!(person.unwrap().name, "Ann");
    }

    #[tokio::test]
    async fn manages_the_tagging_of_a_library() {
        let status = serde_json::json!({
            "running": true,
            "models": [{
                "plugin": "p 1", "path": "tagger:wd-v3", "name": "WD v3",
                "version": "wd-v3/385e7f992534", "start": 1797000000000_i64,
                "model": "downloading", "total": 12, "done": 9, "outdated": 2,
                "pending": 1, "failed": 1, "skipped": 1
            }]
        });
        let answer = status.clone();
        let fake = FakeTransport::new(move |request| {
            Ok(match request.path.as_str() {
                "/libraries/lib%201/medias/tagging/process" => {
                    FakeTransport::json(serde_json::json!({
                        "status": "started", "message": "queued"
                    }))
                }
                _ => FakeTransport::json(answer.clone()),
            })
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let read = api.tagging().await.unwrap();
        assert!(read.running);
        let model = &read.models[0];
        assert_eq!(model.start, Some(1797000000000));
        assert_eq!(
            model.model,
            crate::types::tagging::TaggingModelState::Downloading
        );
        assert_eq!((model.counts.done, model.counts.outdated), (9, 2));
        let started = api.process_tagging(false).await.unwrap();
        assert_eq!(
            started.status,
            crate::types::tagging::MediaTaggingProcessStatus::Started
        );
        api.process_tagging(true).await.unwrap();
        api.clear_tagging_start("p 1").await.unwrap();
        api.retag("p 1", false).await.unwrap();
        api.retag("p 1", true).await.unwrap();
        api.remove_model_tags("p 1").await.unwrap();

        let requests = fake.requests();
        let sent = |i: usize, method, path: &str, query: &[(&str, &str)]| {
            assert_sent(&requests[i], method, path, query, None)
        };
        sent(
            0,
            Method::Get,
            "/libraries/lib%201/medias/tagging/status",
            &[],
        );
        sent(
            1,
            Method::Post,
            "/libraries/lib%201/medias/tagging/process",
            &[],
        );
        sent(
            2,
            Method::Post,
            "/libraries/lib%201/medias/tagging/process",
            &[("retryFailed", "true")],
        );
        sent(
            3,
            Method::Delete,
            "/libraries/lib%201/medias/tagging/models/p%201/start",
            &[],
        );
        sent(
            4,
            Method::Post,
            "/libraries/lib%201/medias/tagging/models/p%201/retag",
            &[],
        );
        sent(
            5,
            Method::Post,
            "/libraries/lib%201/medias/tagging/models/p%201/retag",
            &[("all", "true")],
        );
        sent(
            6,
            Method::Delete,
            "/libraries/lib%201/medias/tagging/models/p%201/tags",
            &[],
        );
        // The removal cleans the whole library before it answers.
        assert_eq!(requests[6].timeout, Some(MEDIA_TIMEOUT));
        assert_eq!(requests[5].timeout, None);
    }

    #[tokio::test]
    async fn manages_a_models_tags() {
        let fake = FakeTransport::new(move |request| {
            Ok(FakeTransport::json(match request.path.as_str() {
                "/libraries/lib%201/medias/tagging/models/p%201/tags" => serde_json::json!({
                    "tags": [{
                        "id": "wd-v3:444", "name": "long hair", "state": "merged",
                        "tag": {"id": "t1", "name": "Hair", "path": "/people/"},
                        "medias": 12
                    }, {"id": "wd-v3:9", "name": "sky", "state": "absent", "medias": 0}],
                    "total": 2,
                    "counts": {"generated": 0, "validated": 0, "merged": 1, "absent": 1},
                    "listAvailable": true
                }),
                "/libraries/lib%201/medias/tagging/models/p%201/tags/copy" => {
                    serde_json::json!({
                        "copied": [{
                            "tag": {"id": "t1", "name": "Hair", "path": "/people/"},
                            "sourceId": "ram-plus:3", "targetId": "wd-v3:444",
                            "name": "long hair"
                        }],
                        "merged": [], "conflicts": [], "unmatched": [],
                        "sourceAssigned": true, "applied": false
                    })
                }
                _ => serde_json::json!({
                    "id": "wd-v3:444", "name": "long hair", "state": "merged",
                    "tag": {"id": "t 2", "name": "Hair", "path": "/"}, "medias": 3
                }),
            }))
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let query = ModelTagsQuery {
            q: Some("hair".into()),
            state: Some(crate::types::tagging::ModelTagState::Merged),
            all: true,
            offset: Some(100),
            limit: Some(50),
        };
        let page = api.model_tags("p 1", &query).await.unwrap();
        assert_eq!(page.total, 2);
        assert_eq!(page.tags[0].tag.as_ref().unwrap().path, "/people/");
        assert!(page.tags[1].tag.is_none());
        api.model_tags("p 1", &ModelTagsQuery::default())
            .await
            .unwrap();
        let moved = api.move_model_tag("p 1", "wd-v3:444", "t 2").await.unwrap();
        assert_eq!(moved.tag.unwrap().id, "t 2");
        let copy = api.copy_model_tags("p 1", "p 2", true).await.unwrap();
        assert!(copy.source_assigned && !copy.applied);
        assert_eq!(copy.copied[0].target_id.as_deref(), Some("wd-v3:444"));
        api.copy_model_tags("p 1", "p 2", false).await.unwrap();

        let requests = fake.requests();
        let tags = "/libraries/lib%201/medias/tagging/models/p%201/tags";
        assert_sent(
            &requests[0],
            Method::Get,
            tags,
            &[
                ("all", "true"),
                ("limit", "50"),
                ("offset", "100"),
                ("q", "hair"),
                ("state", "merged"),
            ],
            None,
        );
        assert_sent(&requests[1], Method::Get, tags, &[], None);
        // The model's id is one path segment, its `:` encoded.
        assert_sent(
            &requests[2],
            Method::Put,
            "/libraries/lib%201/medias/tagging/models/p%201/tags/wd-v3%3A444",
            &[],
            Some(serde_json::json!({"tag": "t 2"})),
        );
        let copy = "/libraries/lib%201/medias/tagging/models/p%201/tags/copy";
        assert_sent(
            &requests[3],
            Method::Post,
            copy,
            &[],
            Some(serde_json::json!({"from": "p 2", "dryRun": true})),
        );
        assert_sent(
            &requests[4],
            Method::Post,
            copy,
            &[],
            Some(serde_json::json!({"from": "p 2", "dryRun": false})),
        );
        // A merge or a copy moves medias: as slow as a removal on a large library.
        assert_eq!(requests[0].timeout, None);
        assert_eq!(requests[2].timeout, Some(MEDIA_TIMEOUT));
        assert_eq!(requests[4].timeout, Some(MEDIA_TIMEOUT));
    }

    #[tokio::test]
    async fn restores_a_library_and_reads_its_recovery_key() {
        let fake = FakeTransport::new(|request| {
            Ok(FakeTransport::json(if request.path.ends_with("/key") {
                serde_json::json!({"recoveryKey": "abc"})
            } else {
                serde_json::json!({"library": "lib 1", "phase": "listing", "current": 0,
                    "total": 0, "restored": 0, "missing": 0, "failed": 0})
            }))
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        assert_eq!(api.recovery_key().await.unwrap(), "abc");
        let status = api.restore().await.unwrap();
        assert_eq!(status.library.as_deref(), Some("lib 1"));
        api.stop_restore().await.unwrap();
        let requests = fake.requests();
        for (request, method, path) in [
            (
                &requests[0],
                Method::Get,
                "/libraries/lib%201/encryption/key",
            ),
            (&requests[1], Method::Post, "/libraries/lib%201/restore"),
            (&requests[2], Method::Delete, "/libraries/lib%201/restore"),
        ] {
            assert_sent(request, method, path, &[], None);
        }
    }

    #[tokio::test]
    async fn manages_a_library() {
        let fake = FakeTransport::new(|request| {
            Ok(match request.path.as_str() {
                "/libraries/lib%201" if request.method == Method::Patch => {
                    FakeTransport::json(serde_json::json!({
                        "id": "lib 1", "name": "Family", "source": "PathProvider",
                        "type": "photos", "passwordProtected": false, "hidden": false
                    }))
                }
                "/libraries/lib%201/encryption" => FakeTransport::json(serde_json::json!({
                    "phase": "running", "processedItems": 0, "totalItems": 4,
                    "passwordProtected": false, "targetPasswordProtected": true
                })),
                "/libraries/lib%201/clean" => {
                    FakeTransport::json(serde_json::json!([["/photos/old.jpg", 120]]))
                }
                "/libraries/lib%201/medias/embeddings/process" => {
                    FakeTransport::json(serde_json::json!({
                        "status": "alreadyRunning", "message": "next pass"
                    }))
                }
                "/libraries/lib%201/medias/embeddings/pause" => {
                    FakeTransport::json(serde_json::json!({
                        "embedder": "e", "dimension": 8, "searchDimension": 8, "enabled": true,
                        "paused": true, "model": "loaded", "running": false,
                        "total": 3, "embedded": 1, "pending": 2, "failed": 0
                    }))
                }
                _ => FakeTransport::json(serde_json::json!({"started": true})),
            })
        });
        let api = LibraryApi::new(client(fake.clone()), library(false));
        let update = ServerLibraryForUpdate {
            name: Some("Family".into()),
            ..Default::default()
        };
        assert_eq!(api.update(&update).await.unwrap().name, "Family");
        api.remove(true).await.unwrap();
        let status = api.protect().await.unwrap();
        assert_eq!(status.target_password_protected, Some(true));
        api.stop_protecting().await.unwrap();
        api.refresh().await.unwrap();
        assert_eq!(
            api.clean().await.unwrap(),
            [("/photos/old.jpg".to_owned(), 120)]
        );
        api.scan_faces().await.unwrap();
        let started = api.process_embeddings(true).await.unwrap();
        assert_eq!(
            started.status,
            crate::types::embedding::MediaEmbeddingProcessStatus::AlreadyRunning
        );
        assert!(api.set_embeddings_paused(true).await.unwrap().paused);

        let requests = fake.requests();
        let sent = |i: usize, method, path: &str, query: &[(&str, &str)], body| {
            assert_sent(&requests[i], method, path, query, body)
        };
        sent(
            0,
            Method::Patch,
            "/libraries/lib%201",
            &[],
            Some(serde_json::json!({"name": "Family"})),
        );
        sent(
            1,
            Method::Delete,
            "/libraries/lib%201",
            &[("deleteMediaContent", "true")],
            None,
        );
        sent(2, Method::Put, "/libraries/lib%201/encryption", &[], None);
        sent(
            3,
            Method::Delete,
            "/libraries/lib%201/encryption",
            &[],
            None,
        );
        sent(4, Method::Get, "/libraries/lib%201/refresh", &[], None);
        sent(5, Method::Get, "/libraries/lib%201/clean", &[], None);
        sent(
            6,
            Method::Post,
            "/libraries/lib%201/people/tasks/face-recognition",
            &[],
            Some(serde_json::json!({})),
        );
        sent(
            7,
            Method::Post,
            "/libraries/lib%201/medias/embeddings/process",
            &[("retryFailed", "true")],
            None,
        );
        sent(
            8,
            Method::Post,
            "/libraries/lib%201/medias/embeddings/pause",
            &[],
            None,
        );
    }

    // --- With a keyring

    use crate::test_support::vault::{self, Vault, infos_of, pieces, read_record, ring, sha256};
    use crate::texts::Texts;

    fn file(size: usize) -> Vec<u8> {
        (0..size).map(|i| (i * 7 % 251) as u8).collect()
    }

    #[tokio::test]
    async fn a_file_sent_to_a_library_with_a_keyring_is_read_back() {
        let ring = ring(true);
        let vault = Vault::new(&ring);
        let data = file(150_000);
        let sent = MediaForUpdate {
            lat: Some(48.85),
            long: Some(2.35),
            created: Some(7),
            width: Some(4000),
            height: Some(3000),
            orientation: Some(6),
            ..Default::default()
        };
        let sent = infos_of("IMG_1.jpg", &data, sent);
        let mut media = vault.add(&ring, &sent, &data).await;
        // Beside the record, the size it shows at.
        assert_eq!((media.width, media.height), (Some(3000), Some(4000)));
        let (api, _) = vault.api(&ring);
        let read = api.get_media(&media, &MediaFileQuery::default()).await;
        assert_eq!(read.unwrap(), data);
        assert_eq!(api.get_thumb(&media).await.unwrap(), b"\xff\xd8 thumb");
        let reader = api.open_encrypted_media(&media).await.unwrap();
        assert_eq!(reader.len(), data.len() as u64);
        assert_eq!(
            reader.read_at(65_530, 20).await.unwrap(),
            data[65_530..65_550]
        );

        media.reveal(&api.keys().get().unwrap());
        assert_eq!(media.name, "IMG_1.jpg");
        assert_eq!((media.lat, media.size), (Some(48.85), Some(150_000)));
        // It is there now, and the server says so for its keyed hash only.
        let found = api.find_file(&sha256(&data)).await.unwrap().unwrap();
        assert_eq!(found.item.id, media.id);
        assert!(api.find_file(&sha256(b"another")).await.unwrap().is_none());
    }

    /// A server that says it has a file it does not: the file would be lost.
    #[tokio::test]
    async fn a_file_the_server_wrongly_says_it_has_is_not_taken_as_sent() {
        let ring = ring(false);
        let vault = Vault::new(&ring);
        let (one, two) = (file(100), file(200));
        let sent = infos_of("one.jpg", &one, Default::default());
        let first = vault.add(&ring, &sent, &one).await;
        let (api, _) = vault.api(&ring);
        let keys = api.keys().get().unwrap();
        let again = async |name: &str, data: &[u8]| {
            let infos = infos_of(name, data, Default::default());
            let sealed = record::SealedFile::new(&keys, &infos, None)
                .unwrap()
                .unwrap();
            let (infos, body) = sealed.upload(pieces(data));
            api.upload_media(&infos, body, |_, _| {}).await
        };
        // Really there.
        assert_eq!(again("one.jpg", &one).await.unwrap().id, first.id);
        vault.state().duplicates_refused = true;
        let error = again("one.jpg", &one).await.unwrap_err();
        assert!(matches!(&error, Error::Duplicate { id, .. } if *id == first.id));

        // Nor by its plain hash, while files of the first version may be left.
        {
            let ring = self::ring(true);
            let vault = Vault::new(&ring);
            let first = vault.add(&ring, &sent, &one).await;
            let (api, _) = vault.api(&ring);
            vault.state().medias[0]["md5"] = sha256(&two).into();
            assert!(api.find_file(&sha256(&two)).await.unwrap().is_none());
            vault.state().medias[0]["record"] = serde_json::Value::Null;
            let found = api.find_file(&sha256(&two)).await.unwrap();
            assert_eq!(found.unwrap().item.id, first.id);
            // But one of the first version never has the keyed hash of a file sent now.
            let keys = api.keys().get().unwrap();
            vault.state().medias[0]["md5"] =
                record::keyed_hash(&keys, &sha256(&two)).unwrap().into();
            assert!(api.find_file(&sha256(&two)).await.unwrap().is_none());
            let infos = infos_of("two.jpg", &two, Default::default());
            let sealed = record::SealedFile::new(&keys, &infos, None).unwrap();
            let (infos, body) = sealed.unwrap().upload(pieces(&two));
            let error = api.upload_media(&infos, body, |_, _| {}).await.unwrap_err();
            assert_eq!(error.kind(), crate::ErrorKind::MalformedResponse, "{error}");
        }

        // The hash of the second on the first.
        vault.state().medias[0]["md5"] = record::keyed_hash(&keys, &sha256(&two)).unwrap().into();
        assert!(api.find_file(&sha256(&two)).await.unwrap().is_none());
        for refused in [false, true] {
            vault.state().duplicates_refused = refused;
            let error = again("two.jpg", &two).await.unwrap_err();
            assert_eq!(error.kind(), crate::ErrorKind::MalformedResponse, "{error}");
        }
    }

    #[tokio::test]
    async fn a_change_keeps_what_another_device_changed_meanwhile() {
        let ring = ring(false);
        let vault = Vault::new(&ring);
        let data = file(10);
        let sent = infos_of("a.jpg", &data, Default::default());
        let media = vault.add(&ring, &sent, &data).await;
        let (api, _) = vault.api(&ring);
        let rename = |name: &str| MediaForUpdate {
            name: Some(name.to_owned()),
            ..Default::default()
        };
        // What another device makes of it.
        let before = vault.media(&media.id);
        let describe = MediaForUpdate {
            description: Some("At sea".into()),
            ..Default::default()
        };
        api.change_media(&media.id, &describe).await.unwrap();
        let other = vault.media(&media.id)["record"]
            .as_str()
            .unwrap()
            .to_owned();
        vault.state().medias[0] = before;

        vault.state().meanwhile = vec![other.clone()];
        let changed = api.change_media(&media.id, &rename("b.jpg")).await.unwrap();
        assert_eq!(changed.name, format!("{}.bin", media.id));
        let record = read_record(&ring, &vault.media(&media.id));
        assert_eq!(record["name"], "b.jpg");
        assert_eq!(record["description"], "At sea");
        assert_eq!(record["sha256"], sha256(&data));

        // It gives up when that never ends.
        vault.state().meanwhile = vec![other; 20];
        let error = api
            .change_media(&media.id, &rename("c.jpg"))
            .await
            .unwrap_err();
        assert!(matches!(error, Error::ChangedSinceRead { .. }), "{error}");
        assert_eq!(vault.state().meanwhile.len(), 20 - RECORD_TRIES as usize);
        vault.state().meanwhile.clear();

        // What is not in the record goes alone.
        let created = MediaForUpdate {
            created: Some(42),
            ..Default::default()
        };
        let revision = vault.media(&media.id)["recordRevision"].clone();
        api.change_media(&media.id, &created).await.unwrap();
        let after = vault.media(&media.id);
        assert_eq!(
            (&after["created"], &after["recordRevision"]),
            (&42.into(), &revision)
        );
    }

    #[tokio::test]
    async fn a_restored_library_is_not_changed_before_it_is_confirmed() {
        let ring = ring(true);
        let vault = Vault::new(&ring);
        let data = file(10);
        let sent = infos_of("a.jpg", &data, Default::default());
        let media = vault.add(&ring, &sent, &data).await;
        let (api, _) = vault.api(&ring);
        let former = crate::crypto::v2::OpenKeyring::create("former", "words", None).unwrap();
        let keys = LibraryKeys::of_keyring("lib", former);
        api.keys().set(keys, api.keys().times_forgotten()).unwrap();
        let created = MediaForUpdate {
            created: Some(42),
            ..Default::default()
        };
        let error = api.change_media(&media.id, &created).await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::KeyringNotConfirmed);
        assert_ne!(vault.media(&media.id)["created"], 42);
    }

    /// As the conversion does: read in clear, sent again in the second version.
    #[tokio::test]
    async fn a_file_of_the_first_version_is_replaced_by_one_of_the_second() {
        let ring = ring(true);
        let vault = Vault::new(&ring);
        let (api, _) = vault.api(&ring);
        let keys = api.keys().get().unwrap();
        let data = file(70_000);
        let name = keys.write_first_text("old.jpg").unwrap();
        vault.state().medias.push(serde_json::json!({
            "id": "old", "name": name, "type": "photo", "mimetype": "image/jpeg",
            "iv": base64::engine::general_purpose::STANDARD.encode([1; 16]),
            "md5": sha256(&data), "size": 70_016, "modified": 5, "created": 3, "lat": 1.5,
            "long": 2.5, "model": "Phone", "originalHash": "d41d8cd98f00b204e9800998ecf8427e",
        }));
        // Changed before, as a media of the first version.
        let rename = MediaForUpdate {
            name: Some("older.jpg".into()),
            ..Default::default()
        };
        let mut media = api.change_media("old", &rename).await.unwrap();
        assert!(crate::texts::is_first_version_text(&media.name));
        media.reveal(&keys);
        assert_eq!(media.name, "older.jpg");

        let hash = sha256(&data);
        let plain = || PlainFile {
            hash: &hash,
            size: data.len() as u64,
            thumb: Some(b"\xff\xd8 small"),
            chunks: pieces(&data),
        };
        let stale = Media {
            modified: Some(77),
            ..media.clone()
        };
        let error = api.replace_media_file(&stale, plain(), |_, _| {}).await;
        assert!(matches!(error, Err(Error::ChangedSinceRead { .. })));
        let mut replaced = (api.replace_media_file(&media, plain(), |_, _| {}).await).unwrap();
        assert_eq!((replaced.lat, replaced.iv.as_ref()), (None, None));
        let read = api.get_media(&replaced, &MediaFileQuery::default()).await;
        assert_eq!(read.unwrap(), data);
        assert_eq!(api.get_thumb(&replaced).await.unwrap(), b"\xff\xd8 small");
        replaced.reveal(&keys);
        assert_eq!(replaced.name, "older.jpg");
        assert_eq!((replaced.lat, replaced.long), (Some(1.5), Some(2.5)));
        assert_eq!(replaced.model.as_deref(), Some("Phone"));
        assert!(api.find_file(&hash).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_library_with_a_keyring_opens_with_its_passphrase_only() {
        let ring = ring(true);
        let (api, _) = Vault::new(&ring).api(&ring);
        api.clear_passphrase();
        let error = api
            .set_passphrase(vault::FIRST_PASSPHRASE)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::InvalidPassphrase);
        api.set_passphrase(vault::PASSPHRASE).await.unwrap();
        let keys = api.keys().get().unwrap();
        assert!(keys.ring().is_some() && keys.v1().is_some());
    }
}
