//! A server through its local copy, as the screens show it: [`ServerCopy`].

use std::borrow::Borrow;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures_util::future::{AbortHandle, Either, abortable, select};
use tokio::sync::{Notify, broadcast};

use super::details::{Names, RelationKind, sort_by_name};
use super::text;
use super::timeline::Timeline;
use crate::client::AuthorizedUrl;
use crate::crypto::v2::ItemType;
use crate::error::{Error, Result};
use crate::library::MediaItem;
use crate::mirror::runtime::{Task, spawn, timeout};
use crate::mirror::{
    Action, ActionCounts, ActionStatus, BoxFuture, ConnectionState, ItemIds, ItemImage,
    LibrarySyncState, Mirror, MirrorEvent, QueuedAction, Related, Runtime, SyncKind,
};
use crate::server::ServerApi;
use crate::texts::Texts;
use crate::types::ItemWithRelations;
use crate::types::book::Book;
use crate::types::element_type::ElementType;
use crate::types::episode::Episode;
use crate::types::library::{LibraryType, ServerLibraryForRead};
use crate::types::media::{MediaFileQuery, MediaGeoCell, MediaQuery, RsSort, SqlOrder};
use crate::types::movie::Movie;
use crate::types::person::{Person, PersonForAdd};
use crate::types::serie::Serie;
use crate::types::tag::{Tag, TagForAdd};

/// Changes arriving within this of the first are announced together (a sync's pages):
/// a screen reads a library again at most about four times a second.
pub const BURST: Duration = Duration::from_millis(250);

const BURST_WINDOW: Duration = if cfg!(test) {
    Duration::from_millis(30)
} else {
    BURST
};

/// How long [`ServerCopy::ready`] waits for a server never connected before.
pub const FIRST_WAIT: Duration = Duration::from_secs(10);

/// Medias past which a sync shows its progress instead of the grid.
pub const BIG_SYNC: u64 = 500;

/// How long reading the server's address and token may take.
const BASE_WAIT: Duration = Duration::from_secs(10);

/// How long a copy connected with [`ServerCopy::connect_with`] stays offline before it
/// asks its connector again; the delay doubles each time, up to [`MAX_RECONNECT_DELAY`],
/// and starts over once connected.
const RECONNECT_DELAY: Duration = if cfg!(test) {
    Duration::from_millis(20)
} else {
    Duration::from_secs(10)
};
const MAX_RECONNECT_DELAY: Duration = if cfg!(test) {
    Duration::from_millis(80)
} else {
    Duration::from_secs(300)
};

/// Past this many ids of one kind in a burst, a change gives [`Ids::Many`] instead.
pub const MAX_IDS: usize = 1000;

/// The items of one kind a [`Change::Library`] touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ids {
    /// These items were added, updated or removed (the net change over the burst).
    Listed(ItemIds),
    /// More than [`MAX_IDS`] (a sync of many items): read them all again.
    Many,
}

impl Ids {
    fn merge(&mut self, later: ItemIds) {
        if let Ids::Listed(ids) = self {
            ids.merge(later);
            if ids.len() > MAX_IDS {
                *self = Ids::Many;
            }
        }
    }
}

/// What changed in a [`ServerCopy`]: read it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The server: its library list, its connection ([`ServerCopy::reach`]) or its
    /// address and token ([`ServerCopy::base`]).
    Server,
    /// A library: its count or its sync ([`ServerCopy::library`]), its changes waiting
    /// for the server ([`ServerCopy::pending`]), and the items of each kind that changed
    /// (`items`; empty when only its sync or its waiting changes moved on).
    ///
    /// A grid can patch its cells from the ids when every updated media is one it shows
    /// and keeps its date. An updated media it does not show may have moved into view
    /// (a new date), and an added or removed one moves those after it: it then reads
    /// the medias it shows again. While the
    /// library syncs its grid holds still instead ([`LibraryView`]), and the sync's end
    /// brings a new revision. Removals count under their own kind, never
    /// [`SyncKind::Deleted`].
    Library {
        library: String,
        items: BTreeMap<SyncKind, Ids>,
    },
    /// Changes were missed: everything may have changed.
    All,
}

impl Change {
    /// The library a [`Change::Library`] is about.
    pub fn library(&self) -> Option<&str> {
        match self {
            Change::Library { library, .. } => Some(library),
            _ => None,
        }
    }

    /// The items of `kind` that changed, for a view showing that kind: `None` when
    /// none did, [`Ids::Many`] after [`Change::All`].
    pub fn ids(&self, kind: SyncKind) -> Option<Ids> {
        match self {
            Change::Library { items, .. } => items.get(&kind).cloned(),
            Change::All => Some(Ids::Many),
            Change::Server => None,
        }
    }

    /// Whether items of `kind` may have changed: listed in a [`Change::Library`], or
    /// [`Change::All`].
    pub fn touches(&self, kind: SyncKind) -> bool {
        match self {
            Change::Library { items, .. } => items.contains_key(&kind),
            Change::All => true,
            Change::Server => false,
        }
    }
}

/// Told each [`Change`], at the end of its burst ([`BURST`]), on the runtime's
/// threads: a UI hands it to its own thread. Any closure taking a `&Change`.
#[cfg(not(target_arch = "wasm32"))]
pub trait OnChange: Fn(&Change) + Send + Sync + 'static {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Fn(&Change) + Send + Sync + 'static> OnChange for T {}
/// Told each [`Change`], at the end of its burst ([`BURST`]). Any closure taking a
/// `&Change`.
#[cfg(target_arch = "wasm32")]
pub trait OnChange: Fn(&Change) + 'static {}
#[cfg(target_arch = "wasm32")]
impl<T: Fn(&Change) + 'static> OnChange for T {}

/// The listener a copy keeps.
#[cfg(not(target_arch = "wasm32"))]
type Listener = Arc<dyn Fn(&Change) + Send + Sync>;
#[cfg(target_arch = "wasm32")]
type Listener = Arc<dyn Fn(&Change)>;

/// What a connection attempt gives: the server, or why it could not be reached.
type Connecting = BoxFuture<std::result::Result<ServerApi, String>>;

/// The connector of [`ServerCopy::connect_with`], called again while the copy is
/// offline.
#[cfg(not(target_arch = "wasm32"))]
type Connector = Arc<dyn Fn() -> Connecting + Send + Sync>;
#[cfg(target_arch = "wasm32")]
type Connector = Arc<dyn Fn() -> Connecting>;

/// How the copy reaches its server.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Reach {
    /// [`ServerCopy::connect`] was not called, or [`ServerCopy::disconnect`] was.
    Disconnected,
    /// Getting the server's address and token, or its events.
    Connecting,
    /// Following the server's events: the copy is kept in sync.
    Connected,
    /// The server cannot be reached. Without `retry`, the copy tries again by itself:
    /// the event stream broke (the mirror reconnects), or a connection made with
    /// [`ServerCopy::connect_with`] failed or broke (its connector is asked again). With
    /// `retry`, the app must connect again (a Retry button): a connection made with
    /// [`ServerCopy::connect`] could not be made, or the server refused the token
    /// (after a sign-in).
    Offline { reason: String, retry: bool },
}

/// A library as its grid shows it.
///
/// While it syncs, the grid does not follow the copy (thousands of medias at a time
/// would make it jump): `count` and `revision` stay those shown. `revision` is new at
/// the first read, when a sync ended and when the count changed: the grid then reads
/// its medias again. Another change that leaves the count ([`Change::Library`] while
/// not syncing) changes medias in place: the grid reads the ones it shows again, or only
/// those its ids name.
#[derive(Debug, Clone)]
pub struct LibraryView {
    pub library: ServerLibraryForRead,
    pub count: u64,
    pub revision: u64,
    /// Queued or syncing.
    pub syncing: bool,
    /// A first sync, or one bringing more than [`BIG_SYNC`] medias: its progress shows
    /// instead of the grid.
    pub copying: bool,
    /// What the sync is doing ([`text::sync_progress`]), while `copying`; else "".
    pub sync_detail: String,
    /// The sync's progress in percent, while `copying` and when the server gave a total.
    pub sync_percent: Option<f64>,
}

/// A library's type ([`LibraryType`], the shared crate's), as an app built with UniFFI
/// passes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum LibraryKind {
    Photos,
    Shows,
    Movies,
    Iptv,
    Books,
    Other,
}

impl From<&LibraryType> for LibraryKind {
    fn from(kind: &LibraryType) -> Self {
        match kind {
            LibraryType::Photos => LibraryKind::Photos,
            LibraryType::Shows => LibraryKind::Shows,
            LibraryType::Movies => LibraryKind::Movies,
            LibraryType::Iptv => LibraryKind::Iptv,
            LibraryType::Books => LibraryKind::Books,
            LibraryType::Other => LibraryKind::Other,
        }
    }
}

/// A library as a list shows it: a small summary of [`ServerLibraryForRead`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LibrarySummary {
    pub id: String,
    pub name: String,
    pub kind: LibraryKind,
    /// Encrypted: its files and names need its passphrase.
    pub crypt: bool,
    /// Hidden by the user: shown only once revealed.
    pub hidden: bool,
}

impl From<&ServerLibraryForRead> for LibrarySummary {
    fn from(library: &ServerLibraryForRead) -> Self {
        LibrarySummary {
            id: library.id.clone(),
            name: library.name.clone(),
            kind: LibraryKind::from(&library.kind),
            crypt: library.crypt == Some(true),
            hidden: library.hidden,
        }
    }
}

/// Where a library's sync stands, for a UI.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum LibrarySync {
    /// Not synced since the copy was opened.
    Idle,
    /// Waiting for its turn.
    Queued,
    Syncing {
        /// What it is doing ([`text::sync_progress`]).
        detail: String,
        /// Its progress in percent, when the server gave a total.
        percent: Option<f64>,
        /// A first sync, or one bringing more than [`BIG_SYNC`] medias: its progress
        /// shows instead of the library, as [`LibraryView::copying`].
        copying: bool,
    },
    /// Synced at this time (Unix ms).
    Synced {
        at: i64,
    },
    Failed {
        reason: String,
    },
}

impl LibrarySync {
    /// From the mirror's state of the library, and whether it was synced in full once.
    fn new(state: Option<&LibrarySyncState>, synced_once: bool) -> Self {
        match state {
            None | Some(LibrarySyncState::Idle) => LibrarySync::Idle,
            Some(LibrarySyncState::Queued) => LibrarySync::Queued,
            Some(LibrarySyncState::Syncing(progress)) => {
                let (detail, percent) = text::sync_progress(state);
                LibrarySync::Syncing {
                    detail,
                    percent,
                    copying: !synced_once
                        || (progress.kind == SyncKind::Medias
                            && progress.total.unwrap_or(0) > BIG_SYNC),
                }
            }
            Some(LibrarySyncState::Synced(at)) => LibrarySync::Synced { at: *at },
            Some(LibrarySyncState::Failed(reason)) => LibrarySync::Failed {
                reason: reason.clone(),
            },
        }
    }
}

/// A library and where its sync stands, for screens that need no media count
/// ([`ServerCopy::library_status`]).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LibraryStatus {
    pub library: LibrarySummary,
    pub sync: LibrarySync,
    /// Synced in full at least once: the copy has its content.
    pub synced_once: bool,
}

/// The order of the grid: newest first.
pub fn grid_query() -> MediaQuery {
    MediaQuery {
        sort: RsSort::Created,
        order: SqlOrder::DESC,
        ..Default::default()
    }
}

/// Library types in the sidebar's order.
const TYPE_ORDER: [LibraryType; 6] = [
    LibraryType::Photos,
    LibraryType::Movies,
    LibraryType::Shows,
    LibraryType::Books,
    LibraryType::Iptv,
    LibraryType::Other,
];

/// Sorts libraries in the sidebar's order: by type, then by name.
pub fn sort_libraries<L: Borrow<ServerLibraryForRead>>(libraries: &mut [L]) {
    let rank = |kind: &LibraryType| TYPE_ORDER.iter().position(|k| k == kind);
    libraries.sort_by_cached_key(|l| {
        let l = l.borrow();
        (rank(&l.kind), l.name.to_lowercase())
    });
}

/// `text` as a URL path segment: what is not unreserved is %-escaped.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// A media's thumbnail on the server at `base` (no trailing slash), as
/// `LibraryApi::get_thumb_raw` asks for it, with its version: with `v` the media's
/// current `thumbv` (0 when it has none), the server lets it be cached for a year. The
/// token goes in the request's `Authorization` header, not here.
pub fn thumb_url(base: &str, library: &str, media: &str, version: u64) -> String {
    format!(
        "{base}/libraries/{}/medias/{}/image?size=thumb&v={version}",
        escaped(library),
        escaped(media),
    )
}

/// A media's file on the server at `base` (no trailing slash), as
/// `LibraryApi::media_url` gives it. The token goes in the request's `Authorization`
/// header, not here.
pub fn media_file_url(base: &str, library: &str, media: &str, query: &MediaFileQuery) -> String {
    let mut params: Vec<String> = (query.unsupported_mime.iter())
        .map(|mime| format!("unsupportedMime={}", escaped(mime)))
        .collect();
    if let Some(page) = query.page {
        params.push(format!("page={page}"));
    }
    if query.raw {
        params.push("raw=true".to_owned());
    }
    let query = if params.is_empty() {
        String::new()
    } else {
        format!("?{}", params.join("&"))
    };
    format!(
        "{base}/libraries/{}/medias/{}{query}",
        escaped(library),
        escaped(media)
    )
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the connection stands, before the mirror's own.
#[derive(Debug, Clone)]
enum Link {
    Idle,
    Connecting,
    Connected,
    /// The connection could not be made: the app connects again.
    Failed(String),
    /// The connection could not be made: the connector is asked again.
    Retrying(String),
}

/// Where a copy connected with a connector stands, for its retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// Connecting: nothing to do yet.
    Waiting,
    Connected,
    /// The connection failed, or broke.
    Offline,
    /// The server refused the token: the retries stop.
    Refused,
}

/// The base URL of a server's transport, when it has one.
fn base_url(api: &ServerApi) -> Option<String> {
    let base = api.client().transport().http_base_url()?;
    Some(base.trim_end_matches('/').to_owned())
}

/// What a library's grid shows: its revision and count, whether it was syncing, and
/// whether the sync under way is big enough to show its progress instead.
#[derive(Debug, Clone, Copy)]
struct Held {
    revision: u64,
    count: u64,
    syncing: bool,
    big: bool,
    /// Bumped by each mark of the event follower (a sync started, events were missed):
    /// a read that a mark overtook keeps it.
    marks: u64,
}

impl Held {
    /// The library may have changed in a way its count does not show: the next read
    /// brings a new revision.
    fn mark(&mut self) {
        self.syncing = true;
        self.marks += 1;
    }
}

/// The items of a list read with their relations.
fn items<T>(list: Vec<ItemWithRelations<T>>) -> Vec<T> {
    list.into_iter().map(|i| i.item).collect()
}

/// The names read per library, until it changes. `generation` counts the changes, so a
/// read that a change overtook is not kept. Each is kept with whether its library was
/// unlocked (its text key known): names read while locked are still encrypted, and
/// are read again once it is.
#[derive(Default)]
struct NamesCache {
    generation: u64,
    libraries: HashMap<String, (bool, Arc<Names>)>,
}

impl NamesCache {
    /// Forgets a library's names, or every library's.
    fn forget(&mut self, library: Option<&str>) {
        self.generation += 1;
        match library {
            Some(library) => {
                self.libraries.remove(library);
            }
            None => self.libraries.clear(),
        }
    }

    /// The names kept for a library, read while it was `unlocked` as it is now.
    fn get(&self, library: &str, unlocked: bool) -> Option<Arc<Names>> {
        (self.libraries.get(library))
            .filter(|(kept_unlocked, _)| *kept_unlocked == unlocked)
            .map(|(_, names)| Arc::clone(names))
    }

    /// Keeps names read from `generation` on, while the library was `unlocked`, unless
    /// a change came since: they may be stale.
    fn keep(&mut self, library: &str, generation: u64, unlocked: bool, names: &Arc<Names>) {
        if self.generation == generation {
            (self.libraries).insert(library.to_owned(), (unlocked, Arc::clone(names)));
        }
    }
}

/// A server through its local copy ([`Mirror`]): reads answer at once from the copy,
/// offline too, while a connection in the background keeps it in sync. What changes is
/// told to the listener given at the start ([`OnChange`]), grouped over [`BURST`].
///
/// A cheap handle: clones share one copy (every screen keeps its own). Dropping the
/// last one stops the background work; the copy stays on disk.
#[derive(Clone)]
pub struct ServerCopy {
    shared: Arc<Shared>,
}

/// What the handles of one copy share.
struct Shared {
    /// Follows the mirror's events.
    follow: Task,
    mirror: Mirror,
    runtime: Arc<dyn Runtime>,
    listener: Listener,
    link: Mutex<Link>,
    /// [`ServerCopy::close`] was called (set under the link's lock): it never connects
    /// again.
    closed: AtomicBool,
    /// Set by [`ServerCopy::close`]: the listener is told nothing more. Each change is
    /// told while holding it for reading, so setting it waits for one being told.
    silenced: Arc<std::sync::RwLock<bool>>,
    /// Bumped by each connect and disconnect: an older connection does not land.
    attempt: AtomicU64,
    /// The connection, with the attempt that made it.
    api: Mutex<Option<(u64, ServerApi)>>,
    /// Stop the connection under way and the connector's retries: on a new connection,
    /// a disconnect or the drop.
    connecting: Mutex<Vec<AbortHandle>>,
    base: Mutex<Option<AuthorizedUrl>>,
    /// Woken by every mirror event and connection: what [`Self::ready`] waits on.
    woken: Arc<Notify>,
    revision: Mutex<u64>,
    /// Shared with the event follower, which marks a library whose sync started: a
    /// sync over between two reads still brings a new revision.
    held: Arc<Mutex<HashMap<String, Held>>>,
    names: Arc<Mutex<NamesCache>>,
    /// The catalogs read, by library ([`ServerCopy::catalog`]).
    catalogs: Arc<Mutex<super::catalog::CatalogCache>>,
}

impl std::fmt::Debug for ServerCopy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerCopy")
            .field("link", &*lock(&self.shared.link))
            .finish_non_exhaustive()
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.follow.abort();
        for connecting in lock(&self.connecting).drain(..) {
            connecting.abort();
        }
    }
}

impl ServerCopy {
    /// Opens the copy at `options.path` on the tokio runtime this is called in (native
    /// targets). Its reads answer at once; [`Self::connect`] keeps it in sync.
    #[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
    pub async fn open(
        options: crate::mirror::MirrorOptions,
        listener: impl OnChange,
    ) -> Result<ServerCopy> {
        if let Some(folder) = options.path.parent() {
            tokio::fs::create_dir_all(folder)
                .await
                .map_err(|error| Error::Storage {
                    message: format!("cannot create the copy's folder: {error}"),
                })?;
        }
        let runtime = Arc::new(tokio::runtime::Handle::current());
        let mirror = Mirror::open(options).await?;
        Ok(ServerCopy::with_mirror(mirror, runtime, listener))
    }

    /// A copy on a mirror the app opened, its background work on `runtime`.
    pub fn with_mirror(
        mirror: Mirror,
        runtime: Arc<dyn Runtime>,
        listener: impl OnChange,
    ) -> ServerCopy {
        // Every change goes through this gate: once [`Self::close`] shut it, the app is
        // told nothing more, and a change being told then ends before `close` returns.
        let silenced = Arc::new(std::sync::RwLock::new(false));
        let listener: Listener = {
            let silenced = Arc::clone(&silenced);
            Arc::new(move |change: &Change| {
                let silenced = silenced.read().unwrap_or_else(PoisonError::into_inner);
                if !*silenced {
                    listener(change);
                }
            })
        };
        let woken = Arc::new(Notify::new());
        let names = Arc::new(Mutex::new(NamesCache::default()));
        let catalogs = Arc::new(Mutex::new(super::catalog::CatalogCache::default()));
        let held = Arc::new(Mutex::new(HashMap::new()));
        // Stopped with the copy: an app may keep a clone of the mirror, whose events
        // would otherwise keep it running.
        let follow = spawn(
            runtime.as_ref(),
            Box::pin(follow(
                mirror.subscribe(),
                Arc::clone(&runtime),
                Arc::clone(&listener),
                Arc::clone(&woken),
                Arc::clone(&held),
                Arc::clone(&names),
                Arc::clone(&catalogs),
            )),
        );
        ServerCopy {
            shared: Arc::new(Shared {
                follow,
                mirror,
                runtime,
                listener,
                link: Mutex::new(Link::Idle),
                closed: AtomicBool::new(false),
                silenced,
                attempt: AtomicU64::new(0),
                api: Mutex::default(),
                connecting: Mutex::default(),
                base: Mutex::default(),
                woken,
                revision: Mutex::new(0),
                held,
                names,
                catalogs,
            }),
        }
    }

    /// The catalogs read, by library.
    pub(super) fn catalogs(&self) -> MutexGuard<'_, super::catalog::CatalogCache> {
        lock(&self.shared.catalogs)
    }

    /// The runtime the copy's background work runs on.
    pub(crate) fn runtime(&self) -> Arc<dyn Runtime> {
        Arc::clone(&self.shared.runtime)
    }

    /// The copy itself, for what this does not cover (passphrases, thumbnails, hidden
    /// libraries...).
    pub fn mirror(&self) -> &Mirror {
        &self.shared.mirror
    }

    /// Connects the copy with the server `connecting` gives, in the background: every
    /// library then syncs, the open one first, and the server's live events apply.
    /// Calling it again (Retry) replaces the connection. Once made, the mirror retries
    /// that server's address while it cannot be reached; a failed one waits for the
    /// app ([`Reach::Offline`] with `retry`). [`Self::connect_with`] tries again by
    /// itself.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn connect<E: std::fmt::Display + 'static>(
        &self,
        connecting: impl Future<Output = std::result::Result<ServerApi, E>> + Send + 'static,
    ) {
        self.start_connect(
            Box::pin(async move { connecting.await.map_err(|error| error.to_string()) }),
            None,
        );
    }

    /// Connects the copy with the server `connecting` gives, in the background: every
    /// library then syncs, the open one first, and the server's live events apply.
    /// Calling it again (Retry) replaces the connection. Once made, the mirror retries
    /// that server's address while it cannot be reached; a failed one waits for the
    /// app ([`Reach::Offline`] with `retry`). [`Self::connect_with`] tries again by
    /// itself.
    #[cfg(target_arch = "wasm32")]
    pub fn connect<E: std::fmt::Display + 'static>(
        &self,
        connecting: impl Future<Output = std::result::Result<ServerApi, E>> + 'static,
    ) {
        self.start_connect(
            Box::pin(async move { connecting.await.map_err(|error| error.to_string()) }),
            None,
        );
    }

    /// Connects the copy like [`Self::connect`], with the server `connector` gives (where
    /// an app finds the server's address and builds its transport), and keeps it
    /// connected: while the copy is offline, it calls `connector` again after a
    /// growing delay (10 s, doubling up to 5 min, starting over once connected).
    ///
    /// - A connection that could not be made is tried again with `connector`
    ///   ([`Reach::Offline`] without `retry`).
    /// - A connection that broke (the mirror retries its own server meanwhile) asks
    ///   `connector`: a server at another address (`Transport::http_base_url`: a new
    ///   LAN address, the device off the LAN) replaces the connection; the same address,
    ///   or a failure, leaves the mirror retrying until the next delay.
    /// - A refused token stops the retries until the app connects again.
    ///
    /// [`Self::disconnect`], a new connection and dropping the last handle stop them.
    /// Calling it (or [`Self::connect`]) again tries at once.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn connect_with<E, F>(&self, connector: impl Fn() -> F + Send + Sync + 'static)
    where
        E: std::fmt::Display + 'static,
        F: Future<Output = std::result::Result<ServerApi, E>> + Send + 'static,
    {
        let connector: Connector = Arc::new(move || -> Connecting {
            let connecting = connector();
            Box::pin(async move { connecting.await.map_err(|error| error.to_string()) })
        });
        self.start_connect(connector(), Some(connector));
    }

    /// Connects the copy like [`Self::connect`], with the server `connector` gives (where
    /// an app finds the server's address and builds its transport), and keeps it
    /// connected: while the copy is offline, it calls `connector` again after a
    /// growing delay (10 s, doubling up to 5 min, starting over once connected).
    ///
    /// - A connection that could not be made is tried again with `connector`
    ///   ([`Reach::Offline`] without `retry`).
    /// - A connection that broke (the mirror retries its own server meanwhile) asks
    ///   `connector`: a server at another address (`Transport::http_base_url`: a new
    ///   LAN address, the device off the LAN) replaces the connection; the same address,
    ///   or a failure, leaves the mirror retrying until the next delay.
    /// - A refused token stops the retries until the app connects again.
    ///
    /// [`Self::disconnect`], a new connection and dropping the last handle stop them.
    /// Calling it (or [`Self::connect`]) again tries at once.
    #[cfg(target_arch = "wasm32")]
    pub fn connect_with<E, F>(&self, connector: impl Fn() -> F + 'static)
    where
        E: std::fmt::Display + 'static,
        F: Future<Output = std::result::Result<ServerApi, E>> + 'static,
    {
        let connector: Connector = Arc::new(move || -> Connecting {
            let connecting = connector();
            Box::pin(async move { connecting.await.map_err(|error| error.to_string()) })
        });
        self.start_connect(connector(), Some(connector));
    }

    /// Starts a connection with `connecting`; with a `connector`, its retries too.
    fn start_connect(&self, connecting: Connecting, connector: Option<Connector>) {
        let (connecting, handle) = abortable(connecting);
        let retries = connector.is_some();
        let attempt = {
            // The link's lock orders connections and disconnects: see `disconnect`.
            let mut link = lock(&self.shared.link);
            if self.shared.closed.load(Ordering::SeqCst) {
                return;
            }
            *link = Link::Connecting;
            let attempt = self.shared.attempt.fetch_add(1, Ordering::SeqCst) + 1;
            let mut handles = vec![handle];
            if let Some(connector) = connector {
                let (keeping, handle) = abortable(keep(
                    Arc::downgrade(&self.shared),
                    Arc::clone(&self.shared.woken),
                    Arc::clone(&self.shared.runtime),
                    connector,
                    attempt,
                ));
                handles.push(handle);
                // Not polled inside `spawn`: it waits for the link's lock.
                self.shared.runtime.spawn(Box::pin(async move {
                    let _ = keeping.await;
                }));
            }
            let previous = std::mem::replace(&mut *lock(&self.shared.connecting), handles);
            for previous in previous {
                previous.abort();
            }
            attempt
        };
        // Not kept alive by its connection: a dropped copy stops it.
        let copy = Arc::downgrade(&self.shared);
        let listener = Arc::clone(&self.shared.listener);
        self.shared.runtime.spawn(Box::pin(async move {
            listener(&Change::Server);
            let Ok(result) = connecting.await else {
                return;
            };
            let Some(shared) = copy.upgrade() else {
                return;
            };
            let copy = ServerCopy { shared };
            let connected = {
                // Checked and installed under the link's lock: a disconnect or a new
                // connection lands before or after, never in between.
                let mut link = lock(&copy.shared.link);
                if copy.shared.attempt.load(Ordering::SeqCst) != attempt {
                    return;
                }
                match result {
                    Ok(api) => {
                        // Set first: the mirror's Connected event can come at once, and
                        // what hears it reads `api()`.
                        *lock(&copy.shared.api) = Some((attempt, api.clone()));
                        copy.shared.mirror.connect(api);
                        *link = Link::Connected;
                        true
                    }
                    Err(reason) => {
                        // No connection is left from before: a failed one never
                        // coexists with a live one.
                        *link = if retries {
                            Link::Retrying(reason)
                        } else {
                            Link::Failed(reason)
                        };
                        lock(&copy.shared.api).take();
                        lock(&copy.shared.base).take();
                        copy.shared.mirror.disconnect();
                        false
                    }
                }
            };
            if connected {
                copy.refresh_base().await;
            }
            copy.shared.woken.notify_waiters();
            (copy.shared.listener)(&Change::Server);
        }));
    }

    /// Stops following the server, or connecting to it; the copy stays and answers
    /// offline. Told as a [`Change::Server`].
    pub fn disconnect(&self) {
        {
            let mut link = lock(&self.shared.link);
            self.shared.attempt.fetch_add(1, Ordering::SeqCst);
            for connecting in lock(&self.shared.connecting).drain(..) {
                connecting.abort();
            }
            *link = Link::Idle;
            lock(&self.shared.api).take();
            lock(&self.shared.base).take();
            self.shared.mirror.disconnect();
        }
        self.shared.woken.notify_waiters();
        // From the runtime, as every change: never inside the app's own call.
        let listener = Arc::clone(&self.shared.listener);
        self.shared
            .runtime
            .spawn(Box::pin(async move { listener(&Change::Server) }));
    }

    /// Closes the copy before its files are deleted (a sign-out): disconnects, stops
    /// its tasks (the connection, the connector's retries, the follower of the mirror's
    /// events: no [`Change`] is told after), then closes the mirror ([`Mirror::close`]):
    /// once this returns, no write to the copy is under way and none can start. It never
    /// connects again ([`Self::connect`] does nothing); reads of the copy fail. Every
    /// handle is closed with it. Called again, it does nothing more. Never call it from
    /// inside the listener: it waits for the change being told.
    pub async fn close(&self) {
        {
            let mut link = lock(&self.shared.link);
            self.shared.closed.store(true, Ordering::SeqCst);
            self.shared.attempt.fetch_add(1, Ordering::SeqCst);
            for connecting in lock(&self.shared.connecting).drain(..) {
                connecting.abort();
            }
            *link = Link::Idle;
            lock(&self.shared.api).take();
            lock(&self.shared.base).take();
            self.shared.mirror.disconnect();
        }
        self.shared.follow.abort();
        // A task already past its abort point (a connection reading the base URL) may
        // still try to tell a change: the gate drops it.
        *(self.shared.silenced.write()).unwrap_or_else(PoisonError::into_inner) = true;
        self.shared.woken.notify_waiters();
        self.shared.mirror.close().await;
    }

    /// The server's connection, once made.
    pub fn api(&self) -> Option<ServerApi> {
        lock(&self.shared.api).clone().map(|(_, api)| api)
    }

    /// How the copy reaches its server.
    pub fn reach(&self) -> Reach {
        match &*lock(&self.shared.link) {
            Link::Idle => Reach::Disconnected,
            Link::Connecting => Reach::Connecting,
            Link::Failed(reason) => Reach::Offline {
                reason: reason.clone(),
                retry: true,
            },
            Link::Retrying(reason) => Reach::Offline {
                reason: reason.clone(),
                retry: false,
            },
            Link::Connected => match self.shared.mirror.status().connection {
                ConnectionState::Connected => Reach::Connected,
                ConnectionState::Offline(reason) => Reach::Offline {
                    reason,
                    retry: false,
                },
                // The mirror stopped: the app connects again, after a sign-in.
                ConnectionState::Refused(reason) => Reach::Offline {
                    reason,
                    retry: true,
                },
                ConnectionState::Connecting | ConnectionState::Disconnected => Reach::Connecting,
            },
        }
    }

    /// Where the connection of `attempt` stands, for its connector's retries: `None`
    /// once replaced or disconnected.
    fn standing(&self, attempt: u64) -> Option<Standing> {
        let link = lock(&self.shared.link);
        if self.shared.attempt.load(Ordering::SeqCst) != attempt {
            return None;
        }
        Some(match &*link {
            Link::Idle => return None,
            Link::Connecting => Standing::Waiting,
            Link::Failed(_) | Link::Retrying(_) => Standing::Offline,
            Link::Connected => match self.shared.mirror.status().connection {
                ConnectionState::Connected => Standing::Connected,
                ConnectionState::Offline(_) => Standing::Offline,
                ConnectionState::Refused(_) => Standing::Refused,
                ConnectionState::Connecting | ConnectionState::Disconnected => Standing::Waiting,
            },
        })
    }

    /// Applies what the connector gave the copy of `attempt`, offline: a failed
    /// connection is made, or fails again; a broken one moves to a server at another
    /// address. The attempt it then is (a new one for a new server: a base read of the
    /// older one does not land), or `None` once replaced or disconnected; and whether
    /// something changed.
    fn reconnect(
        &self,
        attempt: u64,
        result: std::result::Result<ServerApi, String>,
    ) -> Option<(u64, bool)> {
        // Checked and installed under the link's lock, as in `start_connect`.
        let mut link = lock(&self.shared.link);
        if self.shared.attempt.load(Ordering::SeqCst) != attempt {
            return None;
        }
        let install = |api: ServerApi| {
            let attempt = self.shared.attempt.fetch_add(1, Ordering::SeqCst) + 1;
            // Set first, as in `start_connect`.
            *lock(&self.shared.api) = Some((attempt, api.clone()));
            self.shared.mirror.connect(api);
            attempt
        };
        match (&*link, result) {
            (Link::Failed(_) | Link::Retrying(_), Ok(api)) => {
                let attempt = install(api);
                *link = Link::Connected;
                Some((attempt, true))
            }
            (Link::Failed(_) | Link::Retrying(_), Err(reason)) => {
                *link = Link::Retrying(reason);
                Some((attempt, true))
            }
            (Link::Connected, Ok(api)) => {
                let current = lock(&self.shared.api)
                    .as_ref()
                    .map(|(_, api)| base_url(api));
                // Back by itself meanwhile, or at the same address (unknown counts as
                // the same): the mirror's own retries are enough.
                let moved = matches!(&current, Some(Some(current)) if base_url(&api).is_some_and(|new| &new != current));
                // Still offline, and not refused meanwhile: a token refused while the
                // connector ran stays refused until the app connects again.
                let offline = !matches!(
                    self.shared.mirror.status().connection,
                    ConnectionState::Connected | ConnectionState::Refused(_)
                );
                if moved && offline {
                    Some((install(api), true))
                } else {
                    Some((attempt, false))
                }
            }
            _ => Some((attempt, false)),
        }
    }

    /// Whether a wait for the server would wait for nothing: not connecting, or it
    /// cannot be reached now.
    fn unreachable(&self) -> bool {
        matches!(self.reach(), Reach::Disconnected | Reach::Offline { .. })
    }

    /// For a server never connected before: waits until its libraries are known (with
    /// `library`, until that one is), the server cannot be reached, or [`FIRST_WAIT`]
    /// passed. At once when the copy has them already.
    pub async fn ready(&self, library: Option<&str>) {
        let known = async || match library {
            // Connected, the library list was read: a library not in it is gone.
            Some(library) => {
                matches!(self.shared.mirror.library(library).await, Ok(Some(_)))
                    || self.shared.mirror.status().connection == ConnectionState::Connected
            }
            None => {
                !self
                    .shared
                    .mirror
                    .libraries()
                    .await
                    .unwrap_or_default()
                    .is_empty()
                    || self.shared.mirror.status().connection == ConnectionState::Connected
            }
        };
        let wait = async {
            loop {
                let woken = self.shared.woken.notified();
                if known().await || self.unreachable() {
                    return;
                }
                woken.await;
            }
        };
        timeout(self.shared.runtime.as_ref(), FIRST_WAIT, wait).await;
    }

    /// The libraries in the sidebar's order ([`sort_libraries`]), hidden ones included
    /// (`hidden` set): an app shows those only once revealed.
    pub async fn libraries(&self) -> Result<Vec<ServerLibraryForRead>> {
        let mut libraries = self.shared.mirror.libraries().await?;
        sort_libraries(&mut libraries);
        Ok(libraries)
    }

    /// A library and where its sync stands ([`LibraryStatus`]): at once, without
    /// waiting for a server never connected ([`Self::library`] does) and without
    /// counting medias. `None` when the copy has no such library.
    pub async fn library_status(&self, library: &str) -> Result<Option<LibraryStatus>> {
        match self.shared.mirror.library(library).await? {
            Some(found) => Ok(Some(self.status_of(&found).await?)),
            None => Ok(None),
        }
    }

    /// Every library and where its sync stands, in the sidebar's order
    /// ([`sort_libraries`]), hidden ones included: see [`Self::library_status`].
    pub async fn library_statuses(&self) -> Result<Vec<LibraryStatus>> {
        let mut statuses = Vec::new();
        for library in self.libraries().await? {
            statuses.push(self.status_of(&library).await?);
        }
        Ok(statuses)
    }

    /// A library's status, from one consistent read of its sync state and whether it
    /// was synced once: read again when the state moved during the read.
    async fn status_of(&self, library: &ServerLibraryForRead) -> Result<LibraryStatus> {
        let mirror = &self.shared.mirror;
        let read = || mirror.status().libraries.get(&library.id).cloned();
        let mut state = read();
        let mut synced_once = mirror.synced_once(&library.id).await?;
        for _ in 0..3 {
            let after = read();
            if after == state {
                break;
            }
            state = after;
            synced_once = mirror.synced_once(&library.id).await?;
        }
        Ok(LibraryStatus {
            library: LibrarySummary::from(library),
            sync: LibrarySync::new(state.as_ref(), synced_once),
            synced_once,
        })
    }

    /// The bytes the copy takes on disk: see [`Mirror::storage_bytes`].
    #[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
    pub async fn storage_bytes(&self) -> Result<u64> {
        self.shared.mirror.storage_bytes().await
    }

    /// Whether a library syncs (queued or under way).
    pub fn syncing(&self, library: &str) -> bool {
        matches!(
            self.shared.mirror.status().libraries.get(library),
            Some(LibrarySyncState::Queued | LibrarySyncState::Syncing(_))
        )
    }

    /// What the sync of the library on screen, or of the others, is doing, for a
    /// status bar ([`text::sync_summary`]).
    pub fn sync_summary(&self, library: Option<&str>) -> Option<String> {
        text::sync_summary(&self.shared.mirror.status(), library)
    }

    /// The library the person is looking at, which syncs first; `None` for none. Only a
    /// change counts: setting it queues the library's sync again. Reads never set it, so
    /// several screens can read several libraries.
    pub fn focus(&self, library: Option<&str>) {
        if self.shared.mirror.priority().as_deref() != library {
            self.shared.mirror.set_priority(library);
        }
    }

    /// A library as its grid shows it (see [`LibraryView`]). A server never connected
    /// before is waited for ([`Self::ready`]). It does not make the library sync first:
    /// see [`Self::focus`].
    pub async fn library(&self, library: &str) -> Result<LibraryView> {
        self.ready(Some(library)).await;
        let found = self
            .shared
            .mirror
            .library(library)
            .await?
            .ok_or_else(|| Error::NotFound {
                message: format!("No library {library} on this server."),
                path: None,
            })?;
        let state = self.shared.mirror.status().libraries.get(library).cloned();
        let syncing = matches!(
            state,
            Some(LibrarySyncState::Queued | LibrarySyncState::Syncing(_))
        );
        let held = lock(&self.shared.held).get(library).copied();
        let marks = held.map_or(0, |held| held.marks);
        let shown = match held {
            Some(held) if syncing => held,
            _ => {
                let count = self.count(library, &grid_query()).await?;
                let revision = match held {
                    // Nothing a `Change::Library` does not bring.
                    Some(held) if !held.syncing && held.count == count => held.revision,
                    _ => {
                        let mut revision = lock(&self.shared.revision);
                        *revision += 1;
                        *revision
                    }
                };
                Held {
                    revision,
                    count,
                    syncing: false,
                    big: false,
                    marks,
                }
            }
        };
        // A first copy, or a sync of many medias. Not an empty library syncing again.
        let big = syncing
            && (shown.big
                || matches!(&state, Some(LibrarySyncState::Syncing(p))
                    if p.kind == SyncKind::Medias && p.total.unwrap_or(0) > BIG_SYNC)
                || !self.shared.mirror.synced_once(library).await?);
        {
            let mut held = lock(&self.shared.held);
            // A mark that came during the reads above is kept.
            let current = held.get(library).map_or(marks, |held| held.marks);
            held.insert(
                library.into(),
                Held {
                    big,
                    syncing: syncing || current != marks,
                    marks: current,
                    ..shown
                },
            );
        }
        let (detail, percent) = text::sync_progress(state.as_ref());
        Ok(LibraryView {
            library: found,
            count: shown.count,
            revision: shown.revision,
            syncing,
            copying: big,
            sync_detail: if big { detail } else { String::new() },
            sync_percent: percent.filter(|_| big),
        })
    }

    /// How many medias of a library match `query`, from the copy.
    pub async fn count(&self, library: &str, query: &MediaQuery) -> Result<u64> {
        self.shared.mirror.count_medias(library, query).await
    }

    /// The shape (width over height, [`media_shape`](crate::library::media_shape)) of
    /// every media of a library matching `query`, in its order, from the copy: what a
    /// grid of rows of the medias' shapes needs ([`MediaRows`](super::rows::MediaRows)).
    /// Their number is [`Self::count`]'s, so such a grid reads this in its place; a grid
    /// of square cells never needs it.
    pub async fn shapes(&self, library: &str, query: &MediaQuery) -> Result<Vec<f32>> {
        self.shared.mirror.media_shapes(library, query).await
    }

    /// Where media `id` is among a library's medias matching `query`, in its order, from
    /// the copy: the position [`Self::medias`] reads it at, so a grid can open on it
    /// without changing its order or filters. `None` when it does not match.
    pub async fn position(
        &self,
        library: &str,
        query: &MediaQuery,
        id: &str,
    ) -> Result<Option<u64>> {
        self.shared.mirror.media_position(library, query, id).await
    }

    /// Those of `ids` among a library's medias matching `query`, from the copy, each
    /// once, in no particular order: whether medias that changed still belong in a grid.
    pub async fn matching(
        &self,
        library: &str,
        query: &MediaQuery,
        ids: Vec<String>,
    ) -> Result<Vec<String>> {
        self.shared
            .mirror
            .medias_matching(library, query, ids)
            .await
    }

    /// One media of a library, from the copy: a cell an updated id names.
    pub async fn media(&self, library: &str, id: &str) -> Result<Option<MediaItem>> {
        let media = self.shared.mirror.media(library, id).await?;
        Ok(self.reveal(library, media))
    }

    /// `limit` medias of a library matching `query` from position `offset`, in its
    /// order, from the copy. The grid's query is [`grid_query`].
    pub async fn medias(
        &self,
        library: &str,
        query: &MediaQuery,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<MediaItem>> {
        let medias = (self.shared.mirror)
            .medias_at(library, query, offset, limit)
            .await?;
        Ok(self.reveal(library, medias))
    }

    /// The medias of a library matching `query` that have a position, grouped into
    /// map cells of `cell` degrees, from the copy (offline too): each cell's average
    /// position, number of medias and most recent media, the most crowded first. See
    /// [`Mirror::media_geo`]; `query.gps_square` limits them to the area shown, and the
    /// same area in [`Self::medias`] gives its medias.
    pub async fn media_geo(
        &self,
        library: &str,
        query: &MediaQuery,
        cell: f64,
    ) -> Result<Vec<MediaGeoCell>> {
        self.shared.mirror.media_geo(library, query, cell).await
    }

    /// The months of a library's medias matching `query`, in its order, for the fast
    /// scroller of its grid, from the copy (offline too). `day_start` as for
    /// [`MediaFilter::query`](super::filter::MediaFilter::query). A grid sorted by
    /// anything but a date has its number of medias and no month. Read again with the
    /// grid's medias.
    pub async fn timeline(
        &self,
        library: &str,
        query: &MediaQuery,
        day_start: impl Fn(time::Date) -> Option<i64>,
    ) -> Result<Timeline> {
        let by_date = matches!(
            query.sort,
            RsSort::Created | RsSort::Added | RsSort::Modified
        );
        if !by_date {
            return Ok(Timeline {
                total: self.count(library, query).await?,
                years: Vec::new(),
            });
        }
        let dates = self.shared.mirror.media_dates(library, query).await?;
        Ok(Timeline::new(&dates, day_start))
    }

    /// The video codecs a library's medias have, as [`MediaFilter::video_codec`] takes
    /// them, by name, from the copy: "av1", "h264"...
    /// ([`text::video_codec`](super::text::video_codec) names them). One for each name
    /// shown: "h264" stands for "avc1" too, there or not, and finds both.
    ///
    /// [`MediaFilter::video_codec`]: super::filter::MediaFilter::video_codec
    pub async fn video_codecs(&self, library: &str) -> Result<Vec<String>> {
        let codecs = self.shared.mirror.video_codecs(library).await?;
        let first = |codec: String| {
            let known = crate::library::video_codec(&codec).and_then(|(_, all)| all.first());
            known.map_or(codec, |first| (*first).to_owned())
        };
        let shown: std::collections::BTreeSet<String> = codecs.into_iter().map(first).collect();
        Ok(shown.into_iter().collect())
    }

    /// What a media is linked to (people, tags, series and episode, movies, books),
    /// from the copy: what a zoomed media shows.
    pub async fn related(&self, library: &str, media: &MediaItem) -> Result<Related> {
        let related = self.shared.mirror.related(library, media).await?;
        Ok(self.reveal(library, related))
    }

    /// The people of a library, by name, from the copy.
    pub async fn people(&self, library: &str) -> Result<Vec<Person>> {
        let mut items = self.reveal(library, self.shared.mirror.people(library).await?);
        sort_by_name(&mut items, |item| &item.id, |item| &item.name);
        Ok(items)
    }

    /// One person of a library, from the copy.
    pub async fn person(&self, library: &str, id: &str) -> Result<Option<Person>> {
        let items = self.shared.mirror.person(library, id).await?;
        Ok(self.reveal(library, items))
    }

    /// A small image of a person or a series (portrait, poster) for a list or a
    /// picker, cached with the thumbnails: see [`Mirror::item_image`]. `None` when it
    /// has none.
    pub async fn item_image(&self, library: &str, item: &ItemImage) -> Result<Option<Vec<u8>>> {
        self.shared.mirror.item_image(library, item).await
    }

    /// The tags of a library, by name, from the copy.
    pub async fn tags(&self, library: &str) -> Result<Vec<Tag>> {
        let mut items = self.reveal(library, self.shared.mirror.tags(library).await?);
        sort_by_name(&mut items, |item| &item.id, |item| &item.name);
        Ok(items)
    }

    /// One tag of a library, from the copy.
    pub async fn tag(&self, library: &str, id: &str) -> Result<Option<Tag>> {
        let items = self.shared.mirror.tag(library, id).await?;
        Ok(self.reveal(library, items))
    }

    /// The series of a library, from the copy, in its order: by name as stored, so in
    /// none in an encrypted library.
    pub async fn series(&self, library: &str) -> Result<Vec<ItemWithRelations<Serie>>> {
        let items = self.shared.mirror.series(library).await?;
        Ok(self.reveal(library, items))
    }

    /// One series of a library, from the copy.
    pub async fn serie(&self, library: &str, id: &str) -> Result<Option<ItemWithRelations<Serie>>> {
        let items = self.shared.mirror.serie(library, id).await?;
        Ok(self.reveal(library, items))
    }

    /// The episodes of a library (of one series when `serie` is given), by series,
    /// season and number, from the copy.
    pub async fn episodes(&self, library: &str, serie: Option<&str>) -> Result<Vec<Episode>> {
        self.shared.mirror.episodes(library, serie).await
    }

    /// One episode of a library, by its id ([`Episode::id`]), from the copy.
    pub async fn episode(&self, library: &str, id: &str) -> Result<Option<Episode>> {
        self.shared.mirror.episode(library, id).await
    }

    /// The movies of a library, from the copy, in its order: by name as stored, so in
    /// none in an encrypted library.
    pub async fn movies(&self, library: &str) -> Result<Vec<ItemWithRelations<Movie>>> {
        let items = self.shared.mirror.movies(library).await?;
        Ok(self.reveal(library, items))
    }

    /// One movie of a library, from the copy.
    pub async fn movie(&self, library: &str, id: &str) -> Result<Option<ItemWithRelations<Movie>>> {
        let items = self.shared.mirror.movie(library, id).await?;
        Ok(self.reveal(library, items))
    }

    /// The books of a library, from the copy, in its order: by name as stored, so in
    /// none in an encrypted library.
    pub async fn books(&self, library: &str) -> Result<Vec<ItemWithRelations<Book>>> {
        let items = self.shared.mirror.books(library).await?;
        Ok(self.reveal(library, items))
    }

    /// One book of a library, from the copy.
    pub async fn book(&self, library: &str, id: &str) -> Result<Option<ItemWithRelations<Book>>> {
        let items = self.shared.mirror.book(library, id).await?;
        Ok(self.reveal(library, items))
    }

    /// The user's rating of a movie, a show or a book (`kind` `Movie`, `Serie` or
    /// `Book`), 1 to 10, from the copy: `None` when not rated (0 counts as not rated,
    /// as for a media). Set it with [`Action::TitleRating`] ([`Self::queue`]).
    pub async fn title_rating(
        &self,
        library: &str,
        kind: &ElementType,
        id: &str,
    ) -> Result<Option<u8>> {
        let rating = self.shared.mirror.title_rating(library, kind, id).await?;
        Ok(rating
            .map(|r| r.round().clamp(0., 10.) as u8)
            .filter(|r| *r > 0))
    }

    // --- The user's changes (the mirror's action queue)

    /// Makes changes of the user's in `library`: in the copy at once (told as a
    /// [`Change::Library`]), on the server when it can be reached, offline too. See
    /// [`Mirror::queue`].
    pub async fn queue(&self, library: &str, actions: Vec<Action>) -> Result<()> {
        self.shared.mirror.queue(library, actions).await
    }

    /// Deletes medias with their files: gone from the copy at once, deleted on the
    /// server when it can be reached.
    pub async fn remove_medias(&self, library: &str, medias: &[String]) -> Result<()> {
        self.shared.mirror.remove_medias(library, medias).await
    }

    /// The changes not sent yet, or failed, in the order they are sent: of one library,
    /// or of all. [`Action::describe`] words each one.
    pub fn actions(&self, library: Option<&str>) -> Vec<QueuedAction> {
        self.shared.mirror.actions(library)
    }

    /// How many changes wait and how many failed: of one library, or of all. Read
    /// again on each [`Change::Library`].
    pub fn pending(&self, library: Option<&str>) -> ActionCounts {
        self.shared.mirror.pending(library)
    }

    /// Whether changes of one item wait ([`ActionStatus::Pending`]) or one failed.
    pub fn item_status(&self, library: &str, kind: SyncKind, id: &str) -> Option<ActionStatus> {
        self.shared.mirror.item_status(library, kind, id)
    }

    /// Sends a failed change again.
    pub async fn retry(&self, id: i64) -> Result<()> {
        self.shared.mirror.retry(id).await
    }

    /// Sends the failed changes again: of one library, or of all.
    pub async fn retry_failed(&self, library: Option<&str>) -> Result<()> {
        self.shared.mirror.retry_failed(library).await
    }

    /// Drops a change not being sent and puts back what it changed in the copy.
    pub async fn discard(&self, id: i64) -> Result<()> {
        self.shared.mirror.discard(id).await
    }

    /// Discards the failed changes: of one library, or of all.
    pub async fn discard_failed(&self, library: Option<&str>) -> Result<()> {
        self.shared.mirror.discard_failed(library).await
    }

    /// Removes the cached images of one library, which come back as they are shown
    /// ([`Mirror::clear_library_images`]): "Clear cache" in its settings. The changes
    /// waiting, the files kept offline and the photo backup are not touched. The
    /// full-size photos are the app's own cache, to clear with it
    /// (`FullPhotos::clear_library`).
    pub async fn clear_library_images(&self, library: &str) -> Result<()> {
        self.shared.mirror.clear_library_images(library).await
    }

    /// Reads a library again from scratch, for a copy the user finds wrong
    /// ([`Mirror::reread_library`]): it stays readable, with the changes waiting. Its
    /// progress is told as any sync's. An error when not connected.
    pub fn reread_library(&self, library: &str) -> Result<()> {
        self.shared.mirror.reread_library(library)
    }

    /// Locks an encrypted library again: its passphrase is forgotten
    /// ([`Mirror::forget_passphrase`], which says what happens to what is under way),
    /// the names and titles kept in memory too. Told as a [`Change::Library`] of every
    /// kind ([`Ids::Many`]): what a screen shows of it is decrypted, it reads it again
    /// or leaves. An app that saved the passphrase forgets it itself.
    pub fn forget_passphrase(&self, library: &str) {
        self.shared.mirror.forget_passphrase(library);
        lock(&self.shared.names).forget(Some(library));
        self.catalogs().forget(Some(library));
    }

    /// The names of a library's people, tags, series, movies and books, from the copy,
    /// kept until one of them changes or the library is unlocked (its passphrase set:
    /// they come decrypted). A failure is not kept: the next call reads them again.
    pub async fn names(&self, library: &str) -> Result<Arc<Names>> {
        let unlocked = self.shared.mirror.has_passphrase(library);
        let generation = {
            let cache = lock(&self.shared.names);
            if let Some(names) = cache.get(library, unlocked) {
                return Ok(names);
            }
            cache.generation
        };
        let people = self.people(library).await?;
        let tags = self.tags(library).await?;
        let series = items(self.series(library).await?);
        let movies = items(self.movies(library).await?);
        let books = items(self.books(library).await?);
        let names = Arc::new(Names::new(people, tags, series, movies, books));
        lock(&self.shared.names).keep(library, generation, unlocked, &names);
        Ok(names)
    }

    /// Creates a person, a tag (at the root), a series, a movie or a book named `name`
    /// on the server (the details panel's "Add" field, when nothing has that name: see
    /// [`super::details::can_create`]) and returns its id; then queue
    /// [`super::details::add_action`] to link it. Online only: an
    /// [`ErrorKind::Network`](crate::ErrorKind::Network) error while the server cannot
    /// be reached. In an encrypted library the name goes encrypted
    /// ([`Error::PassphraseRequired`] while locked). The copy gets the item from the server's event, or the next sync.
    pub async fn create_relation(
        &self,
        library: &str,
        kind: RelationKind,
        name: &str,
    ) -> Result<String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::transport(format!("a {} needs a name", kind.name())));
        }
        let api = (self.shared.mirror.library_api(library)).ok_or_else(|| Error::Network {
            message: format!("Connect to the server to create a {}.", kind.name()),
            path: None,
        })?;
        let name = if api.is_encrypted() {
            let of = match kind {
                RelationKind::Person => ItemType::Person,
                RelationKind::Tag => ItemType::Tag,
                RelationKind::Serie => ItemType::Serie,
                RelationKind::Movie => ItemType::Movie,
                RelationKind::Book => ItemType::Book,
            };
            let keys = (self.shared.mirror.keys(library)).ok_or(Error::PassphraseRequired)?;
            keys.write_text(of, name)?
        } else {
            name.to_owned()
        };
        let id = match kind {
            RelationKind::Person => {
                let person = PersonForAdd {
                    name,
                    ..Default::default()
                };
                api.create_person(&person).await?.id
            }
            RelationKind::Tag => {
                let tag = TagForAdd {
                    name,
                    ..Default::default()
                };
                api.create_tag(&tag).await?.id
            }
            RelationKind::Serie => {
                let serie = ItemWithRelations {
                    item: Serie {
                        name,
                        ..Default::default()
                    },
                    relations: None,
                };
                api.create_serie(&serie).await?.item.id
            }
            RelationKind::Movie => {
                let movie = ItemWithRelations {
                    item: Movie {
                        name,
                        ..Default::default()
                    },
                    relations: None,
                };
                api.create_movie(&movie).await?.item.id
            }
            RelationKind::Book => {
                let book = ItemWithRelations {
                    item: Book {
                        name,
                        ..Default::default()
                    },
                    relations: None,
                };
                api.create_book(&book, false, false, false).await?.item.id
            }
        };
        Ok(id)
    }

    /// Creates a person on the server and returns their id: one made of a media's
    /// account ([`super::details::OriginAccount::person`]), for which the server tags
    /// the medias of their links' accounts. Online only, like [`Self::create_relation`].
    /// In an encrypted library their names and their links' platform and id are
    /// encrypted ([`Error::PassphraseRequired`] while locked), as a person's update sends
    /// them. The copy gets the person from the
    /// server's event, or the next sync.
    pub async fn create_person(&self, library: &str, person: &PersonForAdd) -> Result<String> {
        let mut person = person.clone();
        person.name = person.name.trim().to_owned();
        if person.name.is_empty() {
            return Err(Error::transport("a person needs a name"));
        }
        let api = (self.shared.mirror.library_api(library)).ok_or_else(|| Error::Network {
            message: "Connect to the server to create a person.".to_owned(),
            path: None,
        })?;
        if api.is_encrypted() {
            let keys = (self.shared.mirror.keys(library)).ok_or(Error::PassphraseRequired)?;
            let encrypt = |text: &str| keys.write_text(ItemType::Person, text);
            person.name = encrypt(&person.name)?;
            for alt in person.alt.iter_mut().flatten() {
                *alt = encrypt(alt)?;
            }
            for link in person.socials.iter_mut().flatten() {
                link.platform = encrypt(&link.platform)?;
                link.id = encrypt(&link.id)?;
            }
        }
        Ok(api.create_person(&person).await?.id)
    }

    /// `value` with the texts of an encrypted library decrypted, once it is unlocked (see
    /// [`Texts`]); as stored otherwise.
    pub(super) fn reveal<T: Texts>(&self, library: &str, mut value: T) -> T {
        if let Some(keys) = self.shared.mirror.keys(library) {
            value.reveal(&keys);
        }
        value
    }

    /// What the server just answered of an encrypted library, as [`Self::reveal`]: nothing
    /// of it went through the copy, which takes out what it says in clear and should not.
    #[cfg(feature = "epub")]
    pub(super) fn reveal_answer<T: Texts>(&self, library: &str, mut value: T) -> T {
        self.shared.mirror.clean_answer(library, &mut value);
        self.reveal(library, value)
    }

    /// The server's base URL (no trailing slash) and a token, once connected: where
    /// files are downloaded from (thumbnails, full-size photos, videos), the token in an
    /// `Authorization` header.
    pub fn base(&self) -> Option<AuthorizedUrl> {
        lock(&self.shared.base).clone()
    }

    /// Sets the base URL and token (a fake server's).
    pub fn set_base(&self, base: AuthorizedUrl) {
        *lock(&self.shared.base) = Some(base);
    }

    /// Reads the base URL and token again: the client renews the token as it nears its
    /// end. Without a connection, or past 10 seconds, nothing changes. A new base is
    /// told as a [`Change::Server`].
    pub async fn refresh_base(&self) {
        let Some((attempt, api)) = lock(&self.shared.api).clone() else {
            return;
        };
        // A read of a connection replaced since (a new one, a disconnect) is dropped: it
        // would bring back the old server's address and token.
        let read = timeout(
            self.shared.runtime.as_ref(),
            BASE_WAIT,
            api.client().authorized_url("", &[]),
        );
        if let Some(Ok(mut base)) = read.await
            && self.shared.attempt.load(Ordering::SeqCst) == attempt
        {
            base.url = base.url.trim_end_matches('/').to_owned();
            let changed = lock(&self.shared.base).replace(base.clone()) != Some(base);
            if changed {
                // Screens that keep the base read it again.
                let listener = Arc::clone(&self.shared.listener);
                self.shared
                    .runtime
                    .spawn(Box::pin(async move { listener(&Change::Server) }));
            }
        }
    }

    /// Gets a new token, then reads the base URL and token again: the server refused the
    /// last one (a 401 on a download). Within 10 seconds, or nothing changes.
    pub async fn renew_base(&self) {
        if let Some(api) = self.api() {
            // Without a new token, the current one stays: the caller tries again later.
            let renew = api.client().renew_token();
            let _ = timeout(self.shared.runtime.as_ref(), BASE_WAIT, renew).await;
        }
        self.refresh_base().await;
    }

    /// Where a media's file is read with `query`: its URL (no token) and token. The
    /// server's own when connected (`LibraryApi::media_url`), else the base URL's with
    /// the same path and query. `fresh` gets a new token first (the server refused the last one).
    /// `None` while the server cannot be reached.
    pub async fn locate(
        &self,
        library: &str,
        media: &str,
        query: &MediaFileQuery,
        fresh: bool,
    ) -> Option<AuthorizedUrl> {
        if fresh {
            self.renew_base().await;
        }
        if let Some(api) = self.shared.mirror.library_api(library)
            && let Some(Ok(url)) = timeout(
                self.shared.runtime.as_ref(),
                BASE_WAIT,
                api.media_url(media, query),
            )
            .await
        {
            return Some(url);
        }
        let base = self.base()?;
        Some(AuthorizedUrl {
            url: media_file_url(&base.url, library, media, query),
            ..base
        })
    }
}

/// Keeps the copy connected with attempt `attempt`'s `connector` while it is offline
/// (see [`ServerCopy::connect_with`]), until the attempt is replaced or disconnected, the
/// server refuses the token, or the copy goes.
async fn keep(
    copy: Weak<Shared>,
    woken: Arc<Notify>,
    runtime: Arc<dyn Runtime>,
    connector: Connector,
    mut attempt: u64,
) {
    let standing = |attempt: u64| {
        let shared = copy.upgrade()?;
        ServerCopy { shared }.standing(attempt)
    };
    let mut delay = RECONNECT_DELAY;
    loop {
        // Until it is offline.
        loop {
            let woke = woken.notified();
            let mut woke = std::pin::pin!(woke);
            woke.as_mut().enable();
            match standing(attempt) {
                None | Some(Standing::Refused) => return,
                Some(Standing::Connected) => delay = RECONNECT_DELAY,
                Some(Standing::Offline) => break,
                Some(Standing::Waiting) => {}
            }
            woke.await;
        }
        // The delay, unless it connects meanwhile (the mirror's own retries).
        let back = async {
            loop {
                let woke = woken.notified();
                let mut woke = std::pin::pin!(woke);
                woke.as_mut().enable();
                if !matches!(
                    standing(attempt),
                    Some(Standing::Offline | Standing::Waiting)
                ) {
                    return;
                }
                woke.await;
            }
        };
        if let Either::Right(_) = select(runtime.sleep(delay), std::pin::pin!(back)).await {
            continue;
        }
        delay = (delay * 2).min(MAX_RECONNECT_DELAY);
        let result = connector().await;
        let Some(shared) = copy.upgrade() else {
            return;
        };
        let copy = ServerCopy { shared };
        let Some((now, changed)) = copy.reconnect(attempt, result) else {
            return;
        };
        if now != attempt {
            attempt = now;
            copy.refresh_base().await;
        }
        if changed {
            copy.shared.woken.notify_waiters();
            (copy.shared.listener)(&Change::Server);
        }
    }
}

/// Follows the mirror's events until it goes (its sender closes): each wakes the
/// waiters at once; what changed is told at the end of its burst.
async fn follow(
    mut received: broadcast::Receiver<MirrorEvent>,
    runtime: Arc<dyn Runtime>,
    listener: Listener,
    woken: Arc<Notify>,
    held: Arc<Mutex<HashMap<String, Held>>>,
    names: Arc<Mutex<NamesCache>>,
    catalogs: Arc<Mutex<super::catalog::CatalogCache>>,
) {
    let (mut server, mut all) = (false, false);
    let mut libraries = BTreeMap::<String, BTreeMap<SyncKind, Ids>>::new();
    let mut timer: Option<BoxFuture<()>> = None;
    loop {
        let event = match timer.take() {
            Some(running) => match select(Box::pin(received.recv()), running).await {
                Either::Left((event, running)) => {
                    timer = Some(running);
                    event
                }
                Either::Right(((), _)) => {
                    if all {
                        listener(&Change::All);
                    } else {
                        if server {
                            listener(&Change::Server);
                        }
                        for (library, mut items) in std::mem::take(&mut libraries) {
                            // An item added then removed within the burst: nothing.
                            items.retain(
                                |_, ids| !matches!(ids, Ids::Listed(ids) if ids.is_empty()),
                            );
                            listener(&Change::Library { library, items });
                        }
                    }
                    (server, all) = (false, false);
                    libraries.clear();
                    continue;
                }
            },
            None => received.recv().await,
        };
        match event {
            Ok(MirrorEvent::Changed { library, changes }) => {
                let named = [
                    SyncKind::People,
                    SyncKind::Tags,
                    SyncKind::Series,
                    SyncKind::Movies,
                    SyncKind::Books,
                ];
                if named.iter().any(|kind| changes.contains_key(kind)) {
                    lock(&names).forget(Some(&library));
                }
                let items = libraries.entry(library).or_default();
                for (kind, ids) in changes {
                    (items.entry(kind))
                        .or_insert_with(|| Ids::Listed(ItemIds::default()))
                        .merge(ids);
                }
            }
            // Decrypted: gone from memory, and every item to read again.
            Ok(MirrorEvent::Locked { library }) => {
                lock(&names).forget(Some(&library));
                lock(&catalogs).forget(Some(&library));
                if let Some(shown) = lock(&held).get_mut(&library) {
                    shown.mark();
                }
                let items = libraries.entry(library).or_default();
                items.extend(SyncKind::ALL.map(|kind| (kind, Ids::Many)));
            }
            Ok(MirrorEvent::Sync { library, state }) => {
                if matches!(
                    state,
                    LibrarySyncState::Queued | LibrarySyncState::Syncing(_)
                ) && let Some(shown) = lock(&held).get_mut(&library)
                {
                    shown.mark();
                }
                libraries.entry(library).or_default();
            }
            // A library's queued changes: told as a change of the library, its items
            // unchanged (what the changes did to them comes as `Changed`).
            Ok(MirrorEvent::Actions { library }) => {
                libraries.entry(library).or_default();
            }
            Ok(MirrorEvent::Libraries | MirrorEvent::Connection(_)) => server = true,
            // Not the copy's: `convert::Conversions`, `uploads::Uploads`, a
            // library's settings, the backups', `readiness::ReadyCheck`,
            // `blockers::Blockers` and `photo_backup::PhotoBackup` follow them.
            Ok(
                MirrorEvent::Convert(_)
                | MirrorEvent::Upload(_)
                | MirrorEvent::LibraryStatus(_)
                | MirrorEvent::EmbeddingProgress(_)
                | MirrorEvent::TaggingProgress(_)
                | MirrorEvent::PersonFollows(_)
                | MirrorEvent::PersonQueue(_)
                | MirrorEvent::Backup(_)
                | MirrorEvent::BackupFile(_)
                | MirrorEvent::Restore(_)
                | MirrorEvent::RequestProcessing(_)
                | MirrorEvent::Blockers(_)
                | MirrorEvent::Photos { .. }
                | MirrorEvent::Unlocked { .. },
            ) => continue,
            Err(broadcast::error::RecvError::Lagged(_)) => {
                // A lock may have been missed: nothing decrypted stays in memory.
                lock(&names).forget(None);
                lock(&catalogs).forget(None);
                // A sync may have been missed: every library brings a new revision.
                lock(&held).values_mut().for_each(Held::mark);
                all = true;
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
        if timer.is_none() {
            timer = Some(runtime.sleep(BURST_WINDOW));
        }
        woken.notify_waiters();
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests;
