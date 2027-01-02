//! This device's adds to a library, listed with the server's ([`Uploads`]): files sent
//! from here ([`Uploads::send_files`]) and links the server downloads
//! ([`Uploads::add_link`]). The web app's `LibraryUploadStore` and `UploadDrop`, and
//! the phone app's `upload.ts`.
//!
//! A file goes in steps: [`UploadStatus::Waiting`] behind the others ([`AT_ONCE`] are
//! sent at once), [`UploadStatus::Preparing`] while it is read (its hash, asked of the
//! server: a file the library has is not sent, [`UploadStatus::Duplicate`], but made a
//! file of the title it was added on when it is of none), then
//! [`UploadStatus::Uploading`] as its bytes go, never whole in memory. The server's
//! events take it on from there with the same id (the `upload_id` sent).
//!
//! In an encrypted (`crypt`) library the server reads nothing of the file: what it
//! shows comes from here. The size of a photo and a thumbnail of [`THUMB_SIDE`]
//! (feature `photos`), and for a video what the app's [`VideoReader`] reads (its
//! duration, size and a frame). The file is encrypted as it is sent, with the
//! library's key and a new IV; its name, and the one in its origin, with the library's
//! text key. Durations are whole seconds ([`duration_seconds`]): the server's unit for
//! every media.
//!
//! What the app knows of a file goes with it ([`SentFile`], [`Uploads::send_with`]):
//! all of it in an encrypted library, only what the server cannot read from the file
//! elsewhere ([`FileInfos`]).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, UNIX_EPOCH};

use base64::Engine as _;
use tokio::sync::Semaphore;

use super::{Shared, Upload, UploadStatus, Uploads, forget_ended, lock};
use crate::app::ServerCopy;
use crate::app::filter::{MediaFilter, Relation};
use crate::app::hash::file_hash;
use crate::error::{Error, Result};
use crate::library::{LibraryApi, MediaItem, UploadFile};
use crate::mirror::Action;
use crate::mirror::runtime::{Task, blocking, spawn};
use crate::record::SealedFile;
use crate::transport::BoxStream;
use crate::types::Relations;
use crate::types::media::{
    DEFAULT_MIME, FileEpisode, FileType, MediaForUpdate, MediaItemReference,
};
use crate::types::progress::RsProgressType;
use rs_plugin_common_interfaces::RsLink;
use rs_plugin_common_interfaces::domain::media::UploadProgressMessage;
use rs_plugin_common_interfaces::request::{RsGroupDownload, RsRequest};

/// How many files are read and sent at once; the others wait.
pub const AT_ONCE: usize = 2;

/// The longer side of the thumbnail made here for an encrypted library, in pixels (the
/// web and phone apps' 300).
pub const THUMB_SIDE: u32 = 300;

/// The JPEG quality of that thumbnail.
#[cfg(feature = "photos")]
const THUMB_QUALITY: u8 = 80;

/// The bytes read at a time: hashed, then sent.
const CHUNK: usize = 1024 * 1024;

/// The listener is told a file's progress at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// How many canceled adds are remembered, their late events ignored.
const CANCELED_KEPT: usize = 64;

/// Extensions of the files systems and cameras leave beside photos, never sent (the
/// web app's list).
const SKIPPED_EXTENSIONS: &[&str] = &["ds_store", "ithmb", "thm", "ini", "json"];

/// What an add goes with: its library, and a title or the filter of the grid it was
/// dropped on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UploadTarget {
    pub library: String,
    /// The movie its file is of (a movie's page).
    pub movie: Option<String>,
    /// The episode its file is of (an episode's page): the series id, season and
    /// number.
    pub episode: Option<FileEpisode>,
    /// The book its file is of (a book's page).
    pub book: Option<String>,
    /// Tags it gets (the grid's filter). A link's are not kept: the server takes only
    /// people and titles from a download.
    pub tags: Vec<String>,
    /// People it gets (the grid's filter).
    pub people: Vec<String>,
}

impl UploadTarget {
    /// Adds to `library`, with nothing else.
    pub fn library(library: impl Into<String>) -> Self {
        UploadTarget {
            library: library.into(),
            ..Default::default()
        }
    }

    /// Adds to `library`, with the tags and people `filter` requires: what a grid shows
    /// (its series are not kept: an album's media is not an episode's).
    pub fn with_filter(library: impl Into<String>, filter: &MediaFilter) -> Self {
        let mut target = UploadTarget::library(library);
        for named in &filter.relations {
            match &named.relation {
                Relation::Tag(id) => target.tags.push(id.clone()),
                Relation::Person(id) => target.people.push(id.clone()),
                Relation::Serie(_) => {}
            }
        }
        target
    }

    /// The infos every file sent gets.
    fn infos(&self) -> MediaForUpdate {
        let references = |ids: &[String]| {
            (!ids.is_empty()).then(|| {
                (ids.iter())
                    .map(|id| MediaItemReference {
                        id: id.clone(),
                        conf: None,
                        model: None,
                    })
                    .collect()
            })
        };
        MediaForUpdate {
            movie: self.movie.clone(),
            book: self.book.clone(),
            add_series: self.episode.clone().map(|episode| vec![episode]),
            add_tags: references(&self.tags),
            add_people: references(&self.people),
            ..Default::default()
        }
    }

    /// `request`, of a link or a page, with what this target goes with: what it doesn't
    /// say stays the request's.
    fn complete(&self, request: RsRequest) -> RsRequest {
        let episode = self.episode.as_ref();
        let some = |list: &[String]| (!list.is_empty()).then(|| list.to_vec());
        RsRequest {
            movie: self.movie.clone().or(request.movie),
            albums: (episode.map(|episode| vec![episode.id.clone()])).or(request.albums),
            season: episode.map_or(request.season, |episode| episode.season),
            episode: episode.map_or(request.episode, |episode| episode.episode),
            // Only its id is read: a book has no season nor episode.
            book: (self.book.clone())
                .map(|id| FileEpisode {
                    id,
                    season: None,
                    episode: None,
                    episode_to: None,
                })
                .or(request.book),
            tags: some(&self.tags).or(request.tags),
            people: some(&self.people).or(request.people),
            ..request
        }
    }

    /// What makes `media` a file of the title added on: nothing without a title.
    fn links(&self, media: &str) -> Vec<Action> {
        let media = media.to_owned();
        let movie = self.movie.clone().map(|movie| Action::MediaMovie {
            media: media.clone(),
            movie,
        });
        let episode = (self.episode.clone()).map(|episode| Action::MediaAddSeries {
            media: media.clone(),
            series: vec![episode],
        });
        let book = (self.book.clone()).map(|book| Action::MediaBook { media, book });
        movie.into_iter().chain(episode).chain(book).collect()
    }
}

/// A video as the app's [`VideoReader`] reads it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoInfo {
    /// Its length in seconds.
    pub duration: Option<f64>,
    /// Its picture's size, as it shows (turned by its rotation).
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// A frame for its thumbnail: an image file's bytes (JPEG, PNG...), scaled down here.
    pub frame: Option<Vec<u8>>,
}

/// Reads a video on this device, for an encrypted library, where the server cannot:
/// the app gives it (a player library's, ffmpeg's), this crate decodes no video.
/// Called on a blocking thread; `None` when the file cannot be read.
pub trait VideoReader: Send + Sync {
    fn read(&self, path: &Path) -> Option<VideoInfo>;
}

/// What the app knows of a file it sends: a phone's photo library knows the date and the
/// position of a photo its exported copy may lack.
///
/// In a library that is not encrypted only the dates, the position and the origin are
/// sent: the server reads all the rest from the file, but neither the date nor the
/// position of a video, nor the date of a photo without EXIF. In an encrypted library
/// everything is sent, over what is read here of the file.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FileInfos {
    /// When it was taken, in Unix milliseconds. Else when it was modified.
    pub created: Option<i64>,
    /// When it was modified, in Unix milliseconds. Else the file's own date.
    pub modified: Option<i64>,
    /// Where it was taken, in degrees: sent when both are given.
    pub lat: Option<f64>,
    pub long: Option<f64>,
    /// What it is a copy of: a photo of a device by its platform, id and file name (sent
    /// encrypted to an encrypted library).
    pub origin: Option<RsLink>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// A video's length in whole seconds, never milliseconds.
    pub duration: Option<u64>,
    /// The EXIF orientation, 1 to 8.
    pub orientation: Option<u8>,
    /// The camera: its make, then its model.
    pub model: Option<String>,
    /// The focal length in millimeters.
    pub focal: Option<u64>,
    pub iso: Option<u64>,
    pub f_number: Option<f64>,
    /// The exposure time in seconds, as the server writes it: `1/250`, `2`.
    pub sspeed: Option<String>,
    pub color_space: Option<String>,
    /// The name of its colour profile.
    pub icc: Option<String>,
}

impl FileInfos {
    /// Puts in `info` what goes with a file in any library, `modified` being the file's
    /// own date. Without both halves there is no position: none is made up.
    fn fill(&self, info: &mut MediaForUpdate, modified: Option<i64>) {
        info.modified = self.modified.or(modified);
        info.created = self.created.or(info.modified);
        if let (Some(lat), Some(long)) = (self.lat, self.long) {
            info.lat = Some(lat);
            info.long = Some(long);
        }
        info.origin = self.origin.clone();
    }

    /// Puts in `info` the rest, for an encrypted library, `read` being what was read
    /// here of the file.
    fn fill_encrypted(&self, info: &mut MediaForUpdate, read: &ReadHere) {
        // One size or the other: never a side of each.
        (info.width, info.height) = match (self.width, self.height) {
            (Some(width), Some(height)) => (Some(width), Some(height)),
            _ => (read.width, read.height),
        };
        info.mp = (info.width.zip(info.height))
            .map(|(width, height)| (u64::from(width) * u64::from(height) / 1_000_000) as u32);
        info.duration = self.duration.or(read.duration);
        info.orientation = self.orientation;
        info.model = self.model.clone();
        info.focal = self.focal;
        info.iso = self.iso;
        info.f_number = self.f_number;
        info.sspeed = self.sspeed.clone();
        info.color_space = self.color_space.clone();
        info.icc = self.icc.clone();
    }
}

/// A file to send, with what the app knows of it ([`Uploads::send_with`]).
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SentFile {
    pub path: PathBuf,
    /// The name it gets in the library: the path's by default, which a copy made for
    /// the send may not have.
    pub name: Option<String>,
    /// Its type: read from the name's extension by default ([`mime_of`]).
    pub mimetype: Option<String>,
    pub infos: FileInfos,
    /// A picture for its thumbnail, an image file's bytes (JPEG, PNG...) scaled down
    /// here (feature `photos`): a book's cover. Only an encrypted library's: elsewhere
    /// the server makes the thumbnail from the file. It replaces the one read here of a
    /// photo or a video.
    pub thumbnail: Option<Vec<u8>>,
}

impl SentFile {
    /// The file at `path`, with nothing else known of it.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        SentFile {
            path: path.into(),
            ..Default::default()
        }
    }

    /// The name it gets in the library.
    pub(crate) fn name(&self) -> String {
        (self.name.clone().filter(|name| !name.is_empty()))
            .or_else(|| (self.path.file_name()).map(|name| name.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "file".to_owned())
    }
}

/// Whether a file is left out of a send: what systems and cameras leave beside photos
/// (`.DS_Store`, `.THM`, `.json` sidecars...).
pub fn skipped(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let name = name.to_lowercase();
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    SKIPPED_EXTENSIONS.contains(&extension)
}

/// The type of a file, from its name's extension; `application/octet-stream` when
/// unknown.
pub fn mime_of(name: &str) -> &'static str {
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    match extension.to_lowercase().as_str() {
        "jpg" | "jpeg" | "jfif" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "dng" => "image/x-adobe-dng",
        "cr2" => "image/x-canon-cr2",
        "cr3" => "image/x-canon-cr3",
        "nef" => "image/x-nikon-nef",
        "arw" => "image/x-sony-arw",
        "raf" => "image/x-fuji-raf",
        "orf" => "image/x-olympus-orf",
        "rw2" => "image/x-panasonic-rw2",
        "mp4" => "video/mp4",
        "m4v" => "video/x-m4v",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "wmv" => "video/x-ms-wmv",
        "3gp" => "video/3gpp",
        "mts" | "m2ts" | "ts" => "video/mp2t",
        "flv" => "video/x-flv",
        "mpg" | "mpeg" => "video/mpeg",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "pdf" => "application/pdf",
        "epub" => "application/epub+zip",
        "cbz" => "application/vnd.comicbook+zip",
        "cbr" => "application/vnd.comicbook-rar",
        "zip" => "application/zip",
        "rar" => "application/vnd.rar",
        "7z" => "application/x-7z-compressed",
        "srt" => "application/x-subrip",
        "vtt" => "text/vtt",
        _ => DEFAULT_MIME,
    }
}

/// The kind of a file of type `mime`, as an encrypted library stores it (the server
/// reads it from the file elsewhere).
pub fn kind_of(mime: &str) -> FileType {
    if mime.starts_with("image/") {
        FileType::Photo
    } else if mime.starts_with("video/") {
        FileType::Video
    } else if matches!(
        mime,
        "application/pdf"
            | "application/epub+zip"
            | "application/vnd.comicbook+zip"
            | "application/vnd.comicbook-rar"
    ) {
        FileType::Book
    } else if matches!(
        mime,
        "application/zip" | "application/vnd.rar" | "application/x-7z-compressed"
    ) {
        FileType::Archive
    } else {
        FileType::Other
    }
}

/// A duration as a media stores it: whole seconds, rounded, at least 1 for a clip that
/// lasts. Never milliseconds: a phone app once sent them, and clips of a few seconds
/// showed hours long. `None` for none, or a length that is not a number.
pub fn duration_seconds(seconds: f64) -> Option<u64> {
    (seconds.is_finite() && seconds > 0.0).then(|| (seconds.round() as u64).max(1))
}

/// This device's adds under way, in [`Shared`].
pub(super) struct Sending {
    /// Lets [`AT_ONCE`] files be read and sent at once.
    gate: Arc<Semaphore>,
    /// The task of each add under way, by id, with its run: a task ending takes out
    /// its own run only, not one started after it for the same add.
    tasks: Mutex<HashMap<String, (u64, Task)>>,
    runs: AtomicU64,
    /// The link added as each id until the server ends it: its library and request,
    /// with the files to choose from once the server asked.
    links: Mutex<HashMap<String, (String, RsRequest)>>,
    /// Adds canceled lately: the events still on their way are ignored.
    canceled: Mutex<VecDeque<String>>,
    reader: Mutex<Option<Arc<dyn VideoReader>>>,
    /// When the listener was last told a progress.
    told: Mutex<Option<Instant>>,
    /// The tokio runtime the uploads were made in, for the files read: the app's own
    /// [`Runtime`](crate::mirror::runtime::Runtime) may not be tokio. Outside one, they
    /// are read on the task's thread.
    runtime: Option<tokio::runtime::Handle>,
}

impl Default for Sending {
    fn default() -> Self {
        Sending {
            gate: Arc::new(Semaphore::new(AT_ONCE)),
            tasks: Mutex::default(),
            runs: AtomicU64::new(0),
            links: Mutex::default(),
            canceled: Mutex::default(),
            reader: Mutex::default(),
            told: Mutex::default(),
            runtime: tokio::runtime::Handle::try_current().ok(),
        }
    }
}

impl Sending {
    pub(super) fn abort_all(&self) {
        for (_, (_, task)) in lock(&self.tasks).drain() {
            task.abort();
        }
    }

    /// Reads an event before it is listed: `None` for an add canceled here (a late
    /// event would list it again, never to end), else whether it is a link added here.
    /// A link asking for a file to choose keeps the files (the server's event holds
    /// nothing else: the link is sent again as it was, with one chosen); a link ended
    /// is forgotten.
    pub(super) fn heard(&self, message: &UploadProgressMessage) -> Option<bool> {
        let id = &message.progress.id;
        if lock(&self.canceled).contains(id) {
            return None;
        }
        let mut links = lock(&self.links);
        let link = links.contains_key(id);
        match &message.progress.kind {
            RsProgressType::NeedFileSelection(request) => {
                if let Some((_, kept)) = links.get_mut(id) {
                    kept.files = request.files.clone();
                }
            }
            RsProgressType::Finished | RsProgressType::Duplicate(_) | RsProgressType::Failed(_) => {
                links.remove(id);
            }
            _ => {}
        }
        Some(link)
    }

    /// Forgets the links no longer listed.
    pub(super) fn forget_links(&self, list: &[Upload]) {
        lock(&self.links).retain(|id, _| list.iter().any(|u| &u.id == id));
    }

    /// Stops the task of `id`, if it runs.
    fn stop(&self, id: &str) {
        if let Some((_, task)) = lock(&self.tasks).remove(id) {
            task.abort();
        }
    }

    /// A new run, for [`Self::start`] and [`Self::ended`].
    fn run(&self) -> u64 {
        self.runs.fetch_add(1, Ordering::Relaxed)
    }

    /// Takes out the task of `id` once `run` ended, unless another replaced it.
    fn ended(&self, id: &str, run: u64) {
        let mut tasks = lock(&self.tasks);
        if tasks.get(id).is_some_and(|(kept, _)| *kept == run) {
            tasks.remove(id);
        }
    }
}

/// How a file's send ended.
enum Sent {
    Added(String),
    Duplicate(String),
}

impl Uploads {
    /// Gives the reader of videos for encrypted libraries. Without one, a video sent
    /// there has no duration, size or thumbnail.
    pub fn set_video_reader(&self, reader: Arc<dyn VideoReader>) {
        *lock(&self.shared.sending.reader) = Some(reader);
    }

    /// Sends files of this device to `target`'s library: folders with every file in
    /// them, files left out by [`skipped`] excepted. Each is listed at once
    /// ([`UploadStatus::Waiting`]), folders once read.
    pub fn send_files(&self, target: UploadTarget, paths: Vec<PathBuf>) {
        let weak = Arc::downgrade(&self.shared);
        let runtime = self.shared.sending.runtime.clone();
        let future = async move {
            let Ok(files) = blocking(runtime.as_ref(), move || files_in(paths)).await else {
                return;
            };
            let Some(shared) = weak.upgrade() else {
                return;
            };
            for (path, length) in files {
                shared.add_file(&target, SentFile::new(path), Some(length));
            }
            shared.tell();
        };
        spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
    }

    /// Sends files with what the app knows of them ([`SentFile`]), as
    /// [`Self::send_files`] does: each is one file, listed at once.
    pub fn send_with(&self, target: UploadTarget, files: Vec<SentFile>) {
        for file in files {
            self.shared.add_file(&target, file, None);
        }
        self.shared.tell();
    }

    /// Has the server download `url` into `target`'s library, with its plugins (a
    /// site's post, a file host...) or as a plain file. Listed at once; when the link
    /// holds several files the server asks which ([`UploadStatus::ChooseFile`],
    /// [`Uploads::choose_file`]). An encrypted library takes no link (its server cannot
    /// write it): it fails at once.
    pub fn add_link(&self, target: UploadTarget, url: &str) {
        let url = url.trim();
        if url.is_empty() {
            return;
        }
        let download = RsGroupDownload {
            requests: vec![RsRequest::from_url(url)],
            ..Default::default()
        };
        self.add_download(target, download);
    }

    /// Has the server add `download` to `target`'s library, as [`Self::add_link`] does a
    /// link: one request, or several as one album (`group`). The id it is listed by;
    /// without a request, nothing is. The server follows an album by its first request: a
    /// virtual library, which has no album, adds the others apart, each told on its own.
    pub fn add_download(&self, target: UploadTarget, mut download: RsGroupDownload) -> String {
        let id = new_id();
        for request in &mut download.requests {
            *request = target.complete(std::mem::take(request));
        }
        let Some(first) = download.requests.first_mut() else {
            return id;
        };
        first.upload_id = Some(id.clone());
        let name = (download.group_filename.clone().filter(|_| download.group))
            .unwrap_or_else(|| link_name(&first.url));
        let upload = local(&id, &target.library, name, UploadStatus::Downloading);
        lock(&self.shared.list).push(upload);
        self.download(id.clone(), target.library, download);
        self.shared.tell();
        id
    }

    /// Chooses the file of a link that holds several ([`UploadStatus::ChooseFile`]):
    /// `file`, one of [`Upload::files`], or all of them when `None`, each its own add,
    /// whose ids are returned.
    pub fn choose_file(&self, id: &str, file: Option<&str>) -> Vec<String> {
        let mut added = Vec::new();
        let Some((library, request)) = lock(&self.shared.sending.links).remove(id) else {
            return added;
        };
        self.shared.sending.stop(id);
        match file {
            Some(file) => {
                let request = RsRequest {
                    selected_file: Some(file.to_owned()),
                    upload_id: Some(id.to_owned()),
                    files: None,
                    ..request
                };
                let mut list = lock(&self.shared.list);
                if let Some(upload) = list.iter_mut().find(|u| u.id == id) {
                    upload.status = UploadStatus::Downloading;
                    upload.filename = file.to_owned();
                    upload.files.clear();
                    // The server gives the media of the file chosen anew.
                    upload.media = None;
                    upload.update();
                }
                drop(list);
                self.download(id.to_owned(), library, alone(request));
            }
            None => {
                lock(&self.shared.list).retain(|u| u.id != id);
                for file in request.files.iter().flatten() {
                    let id = new_id();
                    let one = RsRequest {
                        selected_file: Some(file.name.clone()),
                        upload_id: Some(id.clone()),
                        files: None,
                        ..request.clone()
                    };
                    let upload = local(&id, &library, file.name.clone(), UploadStatus::Downloading);
                    lock(&self.shared.list).push(upload);
                    added.push(id.clone());
                    self.download(id, library.clone(), alone(one));
                }
            }
        }
        self.shared.tell();
        added
    }

    /// Stops an add of this device and takes it out of the list: a file waiting, read
    /// or sent (the server drops what it got). A link the server downloads goes on
    /// there.
    pub fn cancel(&self, id: &str) {
        let sending = &self.shared.sending;
        sending.stop(id);
        lock(&sending.links).remove(id);
        let mut canceled = lock(&sending.canceled);
        canceled.push_back(id.to_owned());
        if canceled.len() > CANCELED_KEPT {
            canceled.pop_front();
        }
        drop(canceled);
        lock(&self.shared.list).retain(|u| u.id != id);
        self.shared.tell();
    }

    /// Hands `download` to the server as `id`: its events follow it from there.
    fn download(&self, id: String, library: String, download: RsGroupDownload) {
        // An album has no file to choose, and keeps its own name: the server's is its zip's.
        if let [request] = download.requests.as_slice()
            && !download.group
        {
            lock(&self.shared.sending.links).insert(id.clone(), (library.clone(), request.clone()));
        }
        let weak = Arc::downgrade(&self.shared);
        let task_id = id.clone();
        let run = self.shared.sending.run();
        let future = async move {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            let api = api(&shared.copy, &library);
            // Not kept while the server answers: closing the uploads stops it.
            drop(shared);
            let result = match api {
                // The server refuses it in the background, without an event.
                Ok(api) if api.is_encrypted() => Err(Error::Forbidden {
                    message: "an encrypted library takes no link: its server cannot write it"
                        .to_owned(),
                    path: None,
                }),
                Ok(api) => api.download_medias_in_background(&download).await,
                Err(error) => Err(error),
            };
            let Some(shared) = weak.upgrade() else {
                return;
            };
            if result.is_err() {
                lock(&shared.sending.links).remove(&id);
            }
            let mut list = lock(&shared.list);
            if let Some(upload) = list.iter_mut().find(|u| u.id == id) {
                match result {
                    Ok(medias) => {
                        if upload.media.is_none() {
                            upload.media = medias.into_iter().next();
                        }
                    }
                    Err(error) => {
                        upload.status = UploadStatus::Failed(error.to_string());
                        upload.update();
                    }
                }
            }
            drop(list);
            shared.sending.ended(&id, run);
            shared.tell();
        };
        let task = Box::pin(future);
        self.shared.sending.start(&self.shared, task_id, run, task);
    }
}

impl Sending {
    /// Runs an add's task as `run`, kept by `id` to cancel it.
    fn start(
        &self,
        shared: &Shared,
        id: String,
        run: u64,
        future: impl Future<Output = ()> + Send + 'static,
    ) {
        // Held while it starts: the task takes itself out when it ends, after this.
        let mut tasks = lock(&self.tasks);
        let task = spawn(shared.copy.runtime().as_ref(), Box::pin(future));
        tasks.insert(id, (run, task));
    }
}

impl Shared {
    /// Lists `file`, of `length` bytes when known, and starts its send.
    fn add_file(self: &Arc<Self>, target: &UploadTarget, file: SentFile, length: Option<u64>) {
        let id = new_id();
        let mut upload = local(&id, &target.library, file.name(), UploadStatus::Waiting);
        upload.total = length;
        upload.update();
        lock(&self.list).push(upload);
        self.send(target, id, Given::File(Box::new(file)));
    }

    /// Lists a file this device downloads as `name`, and starts it. The id it is listed by.
    #[cfg(feature = "http")]
    pub(super) fn add_fetch(
        self: &Arc<Self>,
        target: &UploadTarget,
        name: String,
        link: super::fetch::Fetch,
    ) -> String {
        let id = new_id();
        lock(&self.list).push(local(&id, &target.library, name, UploadStatus::Waiting));
        self.send(target, id.clone(), Given::Link(link));
        id
    }

    fn send(self: &Arc<Self>, target: &UploadTarget, id: String, given: Given) {
        let run = self.sending.run();
        let task = send_one(Arc::downgrade(self), id.clone(), run, target.clone(), given);
        self.sending.start(self, id, run, task);
    }
}

/// A request by itself.
fn alone(request: RsRequest) -> RsGroupDownload {
    RsGroupDownload {
        requests: vec![request],
        ..Default::default()
    }
}

/// An add of this device, as listed before the server tells of it.
fn local(id: &str, library: &str, filename: String, status: UploadStatus) -> Upload {
    let mut upload = Upload {
        id: id.to_owned(),
        library: library.to_owned(),
        filename,
        status,
        media: None,
        current: None,
        total: None,
        remaining: None,
        status_text: String::new(),
        progress: None,
        sent_here: true,
        files: Vec::new(),
    };
    upload.update();
    upload
}

/// What an add sends.
enum Given {
    File(Box<SentFile>),
    /// Downloaded first.
    #[cfg(feature = "http")]
    Link(super::fetch::Fetch),
}

/// Sends what is `given` as `id`.
async fn send_given(
    shared: &Weak<Shared>,
    id: &str,
    target: &UploadTarget,
    given: Given,
) -> Result<Sent> {
    #[cfg(feature = "http")]
    let (file, _kept) = match given {
        Given::File(file) => (*file, None),
        Given::Link(link) => {
            let runtime = (shared.upgrade()).and_then(|shared| shared.sending.runtime.clone());
            let got = crate::mirror::runtime::within(runtime, link.get(shared, id)).await;
            let (file, kept) = got.unwrap_or_else(|| Err(super::fetch::not_downloaded()))?;
            (file, Some(kept))
        }
    };
    #[cfg(not(feature = "http"))]
    let Given::File(file) = given;
    set_status(shared, id, UploadStatus::Preparing);
    send_file(shared, id, target, &file).await
}

/// Reads, then sends one file, once its turn comes.
async fn send_one(shared: Weak<Shared>, id: String, run: u64, target: UploadTarget, given: Given) {
    let gate = match shared.upgrade() {
        Some(shared) => Arc::clone(&shared.sending.gate),
        None => return,
    };
    let Ok(_turn) = gate.acquire_owned().await else {
        return;
    };
    let result = send_given(&shared, &id, &target, given).await;
    let Some(shared) = shared.upgrade() else {
        return;
    };
    let mut list = lock(&shared.list);
    if let Some(upload) = list.iter_mut().find(|u| u.id == id) {
        match result {
            // The server's events may have ended it already: a duplicate it found, or
            // added (an older server's event names no media: the answer does).
            Ok(Sent::Added(media)) if !upload.status.ended() => {
                upload.status = UploadStatus::Added;
                upload.media = Some(media);
            }
            Ok(Sent::Added(media)) => {
                if upload.status == UploadStatus::Added && upload.media.is_none() {
                    upload.media = Some(media);
                }
            }
            Ok(Sent::Duplicate(media)) => {
                upload.status = UploadStatus::Duplicate(media.clone());
                upload.media = Some(media);
            }
            Err(error) => upload.status = UploadStatus::Failed(error.to_string()),
        }
        upload.remaining = None;
        upload.update();
    }
    forget_ended(&mut list);
    drop(list);
    shared.sending.ended(&id, run);
    shared.tell();
}

/// Reads `file` and sends it as `id`.
async fn send_file(
    shared: &Weak<Shared>,
    id: &str,
    target: &UploadTarget,
    file: &SentFile,
) -> Result<Sent> {
    let (sender, copy) = {
        let shared = shared.upgrade().ok_or_else(gone)?;
        let reader = lock(&shared.sending.reader).clone();
        let runtime = shared.sending.runtime.clone();
        let sender = FileSender::new(&shared.copy, &target.library, reader, runtime)?;
        (sender, shared.copy.clone())
    };
    let (info, body) = match sender.read(file, id, target.infos()).await? {
        FileRead::There(media) => {
            let id = media.item.id.clone();
            link_there(&copy, &sender.api, target, &id, Some(*media)).await?;
            return Ok(Sent::Duplicate(id));
        }
        FileRead::New(info, body) => (info, body),
    };
    let progress_of = shared.clone();
    let progress_id = id.to_owned();
    let sent = (sender.api).upload_media(&info, body, move |current, total| {
        let status = UploadStatus::Uploading;
        moved(&progress_of, &progress_id, status, current, Some(total));
    });
    match sent.await {
        // The server answers a file another device added since its hash was asked as if
        // it were this one, without its title: linked then. When that fails, so does the
        // add: sent again, the file is found by its hash and linked.
        Ok(media) => {
            link_there(&copy, &sender.api, target, &media.id, None).await?;
            Ok(Sent::Added(media.id))
        }
        // Said as such by an older server.
        Err(Error::Duplicate { id, .. }) => {
            link_there(&copy, &sender.api, target, &id, None).await?;
            Ok(Sent::Duplicate(id))
        }
        Err(error) => Err(error),
    }
}

/// Makes a media the library has already, `id`, a file of the title `target` adds to,
/// when it is of no title yet: else it stays where it is. Queued, so it is sent even
/// after the app was closed. `media` is what the server answered of it, if it did.
async fn link_there(
    copy: &ServerCopy,
    api: &LibraryApi,
    target: &UploadTarget,
    id: &str,
    media: Option<MediaItem>,
) -> Result<()> {
    let links = target.links(id);
    if links.is_empty() {
        return Ok(());
    }
    let relations = relations_of(api, id, media).await?;
    let queued = copy.actions(Some(&target.library));
    let linked =
        has_title(&relations) || queued.iter().any(|queued| gives_title(&queued.action, id));
    if linked {
        return Ok(());
    }
    copy.queue(&target.library, links).await
}

/// What the media `id` is linked to: as `media` says, else asked of the server.
pub(crate) async fn relations_of(
    api: &LibraryApi,
    id: &str,
    media: Option<MediaItem>,
) -> Result<Relations> {
    if let Some(relations) = media.and_then(|media| media.relations) {
        return Ok(relations);
    }
    let media = api.get_media_metadata(id).await?;
    Ok(media.and_then(|media| media.relations).unwrap_or_default())
}

/// Whether a media with `relations` is of a title: a movie, a book or an episode. An
/// album is not one.
fn has_title(relations: &Relations) -> bool {
    let some = |ids: &Option<Vec<String>>| ids.as_ref().is_some_and(|ids| !ids.is_empty());
    some(&relations.movies)
        || some(&relations.books)
        || (relations.series.iter().flatten()).any(|serie| serie.episode.is_some())
}

/// Whether `action`, still to send, makes `media` a file of a title.
fn gives_title(action: &Action, media: &str) -> bool {
    match action {
        Action::MediaMovie { media: of, .. } | Action::MediaBook { media: of, .. } => of == media,
        Action::MediaAddSeries { media: of, series } => {
            of == media && series.iter().any(|serie| serie.episode.is_some())
        }
        _ => false,
    }
}

/// What the files of one library are read and sent with.
pub(crate) struct FileSender {
    pub(crate) api: LibraryApi,
    reader: Option<Arc<dyn VideoReader>>,
    /// The tokio runtime files are read on; without one, on the calling thread.
    runtime: Option<tokio::runtime::Handle>,
}

/// A file read before it is sent.
pub(crate) enum FileRead {
    /// The library has a file with its hash: this media, with its relations. There is
    /// nothing to send.
    There(Box<MediaItem>),
    /// What to send: its infos and its bytes, encrypted for an encrypted library.
    New(Box<MediaForUpdate>, UploadFile),
}

impl FileSender {
    /// Fails when the server is not connected.
    pub(crate) fn new(
        copy: &ServerCopy,
        library: &str,
        reader: Option<Arc<dyn VideoReader>>,
        runtime: Option<tokio::runtime::Handle>,
    ) -> Result<FileSender> {
        Ok(FileSender {
            api: api(copy, library)?,
            reader,
            runtime,
        })
    }

    /// Reads `file` to send it as `upload_id`: its hash first, asked of the server,
    /// then what goes with it, over `infos`.
    pub(crate) async fn read(
        &self,
        file: &SentFile,
        upload_id: &str,
        infos: MediaForUpdate,
    ) -> Result<FileRead> {
        let (api, path) = (&self.api, file.path.as_path());
        let runtime = self.runtime.clone();
        let metadata = on_disk(runtime.as_ref(), path, |path| std::fs::metadata(path)).await?;
        let length = metadata.len();
        let name = file.name();
        let mime = match &file.mimetype {
            Some(mime) if !mime.is_empty() => mime.as_str(),
            _ => mime_of(&name),
        };
        // Unknown, the server guesses it from the name.
        let known = (mime != DEFAULT_MIME).then_some(mime);
        let hash = on_disk(runtime.as_ref(), path, file_hash).await?;
        if let Some(media) = api.find_file(&hash).await? {
            return Ok(FileRead::There(Box::new(media)));
        }
        let modified = (metadata.modified().ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|since| since.as_millis() as i64);
        let mut info = MediaForUpdate {
            name: Some(name.clone()),
            mimetype: known.map(str::to_owned),
            size: Some(length),
            md5: Some(hash),
            upload_id: Some(upload_id.to_owned()),
            ..infos
        };
        file.infos.fill(&mut info, modified);
        let opened = on_disk(runtime.as_ref(), path, |path| std::fs::File::open(path)).await?;
        if !api.is_encrypted() {
            let body = UploadFile {
                filename: name,
                mime: known.unwrap_or_default().to_owned(),
                thumb: None,
                length,
                chunks: plain_chunks(runtime, opened),
            };
            return Ok(FileRead::New(Box::new(info), body));
        }
        // Both now: a library locked while the file is read still gets it, encrypted.
        let keys = api.keys().get()?;
        let kind = kind_of(mime);
        let reader = self.reader.clone();
        let mut read = read_here(runtime.clone(), path.to_owned(), kind.clone(), reader).await;
        if let Some(picture) = file.thumbnail.clone() {
            let scaled = blocking(runtime.as_ref(), move || thumbnail(&picture)).await;
            let scaled = scaled.ok().flatten().map(|(_, jpeg)| jpeg);
            read.thumb = scaled.or(read.thumb);
        }
        info.kind = Some(kind);
        file.infos.fill_encrypted(&mut info, &read);
        // The server can't guess it from this name.
        info.mimetype = Some(mime.to_owned());
        if let Some(sealed) = SealedFile::new(&keys, &info, read.thumb.as_deref())? {
            let (info, body) = sealed.upload(plain_chunks(runtime, opened));
            return Ok(FileRead::New(Box::new(info), body));
        }
        info.mimetype = known.map(str::to_owned);
        let first = keys.v1().ok_or(crate::crypto::v2::Error::WrongKey)?;
        let iv = redseat_crypto::random_iv()?;
        let thumb = read.thumb.unwrap_or_default();
        let sent = redseat_crypto::estimated_encrypted_size(length, thumb.len() as u64, 0);
        info.iv = Some(base64::engine::general_purpose::STANDARD.encode(iv));
        info.thumbsize = (!thumb.is_empty())
            .then(|| redseat_crypto::cbc_encrypted_size(thumb.len() as u64) as usize);
        // A media's size there is its encrypted data's, after the header and thumbnail.
        info.size = Some(match length {
            0 => 0,
            length => redseat_crypto::cbc_encrypted_size(length),
        });
        let encrypted_name = keys.write_first_text(&name)?;
        info.name = Some(encrypted_name.clone());
        // Never left out: without it, another device's photo with the same id would be
        // taken for this one.
        if let Some(file) = info.origin.as_mut().and_then(|origin| origin.file.as_mut()) {
            *file = keys.write_first_text(file)?;
        }
        let thumb = (!thumb.is_empty()).then_some((thumb.as_slice(), "image/jpeg"));
        let encryptor =
            redseat_crypto::FileEncryptor::new(&first.file, &iv, Some(mime), thumb, None)?;
        let body = UploadFile {
            filename: encrypted_name,
            mime: known.unwrap_or_default().to_owned(),
            thumb: None,
            length: sent,
            chunks: encrypted_chunks(runtime, opened, encryptor),
        };
        Ok(FileRead::New(Box::new(info), body))
    }
}

/// What is read here of a file for an encrypted library.
#[derive(Default)]
struct ReadHere {
    width: Option<u32>,
    height: Option<u32>,
    duration: Option<u64>,
    /// A JPEG of [`THUMB_SIDE`].
    thumb: Option<Vec<u8>>,
}

/// Reads a photo's size and thumbnail, or a video's with `reader`, on a blocking
/// thread. Nothing when it cannot be read: the file is sent all the same.
async fn read_here(
    runtime: Option<tokio::runtime::Handle>,
    path: PathBuf,
    kind: FileType,
    reader: Option<Arc<dyn VideoReader>>,
) -> ReadHere {
    let work = move || match kind {
        FileType::Photo => read_photo(&path),
        FileType::Video => {
            let Some(video) = reader.and_then(|reader| reader.read(&path)) else {
                return ReadHere::default();
            };
            ReadHere {
                width: video.width,
                height: video.height,
                duration: video.duration.and_then(duration_seconds),
                thumb: video
                    .frame
                    .as_deref()
                    .and_then(|frame| thumbnail(frame).map(|(_, jpeg)| jpeg)),
            }
        }
        _ => ReadHere::default(),
    };
    blocking(runtime.as_ref(), work).await.unwrap_or_default()
}

/// A photo's size and thumbnail.
fn read_photo(path: &Path) -> ReadHere {
    let Ok(bytes) = std::fs::read(path) else {
        return ReadHere::default();
    };
    match thumbnail(&bytes) {
        Some(((width, height), jpeg)) => ReadHere {
            width: Some(width),
            height: Some(height),
            duration: None,
            thumb: Some(jpeg),
        },
        None => ReadHere::default(),
    }
}

/// The size an image shows at (turned by its orientation), and a JPEG of it scaled
/// down to [`THUMB_SIDE`]. Decoded whole: the size sent is the file's own, the server
/// cannot read it (every decoder holds the whole image before scaling it anyway).
#[cfg(feature = "photos")]
fn thumbnail(bytes: &[u8]) -> Option<((u32, u32), Vec<u8>)> {
    use crate::app::photos::{DecodeOptions, PixelLayout, decode, encode_jpeg};

    let whole = DecodeOptions {
        layout: PixelLayout::Rgba,
        max_side: u32::MAX,
        max_pixels: u64::MAX,
    };
    let photo = decode(bytes, &whole).ok()?;
    let size = (photo.width, photo.height);
    let small = photo.scale_down(THUMB_SIDE, u64::from(THUMB_SIDE) * u64::from(THUMB_SIDE));
    Some((size, encode_jpeg(&small, THUMB_QUALITY).ok()?))
}

/// Without feature `photos`, no image is decoded.
#[cfg(not(feature = "photos"))]
fn thumbnail(_bytes: &[u8]) -> Option<((u32, u32), Vec<u8>)> {
    None
}

/// `work` on the file at `path`, on a blocking thread of `runtime`.
async fn on_disk<T: Send + 'static>(
    runtime: Option<&tokio::runtime::Handle>,
    path: &Path,
    work: impl FnOnce(&Path) -> std::io::Result<T> + Send + 'static,
) -> Result<T> {
    let path = path.to_owned();
    (blocking(runtime, move || work(&path)).await)
        .map_err(|error| io_error(std::io::Error::other(error)))?
        .map_err(io_error)
}

/// The next [`CHUNK`] of `file`, read on a blocking thread of `runtime`: empty at its
/// end.
async fn next_chunk(
    runtime: Option<&tokio::runtime::Handle>,
    mut file: std::fs::File,
) -> Result<(std::fs::File, Vec<u8>)> {
    use std::io::Read as _;
    let read = blocking(runtime, move || {
        let mut buffer = vec![0u8; CHUNK];
        let read = file.read(&mut buffer)?;
        buffer.truncate(read);
        Ok::<_, std::io::Error>((file, buffer))
    });
    (read.await)
        .map_err(|error| io_error(std::io::Error::other(error)))?
        .map_err(io_error)
}

/// A file's bytes, read as they are sent.
fn plain_chunks(
    runtime: Option<tokio::runtime::Handle>,
    file: std::fs::File,
) -> BoxStream<Result<Vec<u8>>> {
    Box::pin(futures_util::stream::unfold(Some(file), move |file| {
        let runtime = runtime.clone();
        async move {
            match next_chunk(runtime.as_ref(), file?).await {
                Ok((_, buffer)) if buffer.is_empty() => None,
                Ok((file, buffer)) => Some((Ok(buffer), Some(file))),
                Err(error) => Some((Err(error), None)),
            }
        }
    }))
}

/// A file's bytes encrypted as they are read: the header and thumbnail, then the data.
fn encrypted_chunks(
    runtime: Option<tokio::runtime::Handle>,
    file: std::fs::File,
    encryptor: redseat_crypto::FileEncryptor,
) -> BoxStream<Result<Vec<u8>>> {
    let state = Some((file, encryptor));
    Box::pin(futures_util::stream::unfold(state, move |state| {
        let runtime = runtime.clone();
        async move {
            let (file, mut encryptor) = state?;
            match next_chunk(runtime.as_ref(), file).await {
                Ok((_, buffer)) if buffer.is_empty() => Some((Ok(encryptor.finalize()), None)),
                Ok((file, buffer)) => {
                    let mut out = Vec::with_capacity(buffer.len() + 512);
                    encryptor.update_into(&buffer, &mut out);
                    Some((Ok(out), Some((file, encryptor))))
                }
                Err(error) => Some((Err(error), None)),
            }
        }
    }))
}

/// A file's bytes sent: its progress, told at most every [`PROGRESS_EVERY`].
pub(super) fn moved(
    shared: &Weak<Shared>,
    id: &str,
    status: UploadStatus,
    current: u64,
    total: Option<u64>,
) {
    let Some(shared) = shared.upgrade() else {
        return;
    };
    {
        let mut list = lock(&shared.list);
        let Some(upload) = list.iter_mut().find(|u| u.id == id) else {
            return;
        };
        if upload.status.ended() {
            return;
        }
        upload.status = status;
        upload.current = Some(current);
        upload.total = total;
        upload.update();
    }
    let now = Instant::now();
    let mut told = lock(&shared.sending.told);
    let due = told.is_none_or(|at| now.duration_since(at) >= PROGRESS_EVERY)
        || total.is_some_and(|total| current >= total);
    if due {
        *told = Some(now);
        drop(told);
        shared.tell();
    }
}

/// Sets an add's status and tells the listener.
fn set_status(shared: &Weak<Shared>, id: &str, status: UploadStatus) {
    let Some(shared) = shared.upgrade() else {
        return;
    };
    if let Some(upload) = lock(&shared.list).iter_mut().find(|u| u.id == id) {
        upload.status = status;
        // What was done of the step before.
        upload.current = None;
        upload.update();
    }
    shared.tell();
}

/// The files of `paths`, with their sizes: folders read through, skipped files left
/// out, in name order within a folder. A link to a folder inside one is not followed:
/// it could hold the folder itself.
fn files_in(paths: Vec<PathBuf>) -> Vec<(PathBuf, u64)> {
    let mut files = Vec::new();
    let mut pending: Vec<(PathBuf, bool)> = paths.into_iter().rev().map(|p| (p, true)).collect();
    while let Some((path, given)) = pending.pop() {
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            let linked =
                (std::fs::symlink_metadata(&path)).is_ok_and(|m| m.file_type().is_symlink());
            if linked && !given {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&path) else {
                continue;
            };
            let mut inside: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
            inside.sort();
            pending.extend(inside.into_iter().rev().map(|p| (p, false)));
        } else if metadata.is_file() && !skipped(&path) {
            files.push((path, metadata.len()));
        }
    }
    files
}

/// What a link is listed as until the server names its file: its last part.
pub(super) fn link_name(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    (path.trim_end_matches('/').rsplit('/').next())
        .filter(|last| !last.is_empty() && !last.contains(':'))
        .map_or_else(|| url.to_owned(), str::to_owned)
}

/// A new add's id: random, as the server's.
pub(crate) fn new_id() -> String {
    let random = redseat_crypto::random_iv().unwrap_or_default();
    let hex: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("device-{hex}")
}

fn api(copy: &ServerCopy, library: &str) -> Result<LibraryApi> {
    copy.mirror()
        .library_api(library)
        .ok_or_else(|| Error::Network {
            message: "Connect to the server to add files.".to_owned(),
            path: None,
        })
}

fn gone() -> Error {
    Error::Cancelled {
        message: "the uploads were closed".to_owned(),
    }
}

pub(super) fn io_error(error: std::io::Error) -> Error {
    Error::Storage {
        message: error.to_string(),
    }
}

#[cfg(test)]
pub(crate) mod tests;
