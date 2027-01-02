//! Full-size photos of the viewers, kept as files ([`FullPhotos`]).
//!
//! One cache per app, across its servers, in a folder the app gives: a photo lands at
//! `<dir>/<server>/<library>/<media>-<version>.<ext>`, written through a `.part`
//! sibling and renamed once whole. Its version ([`version_key`]) changes with its file
//! and with the cache's [`StoreMode`], so a new file is a new name; the older version's
//! file goes when the new one lands.
//!
//! The viewer says what it shows and what is next to it ([`FullPhotos::want`]): the
//! missing files download through the server's copy, the shown one first, at most
//! [`FullPhotosOptions::concurrent`] at a time. The viewer reads where a photo is
//! ([`FullPhotos::lookup`]) and reads it again when the listener says a file of its
//! library arrived or failed. The files are bounded by their total size
//! ([`FullPhotosOptions::max_bytes`]): past it the least recently shown go, never the
//! ones the viewer wants now. Sign-out drops everything ([`FullPhotos::clear_all`]).
//!
//! An image view reads a file as it is, so the photos of an encrypted library are kept
//! decrypted, for as long as they are shown: in a folder of their own
//! (`<library>~`), removed when the library is locked
//! ([`Mirror::forget_passphrase`](crate::Mirror::forget_passphrase)) and at the next
//! [`FullPhotos::open`].

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;

use super::{
    DecodeOptions, PixelLayout, decode, displayable_as_is, encode_jpeg, full_query, image_size,
    sniff_extension,
};
use crate::ErrorKind;
use crate::app::ServerCopy;
use crate::error::{Error, Result};
use crate::library::is_media_encrypted;
use crate::mirror::{Mirror, MirrorEvent, WeakMirror};
use crate::types::media::Media;

/// Default bound of the files' total size: about a hundred camera photos.
pub const DEFAULT_MAX_BYTES: u64 = 512 * 1024 * 1024;
/// Files downloaded at once by default: the shown one and a neighbour.
pub const CONCURRENT: usize = 2;
/// Most pixels of a photo converted for [`StoreMode::Displayable`] (an iPhone's 48 MP
/// photo is scaled down to it).
pub const DISPLAYABLE_MAX_PIXELS: u64 = 24_000_000;
/// JPEG quality of a photo converted for [`StoreMode::Displayable`].
pub const DISPLAYABLE_QUALITY: u8 = 90;
/// What ends the folder of an encrypted library's files, kept decrypted.
const DECRYPTED: &str = "~";
/// Bytes read from a file kept to know its size: enough for its header.
const HEAD: usize = 256 * 1024;

/// What the cache keeps of a photo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StoreMode {
    /// The bytes as the server sent them (HEIC and AVIF included): an app that decodes
    /// them itself ([`decode`](super::decode)), as GPUI.
    #[default]
    Original,
    /// What any image view reads: JPEG, PNG, WebP and GIF as sent; any other file
    /// (HEIC, AVIF, what the server did not convert) decoded here, Display P3 turned to
    /// sRGB and its orientation applied, scaled down to [`DISPLAYABLE_MAX_PIXELS`], and
    /// kept as a JPEG: an app whose image element cannot read HEIC or AVIF (an Exact
    /// app on Windows).
    Displayable,
}

/// How a [`FullPhotos`] keeps its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullPhotosOptions {
    /// Bound of the files' total size, in bytes. The files the viewer wants are kept
    /// even past it.
    pub max_bytes: u64,
    /// Files downloaded at once (at least one).
    pub concurrent: usize,
    pub mode: StoreMode,
}

impl FullPhotosOptions {
    /// [`DEFAULT_MAX_BYTES`] and [`CONCURRENT`] downloads, keeping photos in `mode`.
    pub fn new(mode: StoreMode) -> Self {
        FullPhotosOptions {
            max_bytes: DEFAULT_MAX_BYTES,
            concurrent: CONCURRENT,
            mode,
        }
    }
}

impl Default for FullPhotosOptions {
    fn default() -> Self {
        FullPhotosOptions::new(StoreMode::Original)
    }
}

/// What a photo's full-size file is, now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FullPhoto {
    /// On disk at `path`; `size` is the width and height it shows at, when its header
    /// says (JPEG, PNG, WebP, GIF; a JPEG's turned by its orientation).
    Present {
        path: PathBuf,
        size: Option<(u32, u32)>,
    },
    /// Its download or conversion failed, saying why. Not asked again until
    /// [`FullPhotos::clear_failed`].
    Failed(String),
    /// Queued, downloading, or not asked for.
    Missing,
}

/// What the app gives to hear that a file of a library arrived or failed: the server
/// and the library [`FullPhotos::want`] was given. Called on the runtime's threads,
/// never inside the app's own call.
pub trait OnFullPhoto: Fn(&str, &str) + Send + Sync + 'static {}
impl<F: Fn(&str, &str) + Send + Sync + 'static> OnFullPhoto for F {}

/// The version of a media's full-size file in `mode`: what changes when its file
/// changes (its hash, size, thumbnail version and IV), not its metadata (tags,
/// rating...), and the mode and decoders it was kept with. FNV-1a, in hex.
pub fn version_key(media: &Media, mode: StoreMode) -> String {
    let mode = match mode {
        StoreMode::Original => "original",
        StoreMode::Displayable => "displayable",
    };
    // A build that decodes HEIC or AVIF asks the server for them as they are.
    let decoders = match (cfg!(feature = "heic"), cfg!(feature = "avif")) {
        (true, true) => "+heic+avif",
        (true, false) => "+heic",
        (false, true) => "+avif",
        (false, false) => "",
    };
    // The size of one with a record is the encrypted file's or the plain one's, as it was
    // read or not; its hash is enough.
    let size = media.size.filter(|_| media.record.is_none());
    let text = format!(
        "{}|{}|{}|{}|{mode}{decoders}",
        media.md5.as_deref().unwrap_or(""),
        size.unwrap_or(0),
        media.thumbv.unwrap_or(0),
        media.iv.as_deref().unwrap_or(""),
    );
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// `text` as a file name: what is not a letter, a digit, `-` or `_` becomes `_`.
fn file_name(text: &str) -> String {
    (text.chars())
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' => c,
            _ => '_',
        })
        .collect()
}

/// The folder of a library's files: an encrypted one's apart, so that they are found
/// whatever is known of the library ([`DECRYPTED`] is in no [`file_name`]).
fn folder(server: &str, library: &str, encrypted: bool) -> (String, String) {
    let mark = if encrypted { DECRYPTED } else { "" };
    (file_name(server), format!("{}{mark}", file_name(library)))
}

/// A file's place: `<server>/<library>`, the media and its version, as named on disk.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    folder: (String, String),
    media: String,
    version: String,
}

impl Key {
    fn new(server: &str, library: &str, media: &Media, version: String) -> Key {
        Key {
            folder: folder(server, library, is_media_encrypted(media)),
            media: file_name(&media.id),
            version,
        }
    }

    fn path(&self, dir: &Path, ext: &str) -> PathBuf {
        dir.join(&self.folder.0)
            .join(&self.folder.1)
            .join(format!("{}-{}.{ext}", self.media, self.version))
    }

    /// The same media, any version.
    fn same_media(&self, other: &Key) -> bool {
        self.folder == other.folder && self.media == other.media
    }
}

/// The outcome of a download.
pub(crate) enum Fetched {
    Bytes(Vec<u8>),
    /// The server is not reached: asked again at the next [`FullPhotos::want`].
    NotReady,
    Failed(String),
}

/// How a file is fetched: through a server's copy ([`FromCopy`]), or otherwise in
/// tests.
#[async_trait::async_trait]
pub(crate) trait Fetch: Send + Sync {
    async fn fetch(&self, library: &str, media: &Media) -> Fetched;
}

/// Fetches with the copy's connection:
/// [`LibraryApi::get_media`](crate::LibraryApi::get_media) with [`full_query`], decrypted in an encrypted
/// library. The client renews a token refused with a 401 itself; a 403 is tried once
/// more with a new token.
pub(crate) struct FromCopy(pub(crate) ServerCopy);

#[async_trait::async_trait]
impl Fetch for FromCopy {
    async fn fetch(&self, library: &str, media: &Media) -> Fetched {
        let Some(api) = self.0.mirror().library_api(library) else {
            return Fetched::NotReady;
        };
        let query = full_query(media, api.is_encrypted(), cfg!(feature = "heic"));
        let mut answer = api.get_media(media, &query).await;
        if matches!(&answer, Err(error) if error.kind() == ErrorKind::Forbidden) {
            self.0.renew_base().await;
            answer = api.get_media(media, &query).await;
        }
        match answer {
            Ok(bytes) if !bytes.is_empty() => Fetched::Bytes(bytes),
            Ok(_) => Fetched::Failed("The server sent an empty file.".to_owned()),
            Err(error) => Fetched::Failed(error.to_string()),
        }
    }
}

/// A file on disk.
#[derive(Debug, Clone)]
struct Entry {
    path: PathBuf,
    bytes: u64,
    /// When last shown: a counter, larger is newer.
    used: u64,
    size: Option<(u32, u32)>,
}

struct Job {
    key: Key,
    server: String,
    library: String,
    media: Media,
    fetcher: Arc<dyn Fetch>,
    /// Its own among the downloads: one forgotten by a clear is told apart from the one
    /// that takes its place.
    id: u64,
}

#[derive(Default)]
struct State {
    files: HashMap<Key, Entry>,
    /// Total size of `files`.
    total: u64,
    /// Queued, the first downloaded first.
    queue: Vec<Job>,
    /// Downloading, with the [`Job::id`] of each: one that is not here anymore was
    /// forgotten by a clear, and keeps nothing.
    in_flight: HashMap<Key, u64>,
    failed: HashMap<Key, String>,
    /// What the viewer wants now: never evicted.
    wanted: HashSet<Key>,
    /// The copies whose encrypted libraries' photos are kept: their locks are followed.
    followed: Vec<(String, WeakMirror)>,
    /// The last tick given ([`Self::tick`]), never back to an earlier one.
    clock: u64,
}

impl State {
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn remove(&mut self, key: &Key) -> Option<Entry> {
        let entry = self.files.remove(key)?;
        self.total = self.total.saturating_sub(entry.bytes);
        Some(entry)
    }

    /// Whether a download `job` is the one under way for its file.
    fn is_current(&self, job: &Job) -> bool {
        self.in_flight.get(&job.key) == Some(&job.id)
    }

    /// Whether a download of `key` came too late: another version of its media is
    /// wanted, not this one. Recorded, it would replace the file the viewer shows.
    fn superseded(&self, key: &Key) -> bool {
        !self.wanted.contains(key) && self.wanted.iter().any(|other| other.same_media(key))
    }

    /// Records a file, forgetting the media's other versions; gives the files to
    /// remove.
    fn insert(&mut self, key: Key, entry: Entry) -> Vec<PathBuf> {
        let older: Vec<Key> = (self.files.keys())
            .filter(|other| other.same_media(&key) && **other != key)
            .cloned()
            .collect();
        let mut removed: Vec<PathBuf> = (older.iter())
            .filter_map(|other| self.remove(other))
            .map(|entry| entry.path)
            .collect();
        if let Some(old) = self.remove(&key)
            && old.path != entry.path
        {
            removed.push(old.path);
        }
        self.total += entry.bytes;
        self.files.insert(key, entry);
        removed
    }

    /// Forgets the least recently used files past `max`, sparing the wanted ones;
    /// gives the files to remove.
    fn evict(&mut self, max: u64) -> Vec<PathBuf> {
        let mut removed = Vec::new();
        while self.total > max {
            let oldest = (self.files.iter())
                .filter(|(key, _)| !self.wanted.contains(*key))
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone());
            let Some(entry) = oldest.and_then(|key| self.remove(&key)) else {
                break;
            };
            removed.push(entry.path);
        }
        removed
    }
}

struct Shared {
    dir: PathBuf,
    options: FullPhotosOptions,
    runtime: tokio::runtime::Handle,
    /// Ordered delivery to the [`OnFullPhoto`] listener on the runtime.
    events: mpsc::UnboundedSender<(String, String)>,
    state: Mutex<State>,
    /// Held while a file is written and recorded, and while [`FullPhotos::clear_all`]
    /// or a library's forgets the downloads under way and removes the files: one
    /// forgotten then never writes, nor removes a newer one's file.
    publish: tokio::sync::Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The full-size photos kept on disk, across an app's servers. A `Clone` handle.
#[derive(Clone)]
pub struct FullPhotos {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for FullPhotos {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FullPhotos")
            .field("dir", &self.shared.dir)
            .field("options", &self.shared.options)
            .finish_non_exhaustive()
    }
}

impl FullPhotos {
    /// The cache in `dir` (the app's own, one for all its servers), with the files
    /// already there: their partial files removed, the least recently written going
    /// first past the bound. `listener` hears each file that arrives or fails. Call it
    /// on a tokio runtime: the downloads run there.
    pub async fn open(
        dir: PathBuf,
        options: FullPhotosOptions,
        listener: impl OnFullPhoto,
    ) -> Result<FullPhotos> {
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| Error::Storage {
            message: "the full-size photos need a tokio runtime".to_owned(),
        })?;
        let dir = std::path::absolute(&dir).unwrap_or(dir);
        let found = {
            let dir = dir.clone();
            runtime
                .spawn_blocking(move || scan(&dir))
                .await
                .map_err(|error| Error::Storage {
                    message: format!("the full-size photos could not be read: {error}"),
                })?
        };
        let mut state = State::default();
        let mut removed = Vec::new();
        for (key, path, bytes, size) in found {
            let used = state.tick();
            let entry = Entry {
                path,
                bytes,
                used,
                size,
            };
            removed.extend(state.insert(key, entry));
        }
        removed.extend(state.evict(options.max_bytes));
        // Gone before the cache is handed out: a photo asked again at once and written
        // at a path removed later would be recorded without its file.
        if !removed.is_empty() {
            let removal = runtime.spawn_blocking(move || {
                for path in removed {
                    let _ = std::fs::remove_file(path);
                }
            });
            let _ = removal.await;
        }
        let (events, mut received) = mpsc::unbounded_channel::<(String, String)>();
        runtime.spawn(async move {
            while let Some((server, library)) = received.recv().await {
                listener(&server, &library);
            }
        });
        Ok(FullPhotos {
            shared: Arc::new(Shared {
                dir,
                options,
                runtime,
                events,
                state: Mutex::new(state),
                publish: tokio::sync::Mutex::new(()),
            }),
        })
    }

    /// The folder of the files.
    pub fn dir(&self) -> &Path {
        &self.shared.dir
    }

    /// What `media`'s file is now (of `server`'s `library`); a file found is marked as
    /// just shown.
    pub fn lookup(&self, server: &str, library: &str, media: &Media) -> FullPhoto {
        let key = self.key(server, library, media);
        let mut state = lock(&self.shared.state);
        let clock = state.tick();
        if let Some(entry) = state.files.get_mut(&key) {
            entry.used = clock;
            return FullPhoto::Present {
                path: entry.path.clone(),
                size: entry.size,
            };
        }
        match state.failed.get(&key) {
            Some(reason) => FullPhoto::Failed(reason.clone()),
            None => FullPhoto::Missing,
        }
    }

    /// The viewer shows the first of `medias` (of `server`'s `library`, read from
    /// `copy`) and has the others next to it, in the order they matter: their missing
    /// files are queued in that order (when `can_download`: the app knows the server is
    /// reached), queued files of other medias are dropped, and these are spared by the
    /// bound. Files that failed are not asked again until [`Self::clear_failed`].
    pub fn want(
        &self,
        server: &str,
        copy: &ServerCopy,
        library: &str,
        medias: &[Media],
        can_download: bool,
    ) {
        if medias.iter().any(is_media_encrypted) {
            self.follow_locks(server, copy.mirror());
        }
        let fetcher = Arc::new(FromCopy(copy.clone()));
        self.want_from(server, fetcher, library, medias, can_download);
    }

    pub(crate) fn want_from(
        &self,
        server: &str,
        fetcher: Arc<dyn Fetch>,
        library: &str,
        medias: &[Media],
        can_download: bool,
    ) {
        let keys: Vec<Key> = (medias.iter())
            .map(|media| self.key(server, library, media))
            .collect();
        {
            let mut state = lock(&self.shared.state);
            state.wanted = keys.iter().cloned().collect();
            // Files kept over the bound while they were wanted go once they are not.
            let mut evicted = state.evict(self.shared.options.max_bytes);
            // Decrypted photos an older version of this crate kept with the others.
            if medias.iter().any(is_media_encrypted) {
                let before = folder(server, library, false);
                let old: Vec<Key> = (state.files.keys())
                    .filter(|key| key.folder == before)
                    .cloned()
                    .collect();
                evicted.extend(
                    (old.iter())
                        .filter_map(|key| state.remove(key))
                        .map(|e| e.path),
                );
            }
            remove_evicted(&self.shared, evicted);
            let State { queue, wanted, .. } = &mut *state;
            queue.retain(|job| wanted.contains(&job.key));
            if !can_download {
                return;
            }
            for (media, key) in medias.iter().zip(&keys) {
                let known = state.files.contains_key(key)
                    || state.in_flight.contains_key(key)
                    || state.failed.contains_key(key)
                    || state.queue.iter().any(|job| job.key == *key);
                if !known {
                    let id = state.tick();
                    state.queue.push(Job {
                        key: key.clone(),
                        server: server.to_owned(),
                        library: library.to_owned(),
                        media: media.clone(),
                        fetcher: Arc::clone(&fetcher),
                        id,
                    });
                }
            }
            // The shown one first, then its neighbours, as `medias` orders them.
            (state.queue).sort_by_key(|job| keys.iter().position(|key| *key == job.key));
        }
        pump(&self.shared);
    }

    /// Removes the photos of `mirror`'s encrypted libraries as they are locked, until
    /// it is closed.
    fn follow_locks(&self, server: &str, mirror: &Mirror) {
        {
            let mut state = lock(&self.shared.state);
            state.followed.retain(|(_, followed)| !followed.is_gone());
            if (state.followed.iter()).any(|(of, followed)| of == server && followed.is_of(mirror))
            {
                return;
            }
            (state.followed).push((server.to_owned(), mirror.downgrade()));
        }
        // Subscribed before anything is asked: no lock is missed after a photo came.
        let mut events = mirror.subscribe();
        let shared = Arc::downgrade(&self.shared);
        let server = server.to_owned();
        self.shared.runtime.spawn(async move {
            loop {
                let library = match events.recv().await {
                    Ok(MirrorEvent::Locked { library }) => Some(library),
                    Ok(_) => continue,
                    // A lock may have been missed: the photos still wanted come again.
                    Err(RecvError::Lagged(_)) => None,
                    Err(RecvError::Closed) => return,
                };
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                let photos = FullPhotos { shared };
                match library {
                    Some(library) => photos.clear_library(&server, &library).await,
                    None => {
                        let of = file_name(&server);
                        (photos.clear(|(server, library)| {
                            *server == of && library.ends_with(DECRYPTED)
                        }))
                        .await;
                    }
                }
            }
        });
    }

    /// Forgets every failure (the viewer opened again, the server reconnected, the
    /// library unlocked): the next [`Self::want`] downloads them again.
    pub fn clear_failed(&self) {
        lock(&self.shared.state).failed.clear();
    }

    /// Sign-out: the queue is dropped, the downloads under way keep nothing, and every
    /// file goes, the folder with them.
    pub async fn clear_all(&self) {
        let _publish = self.shared.publish.lock().await;
        {
            let mut state = lock(&self.shared.state);
            // The downloads under way are forgotten: asked again, a file downloads
            // anew.
            *state = State {
                clock: state.clock,
                followed: std::mem::take(&mut state.followed),
                ..State::default()
            };
        }
        let dir = self.shared.dir.clone();
        let removed = self.shared.runtime.spawn_blocking(move || {
            if let Err(error) = std::fs::remove_dir_all(&dir)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!("redseat: the full-size photos were not removed: {error}");
            }
        });
        let _ = removed.await;
    }

    /// Removes the files of one library of `server` (its cache cleared, or locked), and
    /// drops its downloads. What a viewer shows comes again at its next [`Self::want`].
    pub async fn clear_library(&self, server: &str, library: &str) {
        let folders = [false, true].map(|encrypted| folder(server, library, encrypted));
        self.clear(|folder| folders.contains(folder)).await;
    }

    /// Removes the files of the folders `of` picks; a download under way there keeps
    /// nothing.
    async fn clear(&self, of: impl Fn(&(String, String)) -> bool) {
        let _publish = self.shared.publish.lock().await;
        let mut removed = Vec::new();
        {
            let mut state = lock(&self.shared.state);
            state.queue.retain(|job| !of(&job.key.folder));
            state.in_flight.retain(|key, _| !of(&key.folder));
            state.failed.retain(|key, _| !of(&key.folder));
            let gone: Vec<Key> = (state.files.keys())
                .filter(|key| of(&key.folder))
                .cloned()
                .collect();
            removed.extend(gone.iter().filter_map(|key| state.remove(key)));
        }
        for entry in removed {
            let _ = tokio::fs::remove_file(entry.path).await;
        }
        pump(&self.shared);
    }

    /// The total size of the files kept, in bytes, and how many.
    pub fn usage(&self) -> (u64, usize) {
        let state = lock(&self.shared.state);
        (state.total, state.files.len())
    }

    fn key(&self, server: &str, library: &str, media: &Media) -> Key {
        let version = version_key(media, self.shared.options.mode);
        Key::new(server, library, media, version)
    }
}

/// Starts the queued downloads while slots are free.
fn pump(shared: &Arc<Shared>) {
    let mut state = lock(&shared.state);
    while state.in_flight.len() < shared.options.concurrent.max(1) && !state.queue.is_empty() {
        let job = state.queue.remove(0);
        state.in_flight.insert(job.key.clone(), job.id);
        shared.runtime.spawn(download(Arc::clone(shared), job));
    }
}

/// Downloads a file, keeps it (converted in [`StoreMode::Displayable`]), tells the
/// listener, and starts the next one.
async fn download(shared: Arc<Shared>, job: Job) {
    let outcome = match job.fetcher.fetch(&job.library, &job.media).await {
        Fetched::NotReady => None,
        Fetched::Failed(reason) => Some(Err(reason)),
        Fetched::Bytes(bytes) => Some(prepare(&shared, bytes).await),
    };
    let tell = match outcome {
        None => {
            done(&mut lock(&shared.state), &job);
            false
        }
        Some(Err(reason)) => {
            let mut state = lock(&shared.state);
            let current = state.is_current(&job);
            done(&mut state, &job);
            if current {
                state.failed.insert(job.key.clone(), reason);
            }
            current
        }
        Some(Ok((bytes, ext))) => keep(&shared, &job, bytes, ext).await,
    };
    if tell {
        let _ = (shared.events).send((job.server.clone(), job.library.clone()));
    }
    pump(&shared);
}

/// A download ended: its slot is free, unless a clear forgot it.
fn done(state: &mut State, job: &Job) {
    if state.is_current(job) {
        state.in_flight.remove(&job.key);
    }
}

/// The bytes to keep and their extension: as sent, or converted to a JPEG on a
/// blocking thread in [`StoreMode::Displayable`].
async fn prepare(
    shared: &Shared,
    bytes: Vec<u8>,
) -> std::result::Result<(Vec<u8>, &'static str), String> {
    if shared.options.mode == StoreMode::Original || displayable_as_is(&bytes) {
        let ext = sniff_extension(&bytes);
        return Ok((bytes, ext));
    }
    let converted = shared.runtime.spawn_blocking(move || {
        let options = DecodeOptions {
            layout: PixelLayout::Rgba,
            max_pixels: DISPLAYABLE_MAX_PIXELS,
            ..DecodeOptions::default()
        };
        let photo = decode(&bytes, &options)?;
        encode_jpeg(&photo, DISPLAYABLE_QUALITY)
    });
    match converted.await {
        Ok(Ok(jpeg)) => Ok((jpeg, "jpg")),
        Ok(Err(error)) => Err(format!("This photo cannot be shown: {error}")),
        Err(error) => Err(format!("This photo could not be converted: {error}")),
    }
}

/// Writes a file and records it, unless its library (or everything) was cleared
/// meanwhile. Whether to tell the listener.
async fn keep(shared: &Shared, job: &Job, bytes: Vec<u8>, ext: &str) -> bool {
    // Until the evicted files are gone too: a file asked again meanwhile would be
    // written at a path about to be removed.
    let _publish = shared.publish.lock().await;
    let path = job.key.path(&shared.dir, ext);
    let current = {
        let state = lock(&shared.state);
        // Forgotten when its library was cleared.
        state.is_current(job) && !state.superseded(&job.key)
    };
    let written = if current {
        write_atomic(&path, &bytes).await
    } else {
        Ok(())
    };
    let (removed, tell) = {
        let mut state = lock(&shared.state);
        done(&mut state, job);
        match written {
            Ok(()) if current && !state.superseded(&job.key) => {
                let used = state.tick();
                let entry = Entry {
                    path: path.clone(),
                    bytes: bytes.len() as u64,
                    used,
                    size: image_size(&bytes),
                };
                let mut removed = state.insert(job.key.clone(), entry);
                removed.extend(state.evict(shared.options.max_bytes));
                (removed, true)
            }
            // Superseded while it was written: the file goes, unless a download of
            // the same version recorded it.
            Ok(()) if current => {
                let recorded = state.files.values().any(|entry| entry.path == path);
                (if recorded { Vec::new() } else { vec![path] }, false)
            }
            // Cleared before the write (the publish lock keeps a clear from coming
            // after it) or superseded: nothing was written.
            Ok(()) => (Vec::new(), false),
            Err(error) => {
                (state.failed).insert(
                    job.key.clone(),
                    format!("The photo could not be saved: {error}"),
                );
                (Vec::new(), true)
            }
        }
    };
    for path in removed {
        let _ = tokio::fs::remove_file(path).await;
    }
    tell
}

/// Writes `bytes` to `path` through a unique `.part` sibling, renamed once whole.
async fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut temporary = path.as_os_str().to_os_string();
    temporary.push(format!(
        ".{}-{}.part",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    if let Some(folder) = path.parent() {
        tokio::fs::create_dir_all(folder).await?;
    }
    if let Err(error) = tokio::fs::write(&temporary, bytes).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error);
    }
    if let Err(error) = tokio::fs::rename(&temporary, path).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error);
    }
    Ok(())
}

/// Removes files in the background.
/// Removes evicted files in the background, under the publish lock: a file asked
/// again and written meanwhile at the same path (recorded again) stays.
fn remove_evicted(shared: &Arc<Shared>, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let shared = Arc::clone(shared);
    shared.runtime.clone().spawn(async move {
        let _publish = shared.publish.lock().await;
        let gone: Vec<PathBuf> = {
            let state = lock(&shared.state);
            (paths.into_iter())
                .filter(|path| !state.files.values().any(|entry| entry.path == *path))
                .collect()
        };
        for path in gone {
            let _ = tokio::fs::remove_file(path).await;
        }
    });
}

/// A file found in the folder: its key, path, bytes and size.
type Found = (Key, PathBuf, u64, Option<(u32, u32)>);

/// The files of the folder, the least recently written first. Partial files and empty
/// ones are removed, and the folders of encrypted libraries: their photos are decrypted.
fn scan(dir: &Path) -> Vec<Found> {
    let entries = |path: &Path| std::fs::read_dir(path).into_iter().flatten().flatten();
    let mut found = Vec::new();
    for server in entries(dir) {
        for library in entries(&server.path()) {
            if library.file_name().to_string_lossy().ends_with(DECRYPTED) {
                let _ = std::fs::remove_dir_all(library.path());
                continue;
            }
            for file in entries(&library.path()) {
                let path = file.path();
                let name = file.file_name().to_string_lossy().into_owned();
                let Ok(meta) = file.metadata() else { continue };
                if !meta.is_file() {
                    continue;
                }
                if name.ends_with(".part") || meta.len() == 0 {
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
                let Some((media, version)) =
                    (name.rsplit_once('.')).and_then(|(stem, _)| stem.rsplit_once('-'))
                else {
                    continue;
                };
                let key = Key {
                    folder: (
                        server.file_name().to_string_lossy().into_owned(),
                        library.file_name().to_string_lossy().into_owned(),
                    ),
                    media: media.to_owned(),
                    version: version.to_owned(),
                };
                let size = read_head(&path).and_then(|head| image_size(&head));
                found.push((meta.modified().ok(), (key, path, meta.len(), size)));
            }
        }
    }
    // The oldest first: the least recently used go first.
    found.sort_by_key(|(modified, _)| *modified);
    found.into_iter().map(|(_, file)| file).collect()
}

/// The first bytes of a file: enough for its header.
fn read_head(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let mut head = Vec::with_capacity(HEAD);
    file.take(HEAD as u64).read_to_end(&mut head).ok()?;
    Some(head)
}
