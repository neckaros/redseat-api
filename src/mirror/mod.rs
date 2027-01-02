//! A local copy of a server's libraries, kept in sync, read at once and offline
//! (feature `mirror`). Port of the Redseat phone app's sync
//! (`redseat-gallery` `packages/core/src/services/sync.ts`, `sse-sync.ts`).
//!
//! - [`Mirror::open`] (native targets) opens the copy: one SQLite file per server, at
//!   a path the app chooses, with the thumbnails in a `thumbs` folder next to it, on
//!   tokio. Reads work at once, connected or not.
//! - [`Mirror::with_parts`] opens it on the app's own storage and runtime
//!   ([`MirrorParts`]): on every target, the web included.
//! - [`Mirror::connect`] starts the sync of every library in the background and applies
//!   the server's live events. [`Mirror::disconnect`] stops it.
//! - [`Mirror::set_priority`]: the library the user has open syncs first.
//! - Reads: [`Mirror::medias`], [`Mirror::medias_at`], [`Mirror::count_medias`],
//!   [`Mirror::media`], [`Mirror::tags`]..., one item by id ([`Mirror::person`]...),
//!   what a media is linked to ([`Mirror::related`]), and [`Mirror::thumb`], from the
//!   disk cache (its file: [`Mirror::thumb_file`], [`Mirror::cached_thumb_files`]).
//! - [`Mirror::subscribe`]: what changed, and the sync progress.
//! - [`Mirror::queue`]: the user's changes ([`Action`]: deletions, tags, people, series,
//!   names, ratings, what was watched), in the copy at once, sent to the server when it
//!   can be reached, offline too; [`Mirror::actions`] and [`Mirror::pending`] say what
//!   waits or failed.
//!
//! How the sync works:
//! - Per library and kind of item (tags, people, series, movies, episodes, books,
//!   medias, then the deletions list), the first sync is full. Later ones ask for what
//!   was modified after the kind's watermark (the largest `modified` applied) minus
//!   1 ms: the server's `after` is strict, so re-reading that millisecond catches items
//!   saved in the same millisecond as the watermark.
//! - A missing or unreadable sync state makes the next sync a full repair: every kind
//!   is fetched again and what the server no longer has is removed.
//! - Live events are applied as they come; when the event stream reconnects, every
//!   library catches up.

mod actions;
mod edits;
mod elsewhere;
mod hidden;
mod items;
mod keyring;
pub mod photos;
mod queue;
mod reads;
pub(crate) mod runtime;
#[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
mod sqlite;
mod store;
mod sync;
mod thumbs;
pub mod titles;
mod viewing;

#[cfg(all(test, feature = "sqlite"))]
pub(crate) mod tests;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::{Notify, broadcast};

pub use actions::{Action, ActionCounts, ActionStatus, MAX_ATTEMPTS, QueuedAction};
pub use edits::{BookChange, MovieChange, PersonChange, SerieChange, TagChange};
pub use keyring::KeyringState;
pub use queue::BATCH;
pub use reads::{Related, RelatedEpisode};
#[cfg(not(target_arch = "wasm32"))]
pub use runtime::TokioRuntime;
pub use runtime::{BoxFuture, Runtime};
#[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
#[cfg(test)]
pub(crate) use sqlite::UNDO_MIGRATIONS_6_TO_14;
#[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
pub use sqlite::{SCHEMA_VERSION, SqliteStore, needs_update};
pub use store::{
    BookFile, Changes, EpisodeSpan, FileLinks, HiddenPlace, ItemIds, MEDIA_GEO_MAX_CELLS,
    MirrorStore, Removal, SyncKind, SyncState, ThumbRecord, TitleRating, Written,
};
#[cfg(not(target_arch = "wasm32"))]
pub use thumbs::ThumbDir;
pub use thumbs::ThumbStore;
pub use titles::{
    EpisodeQuery, EpisodeRow, NextUp, RATING_TIE, Ranked, TagCount, TitleCondition, TitleKey,
    TitleOrder, TitleQuery, TitleRow, TitleTable,
};

use crate::client::EventOptions;
use crate::error::{Error, Result};
use crate::events::ServerEvent;
use crate::library::{LibraryApi, MediaItem, MediaPage};
use crate::library_keys::KeyCell;
#[cfg(feature = "app")]
use crate::library_keys::LibraryKeys;
use crate::server::ServerApi;
use crate::types::ItemWithRelations;
use crate::types::backup::{BackupFileProgress, BackupMessage, RestoreStatus};
use crate::types::blocker::BlockersMessage;
use crate::types::book::Book;
use crate::types::channel::Channel;
use crate::types::embedding::EmbeddingProgressMessage;
use crate::types::episode::Episode;
use crate::types::external_images::ImageType;
use crate::types::image::{ImageRequestOptions, ImageSize};
use crate::types::library::{LibraryStatusMessage, LibraryType, ServerLibraryForRead};
use crate::types::media::{
    ConvertMessage, Media, MediaFileQuery, MediaGeoCell, MediaQuery, RsSort, UploadProgressMessage,
};
use crate::types::movie::Movie;
use crate::types::person::Person;
use crate::types::person_follow::{PersonFollowsMessage, PersonQueueMessage};
use crate::types::request_processing::RequestProcessingMessage;
use crate::types::serie::Serie;
use crate::types::tag::Tag;
use crate::types::tagging::TaggingProgressMessage;
use redseat_crypto::v2::KnownKeyring;
use runtime::Task;
use thumbs::Thumbs;

/// Default size limit of the thumbnail cache: 1 GiB.
pub const DEFAULT_THUMBS_LIMIT: u64 = 1024 * 1024 * 1024;

pub use crate::library::MEDIA_GEO_MIN_CELL;

/// How to open a [`Mirror`].
#[derive(Debug, Clone)]
pub struct MirrorOptions {
    /// The SQLite file of this server. Its folder holds the thumbnail cache too
    /// (`thumbs/`): give each server its own folder. [`Mirror::with_parts`] opens
    /// nothing there: it only names the mirror.
    pub path: PathBuf,
    /// Size limit of the thumbnail cache, in bytes. Past it, the least recently used
    /// thumbnails are removed.
    pub thumbs_limit: u64,
    /// Libraries synced at the same time.
    pub concurrency: usize,
    /// How many thumbnails of the priority library to fetch ahead after it synced
    /// (the most recently added medias). 0: none, thumbnails are fetched when asked.
    pub prefetch_thumbs: usize,
    /// The server's libraries this mirror keeps (default: every one). The others are
    /// never listed, synced or written; one that stops matching (hidden, encrypted) is
    /// removed with its data.
    pub libraries: LibraryFilter,
}

/// Which of the server's libraries a mirror keeps. The default keeps every one.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LibraryFilter {
    /// The library types kept; empty: every type.
    pub kinds: Vec<LibraryType>,
    /// Leaves out encrypted libraries (`crypt`).
    pub skip_crypt: bool,
    /// Leaves out the libraries the user hid (`hidden`).
    pub skip_hidden: bool,
}

impl LibraryFilter {
    /// Whether the mirror keeps `library`.
    pub fn keeps(&self, library: &ServerLibraryForRead) -> bool {
        (self.kinds.is_empty() || self.kinds.contains(&library.kind))
            && !(self.skip_crypt && library.crypt == Some(true))
            && !(self.skip_hidden && library.hidden)
    }
}

impl MirrorOptions {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        MirrorOptions {
            path: path.into(),
            thumbs_limit: DEFAULT_THUMBS_LIMIT,
            concurrency: 2,
            prefetch_thumbs: 0,
            libraries: LibraryFilter::default(),
        }
    }

    /// The thumbnail folder: `thumbs` next to the database.
    pub fn thumbs_dir(&self) -> PathBuf {
        thumbs_dir(&self.path)
    }
}

fn thumbs_dir(path: &Path) -> PathBuf {
    path.parent()
        .map(|p| p.join("thumbs"))
        .unwrap_or_else(|| PathBuf::from("thumbs"))
}

/// The bytes of the copy at `path` on disk: see [`Mirror::storage_bytes`].
#[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
fn storage_bytes(path: &Path) -> Result<u64> {
    let storage = |e: std::io::Error| Error::storage(format!("local copy: {e}"));
    // Gone (a thumbnail evicted meanwhile) counts as 0.
    let missing = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    let mut total = 0u64;
    for suffix in ["", "-wal", "-shm"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        match std::fs::symlink_metadata(&file) {
            Ok(meta) => total = total.saturating_add(meta.len()),
            Err(e) if missing(&e) => {}
            Err(e) => return Err(storage(e)),
        }
    }
    let mut folders = vec![thumbs_dir(path)];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e) if missing(&e) => continue,
            Err(e) => return Err(storage(e)),
        };
        for entry in entries {
            let meta = match entry.and_then(|entry| {
                let meta = entry.metadata()?;
                Ok((entry.path(), meta))
            }) {
                Ok(found) => found,
                Err(e) if missing(&e) => continue,
                Err(e) => return Err(storage(e)),
            };
            match meta {
                (path, meta) if meta.is_dir() => folders.push(path),
                (_, meta) => total = total.saturating_add(meta.len()),
            }
        }
    }
    Ok(total)
}

/// What a mirror stands on: where it keeps its data and how it runs its background
/// work. [`Mirror::open`] uses SQLite, files and tokio; an app on another runtime, or
/// in a browser, gives its own to [`Mirror::with_parts`].
#[derive(Clone)]
pub struct MirrorParts {
    /// The libraries and their items, and the records of the cached thumbnails.
    pub store: Arc<dyn MirrorStore>,
    /// The bytes of the cached thumbnails.
    pub thumbs: Arc<dyn ThumbStore>,
    /// Background tasks and timers.
    pub runtime: Arc<dyn Runtime>,
}

/// How the mirror reaches its server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    /// Not connected: [`Mirror::connect`] was not called, or [`Mirror::disconnect`] was.
    Disconnected,
    Connecting,
    /// Receiving live events.
    Connected,
    /// The server could not be reached or the event stream broke; it retries.
    Offline(String),
    /// The server refused the token, even a fresh one, or the app's token source could
    /// not give one (signed out): the mirror stopped trying until it is connected again
    /// ([`Mirror::connect`]).
    Refused(String),
}

/// Where the sync of one library stands.
#[derive(Debug, Clone, PartialEq)]
pub enum LibrarySyncState {
    /// Never synced since the mirror was opened.
    Idle,
    /// Waiting for its turn.
    Queued,
    Syncing(SyncProgress),
    /// Synced at this time, in Unix milliseconds.
    Synced(i64),
    Failed(String),
}

/// Progress of a library sync.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncProgress {
    pub library: String,
    /// The kind being synced.
    pub kind: SyncKind,
    /// Items of this kind received so far.
    pub fetched: u64,
    /// How many there are to receive, when the server says.
    pub total: Option<u64>,
    /// Whether this is a full sync (the first one, or a repair).
    pub full: bool,
}

/// What happened in a mirror. Get them with [`Mirror::subscribe`].
#[derive(Debug, Clone)]
pub enum MirrorEvent {
    /// The library list changed.
    Libraries,
    /// Items of a library changed: a sync page, a live event or a deletion. `changes`
    /// holds the ids of each kind changed, never empty.
    Changed {
        library: String,
        changes: Written,
    },
    /// The passphrase of an encrypted library was forgotten
    /// ([`Mirror::forget_passphrase`]): nothing of it reads decrypted anymore, its
    /// items are to read again.
    Locked {
        library: String,
    },
    /// The passphrase of an encrypted library was set ([`Mirror::set_passphrase`]).
    Unlocked {
        library: String,
    },
    /// A library's sync state changed.
    Sync {
        library: String,
        state: LibrarySyncState,
    },
    Connection(ConnectionState),
    /// The queued actions of a library changed: queued, being sent, sent, failed,
    /// retried or discarded ([`Mirror::actions`], [`Mirror::pending`]). What they
    /// change in the copy comes as [`MirrorEvent::Changed`].
    Actions {
        library: String,
    },
    /// A video conversion moved on (queued, progress, done, failed), as the server
    /// told it: the copy keeps nothing of it. See
    /// [`app::convert`](crate::app::convert) (feature `app`).
    Convert(Box<ConvertMessage>),
    /// A file the server adds to a library moved on (downloaded, written, analyzed,
    /// added, a duplicate, failed), as the server told it: the copy keeps nothing of
    /// it. See [`app::uploads`](crate::app::uploads) (feature `app`).
    Upload(Box<UploadProgressMessage>),
    /// A `library-status` message of the server (a library being deleted, its files
    /// encrypted again, a refresh under way), as told: the copy keeps nothing of it.
    /// See [`app::library_settings`](crate::app::library_settings) (feature `app`).
    LibraryStatus(LibraryStatusMessage),
    /// A background embedding pass moved on, as the server told it: the copy keeps
    /// nothing of it.
    EmbeddingProgress(EmbeddingProgressMessage),
    /// A background tagging pass of one model over a library moved on, as the server
    /// told it: the copy keeps nothing of it (the medias it tags come as their own
    /// changes). See [`app::library_settings::tagging`](crate::app::library_settings::tagging)
    /// (feature `app`).
    TaggingProgress(TaggingProgressMessage),
    /// People followed on a lookup plugin were followed, unfollowed or checked (the
    /// server's `person_follows` event, with the medias a check added): the copy keeps
    /// nothing of it, the medias come as their own changes.
    PersonFollows(PersonFollowsMessage),
    /// The people import queue changed (the server's `person_queue` event): the copy
    /// keeps nothing of it. See [`app::person_queue`](crate::app::person_queue)
    /// (feature `app`).
    PersonQueue(PersonQueueMessage),
    /// A backup was added, changed, deleted, or its run moved on (the server's
    /// `backups` event, to its admins). See [`app::backups`](crate::app::backups)
    /// (feature `app`).
    Backup(Box<BackupMessage>),
    /// A file of a backup's run moved on (the server's `backups-files` event).
    BackupFile(Box<BackupFileProgress>),
    /// A restore moved on (the server's `restores` event, to its admins): the copy keeps
    /// nothing of it.
    Restore(Box<RestoreStatus>),
    /// A plugin's preparation of a source moved on (the server's `request_processing`
    /// event: added, updated, deleted once done): the copy keeps nothing of it. See
    /// [`app::readiness`](crate::app::readiness) (feature `app`).
    RequestProcessing(RequestProcessingMessage),
    /// Something only a person can do (an anti-bot check, a sign-in) was met, its
    /// waiting work changed, or it was solved or dismissed (the server's `blockers`
    /// event, to its admins): the copy keeps nothing of it. See
    /// [`app::blockers`](crate::app::blockers) (feature `app`).
    Blockers(BlockersMessage),
    /// The server deleted medias that photos of this device are linked to: they are to
    /// ask the user about. See [`app::photo_backup`](crate::app::photo_backup)
    /// (feature `app`).
    Photos {
        library: String,
    },
}

/// The state of a mirror, at once.
#[derive(Debug, Clone, PartialEq)]
pub struct MirrorStatus {
    pub connection: ConnectionState,
    pub libraries: BTreeMap<String, LibrarySyncState>,
}

impl MirrorStatus {
    /// Libraries queued or syncing.
    pub fn busy(&self) -> usize {
        self.libraries
            .values()
            .filter(|s| matches!(s, LibrarySyncState::Queued | LibrarySyncState::Syncing(_)))
            .count()
    }
}

/// A local copy of one server's libraries. Cheap to clone; clones share it. Dropping
/// the last clone disconnects it: its background tasks stop.
#[derive(Clone)]
pub struct Mirror {
    inner: Arc<Inner>,
    _owner: Arc<Owner>,
}

/// Which [`Mirror`] a cache follows, without keeping it open.
#[cfg(all(feature = "photos", not(target_arch = "wasm32")))]
#[derive(Clone)]
pub(crate) struct WeakMirror(std::sync::Weak<Inner>);

#[cfg(all(feature = "photos", not(target_arch = "wasm32")))]
impl WeakMirror {
    pub(crate) fn is_of(&self, mirror: &Mirror) -> bool {
        self.0.as_ptr() == Arc::as_ptr(&mirror.inner)
    }

    pub(crate) fn is_gone(&self) -> bool {
        self.0.strong_count() == 0
    }
}

/// Held by every [`Mirror`] clone, never by the background tasks (they hold `Inner`):
/// when the last clone goes, the tasks are stopped instead of running on unowned.
struct Owner(Arc<Inner>);

impl Drop for Owner {
    fn drop(&mut self) {
        self.0.disconnect();
    }
}

impl std::fmt::Debug for Mirror {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mirror")
            .field("path", &self.inner.options.path)
            .finish_non_exhaustive()
    }
}

pub(crate) struct Inner {
    store: Arc<dyn MirrorStore>,
    thumbs: Thumbs,
    runtime: Arc<dyn Runtime>,
    options: MirrorOptions,
    events: broadcast::Sender<MirrorEvent>,
    state: Mutex<State>,
    /// Wakes the sync workers.
    queue_changed: Notify,
    /// Wakes [`Mirror::wait_idle`].
    idle: Notify,
    /// The user's own watched and progress changes, so a refresh never writes over one.
    /// Its lock also orders the queue's writes with the sync's.
    viewing: viewing::ViewingWrites,
    /// The user's changes waiting for the server.
    queue: queue::Queue,
    /// Writes told, by library and kind: [`Mirror::write_count`].
    writes: Mutex<HashMap<String, BTreeMap<SyncKind, u64>>>,
}

#[derive(Default)]
struct State {
    connection: Option<Connection>,
    connection_state: Option<ConnectionState>,
    /// Bumped by every connect and disconnect: tasks of an older connection stop.
    epoch: u64,
    /// A connection attempt is fetching the libraries to queue them: pending work for
    /// [`Mirror::wait_idle`], though nothing is queued yet.
    connecting: bool,
    /// [`Mirror::close`] was called: it never connects again.
    closed: bool,
    libraries: Vec<ServerLibraryForRead>,
    /// The keys of the encrypted libraries, shared with every handle that reads them.
    keys: HashMap<String, KeyCell>,
    /// The libraries whose keyring is being changed here (`keyring.rs`).
    changing_keyrings: HashSet<String>,
    /// What this device remembers of the keyrings of the libraries
    /// ([`MirrorStore::known_keyring`]).
    known_keyrings: HashMap<String, KnownKeyring>,
    /// What the records of the unlocked libraries say (`hidden.rs`).
    hidden: HashMap<String, hidden::HiddenCell>,
    /// The libraries to read again from scratch at their next sync
    /// ([`Mirror::reread_library`]).
    reread: HashSet<String>,
    pending: VecDeque<String>,
    running: HashSet<String>,
    /// Asked again while running: synced once more after.
    again: HashSet<String>,
    /// The movies and shows libraries whose viewing this connection has not read again
    /// yet: each, once, after its first sync succeeds ([`Inner::catch_up_viewing`]).
    viewing_due: HashSet<String>,
    /// Failed syncs in a row, by library: the delay of the next retry.
    retries: HashMap<String, u32>,
    priority: Option<String>,
    statuses: BTreeMap<String, LibrarySyncState>,
    prefetch: Option<(String, Task)>,
}

impl State {
    /// Where the keys of `library` are, set or not.
    fn keys_of(&mut self, library: &str) -> KeyCell {
        if let Some(keys) = self.keys.get(library) {
            return keys.clone();
        }
        let keys = KeyCell::default();
        self.keys.insert(library.to_owned(), keys.clone());
        keys
    }

    /// Keeps what the store remembers of a keyring, never an older reading of it.
    fn know_keyring(&mut self, library: &str, known: KnownKeyring) {
        let held = self.known_keyrings.get(library);
        let order = |known: &KnownKeyring| (known.revision, known.v1_dropped);
        if held.is_none_or(|held| order(held) <= order(&known)) {
            self.known_keyrings.insert(library.to_owned(), known);
        }
    }

    /// Forgets the keys of a library that is gone, for its handles too.
    fn forget_keys(&mut self, library: &str) {
        if let Some(keys) = self.keys.remove(library) {
            keys.forget();
        }
    }
}

struct Connection {
    server: ServerApi,
    apis: HashMap<String, LibraryApi>,
    tasks: Vec<Task>,
}

/// The overlap of incremental syncs: the server's `after` is strict.
pub(crate) const OVERLAP_MS: i64 = 1;
/// Items per page.
pub(crate) const PAGE_SIZE: u32 = 1000;
const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(60);
/// First delay before a failed library sync is tried again; it doubles each time, up
/// to [`MAX_RETRY_DELAY`], and starts over after a success.
const RETRY_DELAY: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(5)
};
const MAX_RETRY_DELAY: Duration = Duration::from_secs(300);
/// How long opening the event stream may take. Past it, the libraries sync without
/// live events and the stream is tried again at the next reconnection; an open stream
/// has no limit.
const SUBSCRIBE_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(20)
};

fn not_connected() -> Error {
    Error::Network {
        message: "not connected to the server".to_owned(),
        path: None,
    }
}

impl Mirror {
    /// Opens (or creates) the mirror at `options.path`, on tokio. Its data reads at
    /// once, without a connection.
    #[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
    pub async fn open(options: MirrorOptions) -> Result<Mirror> {
        let path = options.path.clone();
        let store = tokio::task::spawn_blocking(move || SqliteStore::open(&path))
            .await
            .map_err(|e| Error::storage(format!("local copy: {e}")))??;
        Mirror::with_store(Arc::new(store), options).await
    }

    /// A mirror on another storage, on tokio. Thumbnails still go to
    /// `options.thumbs_dir()`.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn with_store(store: Arc<dyn MirrorStore>, options: MirrorOptions) -> Result<Mirror> {
        let parts = MirrorParts {
            store,
            thumbs: Arc::new(ThumbDir::new(options.thumbs_dir())),
            runtime: Arc::new(TokioRuntime),
        };
        Mirror::with_parts(parts, options).await
    }

    /// A mirror on the storage and the runtime the app gives: for a runtime other than
    /// tokio, and for the web. Nothing is opened at `options.path`.
    pub async fn with_parts(parts: MirrorParts, options: MirrorOptions) -> Result<Mirror> {
        let MirrorParts {
            store,
            thumbs,
            runtime,
        } = parts;
        let mut libraries = store.libraries().await?;
        let mut known_keyrings = HashMap::new();
        for library in &mut libraries {
            if let Some(known) = store.known_keyring(&library.id).await? {
                library.crypt = Some(true);
                known_keyrings.insert(library.id.clone(), known);
            }
        }
        // Those the filter leaves out (it changed since the last run) go with their data.
        for library in libraries.iter().filter(|l| !options.libraries.keeps(l)) {
            store.remove_library(&library.id).await?;
            thumbs.remove_library(&library.id).await;
        }
        libraries.retain(|l| options.libraries.keeps(l));
        let actions = store.actions().await?;
        // A cache holding no bytes is emptied whole: files no record describes (an
        // older mirror's, named without their version, whose records a migration
        // forgot; a lost database's) are never left to fill the disk.
        if store.thumbs_size().await? == 0 {
            thumbs.clear().await;
            store.clear_thumbs().await?;
        }
        let (events, _) = broadcast::channel(1024);
        let statuses = libraries
            .iter()
            .map(|l| (l.id.clone(), LibrarySyncState::Idle))
            .collect();
        let inner = Arc::new(Inner {
            store,
            thumbs: Thumbs::new(thumbs),
            runtime,
            options,
            events,
            state: Mutex::new(State {
                libraries,
                statuses,
                known_keyrings,
                ..Default::default()
            }),
            queue_changed: Notify::new(),
            idle: Notify::new(),
            viewing: Default::default(),
            queue: queue::Queue::new(actions),
            writes: Mutex::default(),
        });
        Ok(Mirror {
            _owner: Arc::new(Owner(inner.clone())),
            inner,
        })
    }

    /// Removes the local data of a mirror (its database and thumbnails) that is not
    /// open: what [`Self::open`] made at `path`.
    #[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
    pub async fn delete_local_data(path: &Path) -> Result<()> {
        let storage = |e: std::io::Error| Error::storage(format!("local copy: {e}"));
        for suffix in ["", "-wal", "-shm"] {
            let mut file = path.as_os_str().to_owned();
            file.push(suffix);
            match tokio::fs::remove_file(&file).await {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(storage(e)),
                _ => {}
            }
        }
        match tokio::fs::remove_dir_all(thumbs_dir(path)).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(storage(e)),
            _ => Ok(()),
        }
    }

    /// The bytes the copy at `options.path` takes on disk: its database with its `-wal`
    /// and `-shm`, and its thumbnail folder (files counted recursively). A missing file
    /// counts as 0: a closed copy whose data was deleted takes 0.
    #[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
    pub async fn storage_bytes(&self) -> Result<u64> {
        let path = self.inner.options.path.clone();
        runtime::blocking(None, move || storage_bytes(&path))
            .await
            .map_err(|e| Error::storage(format!("local copy: {e}")))?
    }

    /// Connects to the server: syncs every library in the background, the priority one
    /// first, and applies live events. Each (re)connection also reads again, once, what
    /// the user did on another device in every library, after its catch-up: what they
    /// watched ([`Self::refresh_viewing`]), the medias they rated or stopped in.
    /// Replaces an earlier connection. A mirror on tokio ([`Self::open`],
    /// [`Self::with_store`]) must be connected from a tokio runtime.
    pub fn connect(&self, server: ServerApi) {
        self.disconnect();
        let inner = &self.inner;
        // The connection and its tasks are installed in one step, under the lock: a
        // `disconnect` (or another `connect`) from another clone sees both or neither,
        // so no task is left running unregistered. The tasks wait for the lock as they
        // start; nothing here awaits.
        let mut state = inner.lock();
        if state.closed {
            return;
        }
        state.epoch += 1;
        let epoch = state.epoch;
        {
            let libraries = state.libraries.clone();
            let apis = (libraries.into_iter())
                .map(|library| {
                    let id = library.id.clone();
                    let api = server.library(library).sharing(state.keys_of(&id));
                    (id, api)
                })
                .collect();
            let runtime = inner.runtime.as_ref();
            let mut tasks = vec![runtime::spawn(
                runtime,
                Box::pin(run_connection(inner.clone(), server.clone(), epoch)),
            )];
            for _ in 0..inner.options.concurrency.max(1) {
                tasks.push(runtime::spawn(
                    runtime,
                    Box::pin(run_worker(inner.clone(), epoch)),
                ));
            }
            // Another clone's `connect` may have come in since `disconnect` above: the
            // connection replaced here stops too.
            let replaced = state.connection.replace(Connection {
                server,
                apis,
                tasks,
            });
            for task in replaced.into_iter().flat_map(|c| c.tasks) {
                task.abort();
            }
            state.connecting = true;
        }
    }

    /// Stops the sync and the live events. The local data stays.
    pub fn disconnect(&self) {
        self.inner.disconnect();
    }

    /// Closes the copy, every clone with it, before its files are deleted
    /// ([`Self::delete_local_data`], a sign-out): it disconnects and never connects
    /// again ([`Self::connect`] does nothing), and once this returns no write to the
    /// store or the thumbnail cache is under way, not even one a stopped task left
    /// running on a blocking thread, and none can start: a later write fails with an
    /// [`Error::Storage`] saying the copy is closed. Reads of the store fail too (its
    /// SQLite connections are closed, so the files can be deleted while a clone is
    /// still held); reads of cached thumbnails may still work. Called again, it does
    /// nothing more.
    ///
    /// The guarantee is the stores' ([`MirrorStore::close`], [`ThumbStore::close`]):
    /// `SqliteStore` and `ThumbDir` give it; a store an app gives
    /// ([`Self::with_parts`]) implements those.
    pub async fn close(&self) {
        self.inner.lock().closed = true;
        self.inner.disconnect();
        // A thumbnail being published (a read in another clone) is stored whole with
        // its record; after these, every write is refused.
        let _publishing = self.inner.thumbs.publish_all().await;
        self.inner.thumbs.close().await;
        self.inner.store.close().await;
    }

    /// Whether [`Self::connect`] was called and not undone.
    pub fn is_connected(&self) -> bool {
        self.inner.lock().connection.is_some()
    }

    /// The library the user has open: it syncs before the others, so they wait the
    /// least. A library already syncing finishes first. `None`: no priority.
    pub fn set_priority(&self, library: Option<&str>) {
        let previous = {
            let mut state = self.inner.lock();
            let previous = state
                .prefetch
                .take_if(|(id, _)| Some(id.as_str()) != library);
            state.priority = library.map(str::to_owned);
            previous
        };
        if let Some((_, task)) = previous {
            task.abort();
        }
        if let Some(library) = library {
            self.inner.enqueue(library, true);
        }
    }

    /// The priority library.
    pub fn priority(&self) -> Option<String> {
        self.inner.lock().priority.clone()
    }

    /// Syncs a library now (after the priority one).
    pub fn sync_library(&self, library: &str) {
        self.inner.enqueue(library, false);
    }

    /// Syncs every library now, the priority one first.
    pub fn sync_all(&self) {
        self.inner.enqueue_all();
    }

    /// Waits until no sync is queued or running, and no connection attempt is fetching
    /// the libraries to queue. Returns at once when not connected.
    pub async fn wait_idle(&self) {
        loop {
            let mut notified = std::pin::pin!(self.inner.idle.notified());
            notified.as_mut().enable();
            {
                let state = self.inner.lock();
                if state.connection.is_none()
                    || (!state.connecting && state.pending.is_empty() && state.running.is_empty())
                {
                    return;
                }
            }
            notified.await;
        }
    }

    /// What happens in the mirror from now on. A receiver that falls behind gets
    /// `Lagged`: reload what it shows.
    pub fn subscribe(&self) -> broadcast::Receiver<MirrorEvent> {
        self.inner.events.subscribe()
    }

    /// The connection and the sync state of each library.
    pub fn status(&self) -> MirrorStatus {
        let state = self.inner.lock();
        MirrorStatus {
            connection: state
                .connection_state
                .clone()
                .unwrap_or(ConnectionState::Disconnected),
            libraries: state.statuses.clone(),
        }
    }

    /// The server API of a library while connected, sharing the passphrase set with
    /// [`Self::set_passphrase`]: for what the mirror does not keep (whole files,
    /// streams).
    pub fn library_api(&self, library: &str) -> Option<LibraryApi> {
        self.inner.api(library)
    }

    /// Forgets the passphrase of an encrypted library, set with
    /// [`Self::set_passphrase`]: it reads as locked at once, for every clone, every
    /// [`LibraryApi`] of it and every open
    /// [`EncryptedMediaReader`](crate::EncryptedMediaReader), until the passphrase is
    /// set again (a reconnection does not bring it back). Told as
    /// [`MirrorEvent::Locked`]; nothing when it was not set.
    ///
    /// What was under way:
    /// - a sync goes on: the copy keeps what the server sends, encrypted;
    /// - what decrypts (a thumbnail, a file, a copy being saved) fails with
    ///   [`Error::PassphraseRequired`];
    /// - the user's changes wait for the passphrase, as when it was never set. One
    ///   being sent goes on: its names left encrypted;
    /// - a file being sent goes on, encrypted; one not read yet fails with
    ///   [`Error::PassphraseRequired`];
    /// - a file downloaded to be kept offline goes on: it is kept encrypted.
    pub fn forget_passphrase(&self, library: &str) {
        let keys = self.inner.lock().keys_of(library);
        self.inner.forget_keys(library, &keys);
    }

    /// Hides `library` from the user's lists (`hidden`), or shows it again, on the
    /// server ([`ServerApi::set_library_hidden`]), then in the local copy: its
    /// [`ServerLibraryForRead::hidden`] changes and [`MirrorEvent::Libraries`] is sent.
    /// The server sends no event for it. Needs the connection.
    pub async fn set_library_hidden(&self, library: &str, hidden: bool) -> Result<()> {
        let server = self
            .inner
            .lock()
            .connection
            .as_ref()
            .map(|connection| connection.server.clone())
            .ok_or_else(|| Error::Network {
                message: "not connected to the server".to_owned(),
                path: None,
            })?;
        server.set_library_hidden(library, hidden).await?;
        if let Some(mut stored) = self.inner.library(library) {
            stored.hidden = hidden;
            self.inner.keep_library(stored).await?;
        } else if !hidden {
            // Left out while hidden (`LibraryFilter::skip_hidden`): read from the server,
            // which sends no event for it.
            let listed = server.get_libraries().await?;
            if let Some(found) = listed.into_iter().find(|l| l.id == library) {
                self.inner.keep_library(found).await?;
            }
        }
        Ok(())
    }

    /// This mirror, not kept open.
    #[cfg(all(feature = "photos", not(target_arch = "wasm32")))]
    pub(crate) fn downgrade(&self) -> WeakMirror {
        WeakMirror(Arc::downgrade(&self.inner))
    }

    /// The keys of an encrypted library, set or not.
    #[cfg(all(feature = "app", not(target_arch = "wasm32")))]
    pub(crate) fn library_keys(&self, library: &str) -> KeyCell {
        self.inner.lock().keys_of(library)
    }

    /// Whether the passphrase of a library is set.
    pub fn has_passphrase(&self, library: &str) -> bool {
        self.inner
            .lock()
            .keys
            .get(library)
            .is_some_and(KeyCell::is_set)
    }

    // --- Reads

    /// The libraries, in the server's order.
    pub async fn libraries(&self) -> Result<Vec<ServerLibraryForRead>> {
        Ok(self.inner.lock().libraries.clone())
    }

    /// A library by id.
    pub async fn library(&self, library: &str) -> Result<Option<ServerLibraryForRead>> {
        Ok(self.inner.library(library))
    }

    /// A page of medias matching `query`: filters, sort and order as on the server,
    /// `limit` the page size. Give `next_page_key` back in `query.page_key` for the next
    /// page (a server key, `<value>|<id>`, works too).
    ///
    /// The mirror's keys are `#<offset>:<cursor>`: the position after the medias already
    /// given, counted from the server-style cursor the first page started from (empty
    /// when none), so later pages stay after that cursor.
    pub async fn medias(&self, library: &str, query: &MediaQuery) -> Result<MediaPage> {
        let mut query = query.clone();
        let (offset, cursor) = match query.page_key.take() {
            Some(key) if key.starts_with('#') => {
                let rest = &key[1..];
                let (offset, cursor) = rest.split_once(':').unwrap_or((rest, ""));
                let offset = offset
                    .parse::<usize>()
                    .map_err(|_| Error::transport(format!("invalid page key {key}")))?;
                (offset, (!cursor.is_empty()).then(|| cursor.to_owned()))
            }
            other => (0, other),
        };
        query.page_key = cursor.clone();
        let limit = query.limit;
        self.inner.place_hidden(library, &query).await?;
        let medias = self.inner.store.medias(library, query, offset).await?;
        let full = limit.is_some_and(|limit| limit > 0 && medias.len() >= limit);
        let next_page_key = full.then(|| {
            format!(
                "#{}:{}",
                offset + medias.len(),
                cursor.as_deref().unwrap_or_default()
            )
        });
        Ok(MediaPage {
            medias,
            next_page_key,
        })
    }

    /// `limit` medias matching `query` from position `offset`: for a grid that shows
    /// any part of the list. `query.page_key` and `query.limit` are ignored.
    pub async fn medias_at(
        &self,
        library: &str,
        query: &MediaQuery,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<MediaItem>> {
        let query = MediaQuery {
            page_key: None,
            limit: Some(limit),
            ..query.clone()
        };
        self.inner.place_hidden(library, &query).await?;
        self.inner.store.medias(library, query, offset).await
    }

    /// The number of medias matching `query`.
    pub async fn count_medias(&self, library: &str, query: &MediaQuery) -> Result<u64> {
        let query = MediaQuery {
            page_key: None,
            limit: None,
            ..query.clone()
        };
        self.inner.place_hidden(library, &query).await?;
        self.inner.store.count_medias(library, query).await
    }

    /// How many medias of a library each person is in, by the person's id; those in none
    /// are left out.
    pub async fn people_media_counts(&self, library: &str) -> Result<BTreeMap<String, u64>> {
        self.inner.store.people_media_counts(library).await
    }

    /// The medias matching `query` that have a position, grouped into map cells of
    /// `cell` degrees: see [`MirrorStore::media_geo`]. `cell` is kept between 0.0001
    /// and 180 degrees, as the server; `query.gps_square` limits the cells to an area.
    pub async fn media_geo(
        &self,
        library: &str,
        query: &MediaQuery,
        cell: f64,
    ) -> Result<Vec<MediaGeoCell>> {
        let cell = crate::library::media_geo_cell(cell)?;
        let query = MediaQuery {
            page_key: None,
            limit: None,
            ..query.clone()
        };
        // Those of an encrypted library with a keyring are in the records of its medias.
        self.inner.hidden(library).await?;
        self.inner.store.media_geo(library, query, cell).await
    }

    /// The date the medias matching `query` are sorted by, one for each, in its order:
    /// the media [`Self::medias_at`] reads at a position has the date at that position,
    /// `None` without one. For a sort by a date (taken, added, modified); another one
    /// gives none at all.
    pub async fn media_dates(&self, library: &str, query: &MediaQuery) -> Result<Vec<Option<i64>>> {
        if !matches!(
            query.sort,
            RsSort::Created | RsSort::Added | RsSort::Modified
        ) {
            return Ok(Vec::new());
        }
        let query = MediaQuery {
            page_key: None,
            limit: None,
            ..query.clone()
        };
        self.inner.place_hidden(library, &query).await?;
        self.inner.store.media_dates(library, query).await
    }

    /// The shape ([`media_shape`](crate::library::media_shape)) of every media matching
    /// `query`, in its order: the media [`Self::medias_at`] reads at a position has the
    /// shape at that position, and there are as many as [`Self::count_medias`] counts.
    pub async fn media_shapes(&self, library: &str, query: &MediaQuery) -> Result<Vec<f32>> {
        let query = MediaQuery {
            page_key: None,
            limit: None,
            ..query.clone()
        };
        self.inner.place_hidden(library, &query).await?;
        self.inner.store.media_shapes(library, query).await
    }

    /// The video codecs the medias of a library have, as they are written there, in lower
    /// case and by name. [`MediaQuery::vcodec`] finds each, with the other spellings of the
    /// same codec ("avc1" with "h264").
    pub async fn video_codecs(&self, library: &str) -> Result<Vec<String>> {
        let codecs = self.inner.store.video_codecs(library).await?;
        Ok(codecs.into_iter().collect())
    }

    /// Where media `id` is among the medias matching `query`, in its order (the position
    /// [`Self::medias_at`] reads it at): `None` when it does not match.
    pub async fn media_position(
        &self,
        library: &str,
        query: &MediaQuery,
        id: &str,
    ) -> Result<Option<u64>> {
        let query = MediaQuery {
            page_key: None,
            limit: None,
            ..query.clone()
        };
        self.inner.place_hidden(library, &query).await?;
        self.inner.store.media_position(library, query, id).await
    }

    /// Those of `ids` among the medias matching `query`, each once, in no particular
    /// order: for a grid to tell whether medias that changed still belong in it.
    pub async fn medias_matching(
        &self,
        library: &str,
        query: &MediaQuery,
        mut ids: Vec<String>,
    ) -> Result<Vec<String>> {
        ids.sort_unstable();
        ids.dedup();
        let query = MediaQuery {
            page_key: None,
            limit: None,
            ..query.clone()
        };
        self.inner.place_hidden(library, &query).await?;
        self.inner.store.medias_matching(library, query, ids).await
    }

    /// Whether a library's medias were synced in full once: until then, its first sync
    /// is still copying it.
    pub async fn synced_once(&self, library: &str) -> Result<bool> {
        let state = self.inner.store.sync_state(library).await?;
        Ok(state.is_some_and(|s| s.watermarks.contains_key(&SyncKind::Medias)))
    }

    /// A media by id.
    pub async fn media(&self, library: &str, id: &str) -> Result<Option<MediaItem>> {
        self.inner.store.media(library, id).await
    }

    /// The number of items of a kind in a library.
    pub async fn count(&self, library: &str, kind: SyncKind) -> Result<u64> {
        self.inner.store.count(library, kind).await
    }

    async fn items<T: serde::de::DeserializeOwned>(
        &self,
        library: &str,
        kind: SyncKind,
        serie: Option<&str>,
    ) -> Result<Vec<T>> {
        let values = self
            .inner
            .store
            .items(library, kind, serie.map(str::to_owned))
            .await?;
        values
            .into_iter()
            .map(|value| {
                serde_json::from_value(value).map_err(|e| {
                    Error::storage(format!("local copy: unreadable {}: {e}", kind.name()))
                })
            })
            .collect()
    }

    /// The tags of a library, by name.
    pub async fn tags(&self, library: &str) -> Result<Vec<Tag>> {
        self.items(library, SyncKind::Tags, None).await
    }

    /// The people of a library, by name.
    pub async fn people(&self, library: &str) -> Result<Vec<Person>> {
        self.items(library, SyncKind::People, None).await
    }

    /// The series of a library, by name, with their relations.
    pub async fn series(&self, library: &str) -> Result<Vec<ItemWithRelations<Serie>>> {
        self.items(library, SyncKind::Series, None).await
    }

    /// The movies of a library, by name, with their relations.
    pub async fn movies(&self, library: &str) -> Result<Vec<ItemWithRelations<Movie>>> {
        self.items(library, SyncKind::Movies, None).await
    }

    /// The episodes of a library (of one series when `serie` is given), by series,
    /// season and number.
    pub async fn episodes(&self, library: &str, serie: Option<&str>) -> Result<Vec<Episode>> {
        self.items(library, SyncKind::Episodes, serie).await
    }

    /// The books of a library, by name, with their relations.
    pub async fn books(&self, library: &str) -> Result<Vec<ItemWithRelations<Book>>> {
        self.items(library, SyncKind::Books, None).await
    }

    /// The channels of a live TV library, by name, with their streams and groups.
    pub async fn channels(&self, library: &str) -> Result<Vec<Channel>> {
        self.items(library, SyncKind::Channels, None).await
    }

    /// The keys of an encrypted library that is unlocked: what reads its names
    /// (`crate::texts`).
    #[cfg(feature = "app")]
    pub(crate) fn keys(&self, library: &str) -> Option<Arc<LibraryKeys>> {
        self.inner.keys_of(library)
    }

    /// The thumbnail of a media: from the disk cache, or fetched and cached. Decrypted
    /// in an encrypted library (set its passphrase first); it stays encrypted on disk.
    pub async fn thumb(&self, library: &str, media: &Media) -> Result<Vec<u8>> {
        let encrypted = self.inner.library(library).is_some_and(|l| l.is_crypted());
        let keys = encrypted.then(|| self.inner.lock().keys_of(library));
        // Locked, nothing is fetched.
        keys.as_ref().map(KeyCell::get).transpose()?;
        let data = self.inner.thumb_raw(library, media).await?;
        match keys {
            // Read again: the library may have been locked meanwhile.
            Some(keys) => keys.get()?.read_thumb(media, &data),
            None => Ok(data),
        }
    }

    /// The file of a media's thumbnail, as [`Self::thumb`] gets it (from the disk cache,
    /// or fetched and cached), without reading it: for an app that shows images by
    /// path. A new thumbnail on the server (its `thumbv`) is a new file and the older
    /// one is removed, so an app that keys images by path sees the change. A file can
    /// go later (the cache's size limit, a newer version, [`Self::clear_thumbs`]): ask
    /// again when one fails to open.
    ///
    /// `None` when no file can stand for it: in an encrypted library (its thumbnails
    /// stay encrypted on disk: use [`Self::thumb`]), with a [`ThumbStore`] without
    /// files ([`ThumbStore::has_paths`]), or when it could not be stored.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn thumb_file(&self, library: &str, media: &Media) -> Result<Option<PathBuf>> {
        if self.inner.library(library).is_some_and(|l| l.is_crypted()) {
            return Ok(None);
        }
        self.inner.thumb_file(library, media).await
    }

    /// The files of the thumbnails of `medias` already cached at their current
    /// version, in the order of `medias`, without fetching any: a grid's page at once,
    /// in one store query. A missing or outdated one is `None` (fetch it with
    /// [`Self::thumb_file`]), and so is every one in an encrypted library.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn cached_thumb_files(
        &self,
        library: &str,
        medias: &[Media],
    ) -> Result<Vec<Option<PathBuf>>> {
        if self.inner.library(library).is_some_and(|l| l.is_crypted()) {
            return Ok(vec![None; medias.len()]);
        }
        self.inner.cached_thumb_files(library, medias).await
    }

    /// A page (1-based) of an album, as an image: from the disk cache, or fetched and
    /// cached with the thumbnails (their size limit counts it, the least recently used
    /// go first), so a page read once is read again offline. The cache holds it as the
    /// server sent it, encrypted in an encrypted library, and follows the album's file:
    /// another file (its hash or its size) is read again.
    pub async fn album_page(&self, library: &str, media: &Media, page: u32) -> Result<Vec<u8>> {
        let encrypted = self.inner.library(library).is_some_and(|l| l.is_crypted());
        let keys = encrypted.then(|| self.inner.lock().keys_of(library));
        // Locked, nothing is fetched.
        keys.as_ref().map(KeyCell::get).transpose()?;
        let id = media.id.as_str();
        let hash = media.md5.as_deref().unwrap_or_default();
        // The size of one with a record is the encrypted file's or the plain one's, as it
        // was read or not.
        let version = match media.record {
            Some(_) => hash.to_owned(),
            None => format!("{hash}:{}", media.size.unwrap_or(0)),
        };
        let data = (self.inner)
            .cached_image(
                library,
                &format!("page.{page}.{id}"),
                version,
                |api| async move {
                    let query = MediaFileQuery {
                        page: Some(page),
                        ..Default::default()
                    };
                    let data = api.get_media_stored(id, &query).await?;
                    // Never kept: the cache reads an empty entry as an item without image.
                    match data.is_empty() {
                        true => Err(Error::malformed("the server sent an empty page", None)),
                        false => Ok(data),
                    }
                },
            )
            .await?;
        match keys {
            // Read again: the library may have been locked meanwhile.
            Some(keys) => keys.get()?.read_file(media, &data),
            None => Ok(data),
        }
    }

    /// Removes the cached images of one library (thumbnails, posters, pages of albums),
    /// files and records, for the user to free their room or to have them fetched
    /// again: they come back as they are shown. Everything else stays: the library's
    /// items, the changes waiting, the files kept offline. One being fetched meanwhile
    /// is stored once it arrives. The full-size photos are another cache
    /// (`FullPhotos::clear_library`).
    pub async fn clear_library_images(&self, library: &str) -> Result<()> {
        let thumbs = &self.inner.thumbs;
        let _publishing = thumbs.publish_all().await;
        thumbs.remove_library(library).await;
        self.inner.store.clear_library_thumbs(library).await
    }

    /// Reads a library again from scratch: the next sync, asked now, fetches every item
    /// whatever the copy has, and removes those the server no longer lists. For a copy
    /// the user finds wrong. It stays readable meanwhile, with the changes waiting,
    /// which are sent as usual; an interrupted one goes on at the next sync. An error
    /// when not connected: nothing changes.
    pub fn reread_library(&self, library: &str) -> Result<()> {
        if self.library_api(library).is_none() {
            return Err(not_connected());
        }
        self.inner.lock().reread.insert(library.to_owned());
        self.inner.enqueue(library, true);
        Ok(())
    }

    /// Removes every cached thumbnail and image (files and records) of this open
    /// mirror, as when the user signs out. One being fetched meanwhile is stored once
    /// it arrives.
    pub async fn clear_thumbs(&self) -> Result<()> {
        let thumbs = &self.inner.thumbs;
        let _publishing = thumbs.publish_all().await;
        thumbs.clear().await;
        self.inner.store.clear_thumbs().await
    }

    /// A small image of a person (their portrait), a series, a movie or a book (its
    /// poster), or an episode (its still), for a list or a picker: [`Self::artwork`] of its
    /// [`ImageType::Poster`] at [`ImageSize::Thumb`].
    pub async fn item_image(&self, library: &str, item: &ItemImage) -> Result<Option<Vec<u8>>> {
        (self.artwork(library, item, ImageType::Poster, Some(ImageSize::Thumb))).await
    }

    /// An image of an item: a person's portrait, a book's cover, a series' or a movie's poster,
    /// background or card (a 16:9 image; the server gives the background without one),
    /// an episode's still (the series' card or background without one; an episode has
    /// only that one, whatever `kind`). From the disk cache, or fetched and cached with
    /// the thumbnails (their size limit counts it; offline it is read from there).
    /// `None` when it has none. A `Custom` size or kind is refused: the server cannot
    /// read one. Without the image asked, a series or a movie gives another one of its
    /// own (`defaulting`).
    ///
    /// `size` `None` is the original image, as large as the server stored it: the
    /// server makes every other size 512 pixels wide (it reads `large` as `small`), too
    /// small for a backdrop across a window.
    ///
    /// The cache follows the item's version of that image (`posterv`, `backgroundv`,
    /// `cardv`; an episode's `modified`). At 0 the server may still make one on the
    /// first request (a person's best face, an external source) and then raises the
    /// version: so it is asked once, and a "not found" is cached too (an empty entry),
    /// never asked again until a new image raises the version.
    pub async fn artwork(
        &self,
        library: &str,
        item: &ItemImage,
        kind: ImageType,
        size: Option<ImageSize>,
    ) -> Result<Option<Vec<u8>>> {
        let options = artwork_options(item, &kind, &size);
        let version = self.artwork_versions(library, [item]).await?.pop();
        let read = self
            .inner
            .cached_image(
                library,
                &item.key(&kind, &size),
                version.unwrap_or_default(),
                |api| fetch_artwork(api, item, options),
            )
            .await?;
        Ok((!read.is_empty()).then_some(read))
    }

    /// The file of an item's image, as [`Self::artwork`] gets it (from the disk cache,
    /// or fetched and cached), without reading it: for an app that shows images by
    /// path. The file is the server's as it sent it (WebP, a JPEG or PNG it kept).
    /// A new image on the server (a new version) is a new file and the older one is
    /// removed; a file can go later (the cache's size limit, [`Self::clear_thumbs`]):
    /// ask again when one fails to open. A person's or a series' small image
    /// ([`Self::item_image`]) is its [`ImageType::Poster`] at [`ImageSize::Thumb`].
    ///
    /// `None` when it has none, or when no file can stand for it: in an encrypted
    /// library (use [`Self::artwork`]), with a [`ThumbStore`] without files, or when it
    /// could not be stored.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn artwork_file(
        &self,
        library: &str,
        item: &ItemImage,
        kind: ImageType,
        size: Option<ImageSize>,
    ) -> Result<Option<PathBuf>> {
        if self.inner.library(library).is_some_and(|l| l.is_crypted()) {
            return Ok(None);
        }
        let options = artwork_options(item, &kind, &size);
        let version = self.artwork_versions(library, [item]).await?.pop();
        let key = item.key(&kind, &size);
        (self.inner)
            .image_file(library, &key, version.unwrap_or_default(), |api| {
                fetch_artwork(api, item, options)
            })
            .await
    }

    /// The files of the item images `requests` asks for, already cached at their
    /// current version, in the order of `requests`, without fetching any: a screen's
    /// posters at once, in one query of the cache's records (plus one of the series
    /// when it asks for episodes' stills). A missing or outdated one, one its server
    /// does not have, or one whose file is gone is `None` (fetch it with
    /// [`Self::artwork_file`]), and so is every one in an encrypted library.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn cached_artwork_files(
        &self,
        library: &str,
        requests: &[ArtworkRequest],
    ) -> Result<Vec<Option<PathBuf>>> {
        if self.inner.library(library).is_some_and(|l| l.is_crypted()) {
            return Ok(vec![None; requests.len()]);
        }
        let versions = (self.artwork_versions(library, requests.iter().map(|r| &r.item))).await?;
        let wanted: Vec<(String, String)> = (requests.iter())
            .zip(versions)
            .map(|(request, version)| (request.item.key(&request.kind, &request.size), version))
            .collect();
        self.inner.cached_files(library, &wanted).await
    }

    /// The versions of the images of `items`, in order: [`ItemImage::version`], and an
    /// episode's with its series' card and background (without a still, the server
    /// gives one of those: a new one is another image too). The series are read in
    /// one call.
    async fn artwork_versions<'a>(
        &self,
        library: &str,
        items: impl IntoIterator<Item = &'a ItemImage>,
    ) -> Result<Vec<String>> {
        let items: Vec<&ItemImage> = items.into_iter().collect();
        let mut series: Vec<String> = (items.iter())
            .filter_map(|item| match item {
                ItemImage::Episode { serie, .. } => Some(serie.clone()),
                _ => None,
            })
            .collect();
        series.sort();
        series.dedup();
        let series: HashMap<String, Serie> = if series.is_empty() {
            HashMap::new()
        } else {
            (self.items_by_id::<ItemWithRelations<Serie>>(library, SyncKind::Series, series))
                .await?
                .into_iter()
                .map(|serie| (serie.item.id.clone(), serie.item))
                .collect()
        };
        Ok((items.into_iter())
            .map(|item| match item {
                ItemImage::Episode { serie, version, .. } => match series.get(serie) {
                    Some(serie) => format!("{version}.{}.{}", serie.cardv, serie.backgroundv),
                    None => version.clone(),
                },
                item => item.version().to_owned(),
            })
            .collect())
    }

    /// The total size of the thumbnail cache, in bytes.
    pub async fn thumbs_size(&self) -> Result<u64> {
        self.inner.store.thumbs_size().await
    }

    /// How many writes of `kinds` the copy told in `library` since it opened (each
    /// [`MirrorEvent::Changed`] counts once per kind it holds). Counted as the write is
    /// told, before any subscriber hears of it: the same count before and after a read
    /// means none of those kinds changed in between, so what was read from them can be
    /// kept until the count moves (`ServerCopy::catalog`).
    pub fn write_count(&self, library: &str, kinds: &[SyncKind]) -> u64 {
        self.inner.write_count(library, kinds)
    }
}

/// What the server is asked for an item's image: a person has one portrait, the
/// server's without a kind (asked as a poster, an older server reads another file,
/// which may be a stale one); another image of a series or a movie stands in for a
/// missing one, as in the other apps, while a person without a portrait shows
/// initials instead.
fn artwork_options(
    item: &ItemImage,
    kind: &ImageType,
    size: &Option<ImageSize>,
) -> ImageRequestOptions {
    let person = matches!(item, ItemImage::Person { .. });
    ImageRequestOptions {
        size: size.clone(),
        kind: (!person).then(|| kind.clone()),
        defaulting: !person,
    }
}

/// Fetches an item's image; one the server does not have is empty bytes, cached as
/// none.
async fn fetch_artwork(
    api: LibraryApi,
    item: &ItemImage,
    options: ImageRequestOptions,
) -> Result<Vec<u8>> {
    let image = match item {
        ItemImage::Person { id, .. } => api.get_person_image(id, &options).await,
        ItemImage::Serie { id, .. } => api.get_serie_image(id, &options).await,
        ItemImage::Movie { id, .. } => api.get_movie_image(id, &options).await,
        ItemImage::Book { id, .. } => api.get_book_image(id, &options).await,
        ItemImage::Channel { id, .. } => api.get_channel_image(id, &options).await,
        ItemImage::Episode {
            serie,
            season,
            number,
            ..
        } => {
            // The server reads no kind for an episode: its still.
            let options = ImageRequestOptions {
                size: options.size,
                kind: None,
                defaulting: true,
            };
            (api.get_episode_image(serie, *season, *number, &options)).await
        }
    };
    match image {
        Err(Error::NotFound { .. }) => Ok(Vec::new()),
        image => image,
    }
}

/// One item image asked of the cache ([`Mirror::cached_artwork_files`]): the
/// arguments of [`Mirror::artwork_file`].
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ArtworkRequest {
    pub item: ItemImage,
    pub kind: ImageType,
    /// `None`: the original image.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub size: Option<ImageSize>,
}

/// An item with images of its own, for [`Mirror::item_image`] and [`Mirror::artwork`]:
/// which item, and the version of its images. Built from the item
/// (`ItemImage::from(&movie)`) or from a summary that carries one, so the version
/// rule is written once, here.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ItemImage {
    /// A person's portrait.
    Person { id: String, version: String },
    /// A series' poster, background or card.
    Serie { id: String, version: String },
    /// A movie's poster, background or card.
    Movie { id: String, version: String },
    /// An episode's still: its series, season and number.
    Episode {
        serie: String,
        season: u32,
        number: u32,
        version: String,
    },
    /// A book's cover (its poster).
    Book { id: String, version: String },
    /// A live TV channel's logo (its poster).
    Channel { id: String, version: String },
}

impl From<&Person> for ItemImage {
    fn from(person: &Person) -> Self {
        // `.1`: asked without a kind since; one cached before was asked as a poster,
        // and may be a stale file the server kept beside the portrait.
        ItemImage::Person {
            id: person.id.clone(),
            version: format!("{}.1", person.posterv),
        }
    }
}

/// A series' or a movie's version follows all three of its images: without the one
/// asked, the server gives another (`defaulting`), so a new one of any may change it.
fn three_images(posterv: u64, backgroundv: u64, cardv: u64) -> String {
    format!("{posterv}.{backgroundv}.{cardv}")
}

impl From<&Serie> for ItemImage {
    fn from(serie: &Serie) -> Self {
        ItemImage::Serie {
            id: serie.id.clone(),
            version: three_images(serie.posterv, serie.backgroundv, serie.cardv),
        }
    }
}

impl From<&Movie> for ItemImage {
    fn from(movie: &Movie) -> Self {
        ItemImage::Movie {
            id: movie.id.clone(),
            version: three_images(movie.posterv, movie.backgroundv, movie.cardv),
        }
    }
}

impl From<&Episode> for ItemImage {
    fn from(episode: &Episode) -> Self {
        // No version of its own: a change of the episode may bring a new still.
        ItemImage::Episode {
            serie: episode.serie.clone(),
            season: episode.season,
            number: episode.number,
            version: episode.modified.to_string(),
        }
    }
}

impl From<&Book> for ItemImage {
    fn from(book: &Book) -> Self {
        // No version of its own either: a cover uploaded alone shows once the book
        // changes again (a metadata refresh brings both).
        ItemImage::Book {
            id: book.id.clone(),
            version: book.modified.to_string(),
        }
    }
}

impl From<&Channel> for ItemImage {
    fn from(channel: &Channel) -> Self {
        // A logo uploaded raises `posterv`; a new one in the playlist changes the
        // channel (`modified`).
        ItemImage::Channel {
            id: channel.id.clone(),
            version: format!(
                "{}.{}",
                channel.posterv.unwrap_or(0),
                channel.modified.unwrap_or(0)
            ),
        }
    }
}

impl ItemImage {
    /// The version of its images: raised by the server with each new one.
    pub fn version(&self) -> &str {
        match self {
            ItemImage::Person { version, .. }
            | ItemImage::Serie { version, .. }
            | ItemImage::Movie { version, .. }
            | ItemImage::Episode { version, .. }
            | ItemImage::Book { version, .. }
            | ItemImage::Channel { version, .. } => version,
        }
    }

    /// Its key in the thumbnail cache, apart from the medias' ids (which hold no dot).
    /// A poster at the thumbnail size keeps the key it always had.
    fn key(&self, kind: &ImageType, size: &Option<ImageSize>) -> String {
        let item = match self {
            ItemImage::Person { id, .. } => format!("person.{id}"),
            ItemImage::Serie { id, .. } => format!("serie.{id}"),
            ItemImage::Movie { id, .. } => format!("movie.{id}"),
            ItemImage::Episode {
                serie,
                season,
                number,
                ..
            } => format!("episode.{serie}x{season}x{number}"),
            ItemImage::Book { id, .. } => format!("book.{id}"),
            ItemImage::Channel { id, .. } => format!("channel.{id}"),
        };
        let size = match size {
            Some(size) => size.to_string(),
            None => "original".to_owned(),
        };
        match (self, kind, size.as_str()) {
            (ItemImage::Person { .. } | ItemImage::Serie { .. }, ImageType::Poster, "thumb") => {
                item
            }
            // One image per size: an episode's still whatever the kind asked.
            (ItemImage::Episode { .. }, _, _) => format!("{item}.still.{size}"),
            (_, kind, _) => format!("{item}.{kind}.{size}"),
        }
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn emit(&self, event: MirrorEvent) {
        match &event {
            MirrorEvent::Changed { library, changes } => self.count(library, changes.keys()),
            // What was read of it is decrypted, or partly: not to keep.
            MirrorEvent::Locked { library } => self.count(library, &SyncKind::ALL),
            _ => {}
        }
        // No receiver is not an error.
        let _ = self.events.send(event);
    }

    /// Counts a write of `kinds` ([`Mirror::write_count`]).
    fn count<'a>(&self, library: &str, kinds: impl IntoIterator<Item = &'a SyncKind>) {
        let mut writes = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        let counts = writes.entry(library.to_owned()).or_default();
        for kind in kinds {
            *counts.entry(*kind).or_default() += 1;
        }
    }

    /// [`Mirror::write_count`].
    fn write_count(&self, library: &str, kinds: &[SyncKind]) -> u64 {
        let writes = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        (writes.get(library)).map_or(0, |counts| {
            (kinds.iter()).filter_map(|kind| counts.get(kind)).sum()
        })
    }

    fn set_status(&self, library: &str, status: LibrarySyncState) {
        self.lock()
            .statuses
            .insert(library.to_owned(), status.clone());
        self.emit(MirrorEvent::Sync {
            library: library.to_owned(),
            state: status,
        });
    }

    fn set_connection(&self, connection: ConnectionState) {
        self.lock().connection_state = Some(connection.clone());
        self.emit(MirrorEvent::Connection(connection));
    }

    fn library(&self, library: &str) -> Option<ServerLibraryForRead> {
        self.lock()
            .libraries
            .iter()
            .find(|l| l.id == library)
            .cloned()
    }

    fn api(&self, library: &str) -> Option<LibraryApi> {
        self.lock()
            .connection
            .as_ref()
            .and_then(|c| c.apis.get(library).cloned())
    }

    /// Queues a library; `first` puts it at the front. A running one syncs again after.
    fn enqueue(&self, library: &str, first: bool) {
        {
            // Queued and told under one lock: a worker that takes it at once tells what
            // it does after, so a sync that ended never reads as queued.
            let mut state = self.lock();
            if state.connection.is_none() || !state.libraries.iter().any(|l| l.id == library) {
                return;
            }
            if state.running.contains(library) {
                state.again.insert(library.to_owned());
                return;
            }
            state.pending.retain(|l| l != library);
            if first {
                state.pending.push_front(library.to_owned());
            } else {
                state.pending.push_back(library.to_owned());
            }
            (state.statuses).insert(library.to_owned(), LibrarySyncState::Queued);
            self.emit(MirrorEvent::Sync {
                library: library.to_owned(),
                state: LibrarySyncState::Queued,
            });
        }
        self.queue_changed.notify_waiters();
    }

    /// Queues every library, the priority one first.
    fn enqueue_all(&self) {
        let (libraries, priority) = {
            let state = self.lock();
            let ids: Vec<String> = state.libraries.iter().map(|l| l.id.clone()).collect();
            (ids, state.priority.clone())
        };
        for library in &libraries {
            self.enqueue(library, false);
        }
        if let Some(priority) = priority {
            self.enqueue(&priority, true);
        }
    }

    /// The next library to sync: the priority one when it waits, else the oldest.
    /// `None` when this connection ended, `Some(None)` when nothing waits.
    fn next(&self, epoch: u64) -> Option<Option<(String, LibraryApi)>> {
        let mut state = self.lock();
        if state.epoch != epoch {
            return None;
        }
        loop {
            let index = state
                .priority
                .as_ref()
                .and_then(|p| state.pending.iter().position(|l| l == p))
                .unwrap_or(0);
            let Some(library) = state.pending.remove(index) else {
                return Some(None);
            };
            let api = state
                .connection
                .as_ref()
                .and_then(|c| c.apis.get(&library).cloned());
            // A library the server no longer lists is skipped.
            if let Some(api) = api {
                state.running.insert(library.clone());
                return Some(Some((library, api)));
            }
        }
    }

    /// Stops the sync and the live events of the current connection.
    fn disconnect(&self) {
        self.stop(None, ConnectionState::Disconnected);
    }

    /// The server refused the token of connection `epoch`: it stops, told as
    /// [`ConnectionState::Refused`]. A token is not asked again until the next connect.
    fn refuse(&self, epoch: u64, reason: String) {
        self.stop(Some(epoch), ConnectionState::Refused(reason));
    }

    /// Stops the current connection (only when it is `epoch`'s, when given); a mirror
    /// that was connected then tells `end`.
    fn stop(&self, epoch: Option<u64>, end: ConnectionState) {
        let (connection, prefetch, queued) = {
            let mut state = self.lock();
            if epoch.is_some_and(|epoch| epoch != state.epoch) {
                return;
            }
            state.epoch += 1;
            state.connecting = false;
            state.again.clear();
            state.viewing_due.clear();
            state.retries.clear();
            state.running.clear();
            let queued: Vec<String> = state.pending.drain(..).collect();
            (state.connection.take(), state.prefetch.take(), queued)
        };
        let was_connected = connection.is_some();
        if let Some(connection) = connection {
            for task in connection.tasks {
                task.abort();
            }
        }
        if let Some((_, task)) = prefetch {
            task.abort();
        }
        let interrupted: Vec<String> = {
            let state = self.lock();
            state
                .statuses
                .iter()
                .filter(|(_, s)| {
                    matches!(s, LibrarySyncState::Queued | LibrarySyncState::Syncing(_))
                })
                .map(|(id, _)| id.clone())
                .collect()
        };
        for library in interrupted.into_iter().chain(queued) {
            self.set_status(&library, LibrarySyncState::Idle);
        }
        if was_connected {
            self.set_connection(end);
        }
        self.idle.notify_waiters();
    }

    /// Marks whether a connection attempt of `epoch` is fetching the libraries.
    fn set_connecting(&self, epoch: u64, connecting: bool) {
        {
            let mut state = self.lock();
            if state.epoch != epoch {
                return;
            }
            state.connecting = connecting;
        }
        if !connecting {
            self.idle.notify_waiters();
        }
    }

    /// Queues a failed library again after a delay that grows with each failure in a
    /// row: without it, a sync that failed once would wait for a reconnection of the
    /// event stream, which may never come.
    fn schedule_retry(self: &Arc<Self>, library: &str, epoch: u64) {
        let failures = {
            let mut state = self.lock();
            if state.epoch != epoch {
                return;
            }
            let failures = state.retries.entry(library.to_owned()).or_insert(0);
            *failures = failures.saturating_add(1);
            *failures
        };
        let delay = RETRY_DELAY
            .saturating_mul(1 << (failures - 1).min(16))
            .min(MAX_RETRY_DELAY);
        // Weak: a pending retry does not keep a dropped mirror alive.
        let inner = Arc::downgrade(self);
        let library = library.to_owned();
        let sleep = self.runtime.sleep(delay);
        self.runtime.spawn(Box::pin(async move {
            sleep.await;
            if let Some(inner) = inner.upgrade()
                && inner.lock().epoch == epoch
            {
                inner.enqueue(&library, false);
            }
        }));
    }

    /// The connection `epoch` was made: what the user did on another device in every
    /// library is read once, after its catch-up.
    fn viewing_due(&self, epoch: u64) {
        let mut state = self.lock();
        if state.epoch != epoch {
            return;
        }
        state.viewing_due = (state.libraries.iter())
            .map(|library| library.id.clone())
            .collect();
    }

    /// Once per connection, right after a library's first sync that succeeded: what
    /// the user watched or where they stopped on another device, which a sync from a
    /// watermark never brings (the server leaves `modified` alone). A sync that read
    /// the library's movies, episodes or books in full (`full`) brought it already.
    /// Then the medias' ratings and progress changed since the last time, in any
    /// library. A failure waits for the next connection; what is written is told like a
    /// sync's.
    async fn catch_up_viewing(&self, api: &LibraryApi, full: &[SyncKind], epoch: u64) {
        let library = api.id();
        {
            let mut state = self.lock();
            if state.epoch != epoch || !state.viewing_due.remove(library) {
                return;
            }
        }
        let kind = (self.library(library)).and_then(|l| viewing::viewing_kind(&l.kind));
        if let Some(kind) = kind
            && !full.contains(&kind)
        {
            let _ = self.refresh_viewing(api, kind).await;
        }
        let _ = self.catch_up_medias(api).await;
    }

    fn done(&self, library: &str, epoch: u64) {
        let again = {
            let mut state = self.lock();
            if state.epoch != epoch {
                return;
            }
            state.running.remove(library);
            state.again.remove(library)
        };
        if again {
            self.enqueue(library, false);
        }
        self.idle.notify_waiters();
    }

    /// Updates the library list from the server.
    async fn refresh_libraries(self: &Arc<Self>, server: &ServerApi, epoch: u64) -> Result<()> {
        let mut libraries = server.get_libraries().await?;
        for library in &mut libraries {
            self.recall_keyring(library).await?;
        }
        libraries.retain(|l| self.options.libraries.keeps(l));
        // Another connection took over: its list is newer.
        if self.lock().epoch != epoch {
            return Ok(());
        }
        let removed = self.store.set_libraries(libraries.clone()).await?;
        {
            let mut state = self.lock();
            if state.epoch != epoch {
                return Ok(());
            }
            let apis = (libraries.iter())
                .map(|library| {
                    let keys = state.keys_of(&library.id);
                    let api = server.library(library.clone()).sharing(keys);
                    (library.id.clone(), api)
                })
                .collect();
            if let Some(connection) = state.connection.as_mut() {
                connection.apis = apis;
            }
            for library in &libraries {
                state
                    .statuses
                    .entry(library.id.clone())
                    .or_insert(LibrarySyncState::Idle);
            }
            for id in &removed {
                self.queue.forget(id);
                state.statuses.remove(id);
                state.forget_keys(id);
                state.pending.retain(|l| l != id);
            }
            state.libraries = libraries.clone();
        }
        for id in &removed {
            self.forget_hidden(id);
            self.thumbs.remove_library(id).await;
        }
        for library in &libraries {
            self.follow_keyring(&library.id).await?;
        }
        self.emit(MirrorEvent::Libraries);
        Ok(())
    }

    /// Adds or updates one library, or removes it (and its data) when the filter
    /// leaves it out now.
    async fn keep_library(self: &Arc<Self>, mut library: ServerLibraryForRead) -> Result<()> {
        self.recall_keyring(&mut library).await?;
        if self.options.libraries.keeps(&library) {
            self.put_library(library).await
        } else if self.library(&library.id).is_some() {
            self.remove_library(&library.id).await
        } else {
            Ok(())
        }
    }

    /// Adds or updates one library (a live event).
    async fn put_library(self: &Arc<Self>, library: ServerLibraryForRead) -> Result<()> {
        self.store.put_library(library.clone()).await?;
        let sync = {
            let mut state = self.lock();
            let keys = state.keys_of(&library.id);
            if let Some(connection) = state.connection.as_mut() {
                let api = connection.server.library(library.clone()).sharing(keys);
                connection.apis.insert(library.id.clone(), api);
            }
            match state.libraries.iter_mut().find(|l| l.id == library.id) {
                Some(existing) => {
                    // Restored: the sync reads it all again (`SyncState::database_restored`).
                    let restored = existing.database_restored != library.database_restored;
                    *existing = library.clone();
                    restored
                }
                None => {
                    state
                        .statuses
                        .insert(library.id.clone(), LibrarySyncState::Idle);
                    state.libraries.push(library.clone());
                    true
                }
            }
        };
        self.follow_keyring(&library.id).await?;
        self.emit(MirrorEvent::Libraries);
        if sync {
            self.enqueue(&library.id, false);
        }
        Ok(())
    }

    /// Removes one library and its data (a live event).
    async fn remove_library(&self, library: &str) -> Result<()> {
        self.store.remove_library(library).await?;
        self.queue.forget(library);
        {
            let mut state = self.lock();
            state.libraries.retain(|l| l.id != library);
            state.statuses.remove(library);
            state.forget_keys(library);
            state.pending.retain(|l| l != library);
            if let Some(connection) = state.connection.as_mut() {
                connection.apis.remove(library);
            }
        }
        self.forget_hidden(library);
        self.thumbs.remove_library(library).await;
        self.emit(MirrorEvent::Libraries);
        Ok(())
    }

    /// Fetches the thumbnails of the newest medias of the priority library ahead.
    fn start_prefetch(self: &Arc<Self>, library: &str) {
        let count = self.options.prefetch_thumbs;
        if count == 0 {
            return;
        }
        let mut state = self.lock();
        if state.priority.as_deref() != Some(library)
            || state
                .prefetch
                .as_ref()
                .is_some_and(|(id, task)| id == library && !task.is_finished())
        {
            return;
        }
        let inner = self.clone();
        let id = library.to_owned();
        let prefetch = Box::pin(async move {
            let query = MediaQuery {
                sort: crate::types::media::RsSort::Added,
                limit: Some(count),
                ..Default::default()
            };
            let Ok(medias) = inner.store.medias(&id, query, 0).await else {
                return;
            };
            let room = inner.options.thumbs_limit / 10 * 9;
            for media in medias {
                if inner.store.thumbs_size().await.unwrap_or(u64::MAX) >= room {
                    break;
                }
                // A failed thumbnail is fetched again when shown.
                let _ = inner.thumb_raw(&id, &media.item).await;
            }
        });
        let task = runtime::spawn(self.runtime.as_ref(), prefetch);
        if let Some((_, previous)) = state.prefetch.replace((library.to_owned(), task)) {
            previous.abort();
        }
    }
}

/// Syncs queued libraries until the connection ends.
async fn run_worker(inner: Arc<Inner>, epoch: u64) {
    loop {
        let mut notified = std::pin::pin!(inner.queue_changed.notified());
        notified.as_mut().enable();
        let next = match inner.next(epoch) {
            None => return,
            Some(next) => next,
        };
        let Some((library, api)) = next else {
            inner.idle.notify_waiters();
            notified.await;
            continue;
        };
        let result = inner.sync_library(&api).await;
        if inner.lock().epoch != epoch {
            return;
        }
        let failed = match result {
            Ok(full) => {
                inner.lock().retries.remove(&library);
                inner.set_status(&library, LibrarySyncState::Synced(crate::client::now_ms()));
                inner.start_prefetch(&library);
                // Still running: the next library of this worker waits for it, so the
                // server gets at most `concurrency` libraries' requests at once.
                inner.catch_up_viewing(&api, &full, epoch).await;
                false
            }
            Err(error) => {
                inner.set_status(&library, LibrarySyncState::Failed(error.to_string()));
                if error.kind() == crate::ErrorKind::Unauthorized {
                    // Refused even refreshed: no library syncs with this token.
                    inner.refuse(epoch, error.to_string());
                    return;
                }
                true
            }
        };
        inner.done(&library, epoch);
        if failed {
            inner.schedule_retry(&library, epoch);
        }
    }
}

/// Keeps the library list and the live events of a server, reconnecting with a
/// growing delay. Each (re)connection queues every library: the catch-up of what the
/// live events missed. A refused token ([`ErrorKind::Unauthorized`]: the client
/// already refreshed it and tried again) stops the connection instead: retrying would
/// only be refused again ([`ConnectionState::Refused`]).
///
/// [`ErrorKind::Unauthorized`]: crate::ErrorKind::Unauthorized
async fn run_connection(inner: Arc<Inner>, server: ServerApi, epoch: u64) {
    let mut delay = Duration::from_secs(1);
    loop {
        if inner.lock().epoch != epoch {
            return;
        }
        inner.set_connecting(epoch, true);
        inner.set_connection(ConnectionState::Connecting);
        // Events first, so nothing changes unseen between the stream and the sync. A
        // server that never answers the subscription must not hold the sync back.
        let stream = runtime::timeout(
            inner.runtime.as_ref(),
            SUBSCRIBE_TIMEOUT,
            server.client().subscribe_events(EventOptions::default()),
        )
        .await
        .unwrap_or_else(|| {
            Err(Error::Timeout {
                message: "the server did not open the event stream".to_owned(),
                path: None,
            })
        });
        let refused = |error: Option<&Error>| {
            (error.filter(|error| error.kind() == crate::ErrorKind::Unauthorized))
                .map(Error::to_string)
        };
        let listed = inner.refresh_libraries(&server, epoch).await;
        if let Some(reason) =
            refused(listed.as_ref().err()).or_else(|| refused(stream.as_ref().err()))
        {
            inner.refuse(epoch, reason);
            return;
        }
        match listed {
            Err(error) => {
                inner.set_connecting(epoch, false);
                inner.set_connection(ConnectionState::Offline(error.to_string()));
            }
            Ok(()) => {
                // Without live events (a transport without them, or a refused stream),
                // the libraries still sync now, and again at each retry; then what the
                // user watched elsewhere is read again, once per connection.
                inner.viewing_due(epoch);
                inner.enqueue_all();
                inner.set_connecting(epoch, false);
                // The changes made offline, and the failed ones once more.
                inner.reconnected().await;
                match stream {
                    Ok(mut stream) => {
                        inner.set_connection(ConnectionState::Connected);
                        delay = Duration::from_secs(1);
                        while let Some(item) = stream.next().await {
                            // A replaced or ended connection applies nothing more.
                            if inner.lock().epoch != epoch {
                                return;
                            }
                            // An unreadable event is skipped; the next catch-up brings
                            // its change.
                            match item {
                                // Not the copy's: handed to whoever follows them.
                                Ok(ServerEvent::ConvertProgress(message)) => {
                                    inner.emit(MirrorEvent::Convert(Box::new(message)));
                                }
                                Ok(ServerEvent::UploadProgress(message)) => {
                                    inner.emit(MirrorEvent::Upload(Box::new(message)));
                                }
                                Ok(ServerEvent::LibraryStatus(message)) => {
                                    inner.emit(MirrorEvent::LibraryStatus(message));
                                }
                                Ok(ServerEvent::EmbeddingProgress(message)) => {
                                    inner.emit(MirrorEvent::EmbeddingProgress(message));
                                }
                                Ok(ServerEvent::TaggingProgress(message)) => {
                                    inner.emit(MirrorEvent::TaggingProgress(message));
                                }
                                Ok(ServerEvent::PersonFollows(message)) => {
                                    inner.emit(MirrorEvent::PersonFollows(message));
                                }
                                Ok(ServerEvent::PersonQueue(message)) => {
                                    inner.emit(MirrorEvent::PersonQueue(message));
                                }
                                Ok(ServerEvent::Backups(message)) => {
                                    inner.emit(MirrorEvent::Backup(message));
                                }
                                Ok(ServerEvent::BackupsFiles(progress)) => {
                                    inner.emit(MirrorEvent::BackupFile(Box::new(progress)));
                                }
                                Ok(ServerEvent::Restores(status)) => {
                                    inner.emit(MirrorEvent::Restore(Box::new(status)));
                                }
                                Ok(ServerEvent::RequestProcessing(message)) => {
                                    inner.emit(MirrorEvent::RequestProcessing(message));
                                }
                                Ok(ServerEvent::Blockers(message)) => {
                                    inner.emit(MirrorEvent::Blockers(message));
                                }
                                Ok(event) => {
                                    let _ = inner.apply_event(event).await;
                                }
                                Err(_) => {}
                            }
                        }
                        inner.set_connection(ConnectionState::Offline(
                            "the event stream closed".to_owned(),
                        ));
                    }
                    Err(error) => inner.set_connection(ConnectionState::Offline(error.to_string())),
                }
            }
        }
        inner.runtime.sleep(delay).await;
        delay = (delay * 2).min(MAX_RECONNECT_DELAY);
    }
}
