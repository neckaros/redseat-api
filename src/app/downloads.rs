//! Files of a server downloaded to this device, in two kinds:
//!
//! - **Kept offline**: a movie's or an episode's file the app downloads to its own
//!   folder, to play without the server ([`Downloads::keep_offline`]). The app tracks
//!   them: their progress, pause and resume, removal, and the source a player reads
//!   ([`Downloads::source`]). A file of an encrypted library stays encrypted on disk,
//!   as the server serves it, and is decrypted as it plays, with the library's key.
//! - **Saved copies**: a media's file saved where the user chose
//!   ([`Downloads::save_copy`]), decrypted in an encrypted library; once saved, it is
//!   the user's. The last [`COPIES_KEPT`] are listed, saved or failed.
//!
//! One [`Downloads`] per server copy, in a folder of the copy's ([`Downloads::open`]):
//! `offline.json` (the files kept), `copies.json` (the saved copies listed) and
//! `files/`. Files come by ranges of [`CHUNK`] bytes, so a download goes on where it
//! stopped (a pause, the app closing, the connection lost) and never holds a file in
//! memory. At most [`CONCURRENT`] files kept offline download at once; the others
//! wait in line. Those waiting for the server start when it is reached again.
//!
//! The user's settings are kept with them ([`DownloadSettings`], `settings.json`): how
//! much space the files kept offline may take, and whether they come over Wi-Fi only.
//! Files another version of the app downloaded are taken over without downloading them
//! again ([`Downloads::take_over`]).
//!
//! Mobile apps that cannot move bytes in-process (iOS background `URLSession`,
//! Android `WorkManager` / `DownloadManager`) open [`Downloads`] with
//! [`Downloads::open_native`] instead. The queue, persistence, pause, resume, removal,
//! retries, page, and playback ([`Downloads::source`], including on-the-fly decryption)
//! stay shared. Every file waiting is given to the system at once, in the order asked:
//! the system downloads a few at a time and starts the next ones itself, so a long queue
//! goes on while the app is in the background or closed (set how many at a time there:
//! `URLSessionConfiguration.httpMaximumConnectionsPerHost`). Instead of fetching bytes
//! itself, `Downloads`
//! emits [`TransferEvent::Start`] with a [`TransferJob`] (URL, server token, absolute
//! destination path, and resume offset) and [`TransferEvent::Cancel`] on pause or
//! removal (active jobs can also be read with [`Downloads::pending_transfers`]). On
//! launch, the app calls [`Downloads::reconcile_transfers`] with the `(id, run)`
//! pairs still running in the OS so surviving transfers keep running without
//! duplicate starts and dropped ones restart with a higher run number. The app
//! reports progress with [`Downloads::transferred`], completion or failure with
//! [`Downloads::transfer_ended`], and asks [`Downloads::refresh_transfer`] for a
//! fresh job when a token expires or the server answers 401: in a long queue, the
//! tokens of the last files may expire before their turn.
//!
//! The app reads the state ([`Downloads::offline_files`], [`Downloads::page`],
//! [`Downloads::copies`]) and reads it again when the listener given to
//! [`Downloads::open`] or [`Downloads::open_native`] is called: on every change, and
//! every [`PROGRESS_EVERY`] at most while files download.
//!
//! Names are never written to disk: a kept file records its library, media and title
//! ids, and the page reads their names from the copy (decrypted once the library is
//! unlocked).

mod storage;
mod take_over;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, mpsc, oneshot};
use tokio::task::AbortHandle;

use super::ServerCopy;
use super::catalog::{Playable, episode_label};
use super::text;
use crate::client::{AuthorizedUrl, now_ms};
use crate::crypto::v2::is_object;
use crate::encrypted::{EncryptedMediaReader, MediaForm};
use crate::error::{Error, Result};
use crate::library::{LibraryApi, decode_iv, is_media_encrypted};
use crate::mirror::MirrorEvent;
use crate::transport::Request;
use crate::types::episode::Episode;
use crate::types::media::{Media, MediaFileQuery};
use crate::types::movie::Movie;
use crate::types::serie::Serie;

pub use storage::{DownloadSettings, DownloadStorage};
pub use take_over::{ExistingFile, TakeOver, TakeOverResult};

/// Bytes asked from the server at once.
pub const CHUNK: u64 = 8 * 1024 * 1024;
/// Files kept offline that download at the same time in-process. A native downloader
/// is given them all, and limits them itself.
pub const CONCURRENT: usize = 2;
/// The listener is called at most this often for progress alone.
pub const PROGRESS_EVERY: Duration = Duration::from_millis(250);
/// Saved copies listed, newest first.
pub const COPIES_KEPT: usize = 50;
/// After a lost network, a download tries again this late, or when the copy
/// connects again.
const RETRY_AFTER: Duration = if cfg!(test) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(10)
};
/// Partial file names tried beside one chosen file.
const PART_ATTEMPTS: u32 = 100;

/// What the listener hears.
#[derive(Debug, Clone, PartialEq)]
pub enum DownloadsEvent {
    /// The state changed, or files moved on: read it again.
    Changed,
    /// A file kept offline is complete.
    Available(OfflineId),
    /// A saved copy ended, saved or failed ([`SavedCopy::state`]).
    CopyEnded(SavedCopy),
}

/// What the app gives to hear the changes. Called on the runtime's threads.
pub trait OnDownloads: Fn(DownloadsEvent) + Send + Sync + 'static {}
impl<F: Fn(DownloadsEvent) + Send + Sync + 'static> OnDownloads for F {}

/// One offline file ready for the app's native downloader (iOS `URLSession`,
/// Android `WorkManager` / `DownloadManager`), emitted by [`Downloads::open_native`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferJob {
    pub id: OfflineId,
    /// Identifies this attempt: pass it back to [`Downloads::transferred`],
    /// [`Downloads::transfer_ended`] and [`Downloads::refresh_transfer`] so a stale
    /// callback never overrides a newer run.
    pub run: u64,
    /// Absolute URL and server token. Send the token with
    /// [`AuthorizedUrl::authorization`] (or [`Self::headers`]), or in the URL with
    /// [`AuthorizedUrl::with_token_query`] when the downloader cannot set headers.
    /// Ask [`Downloads::refresh_transfer`] for a fresh job when the server answers
    /// 401 or before [`AuthorizedUrl::expires`].
    pub source: AuthorizedUrl,
    /// Absolute path in `files/` to write to (appending from `offset`).
    pub path: PathBuf,
    /// Bytes already on disk to resume from (`Range: bytes=<offset>-`).
    pub offset: u64,
    /// Not over mobile data ([`DownloadSettings::wifi_only`]): iOS
    /// `URLRequest.allowsCellularAccess = false`, Android `NetworkType.UNMETERED`.
    pub wifi_only: bool,
}

impl TransferJob {
    /// HTTP headers to send with the request: `Authorization`, and `Range` when
    /// resuming from a non-zero `offset`.
    pub fn headers(&self) -> Vec<(String, String)> {
        let mut headers = vec![("Authorization".to_owned(), self.source.authorization())];
        if self.offset > 0 {
            headers.push(("Range".to_owned(), format!("bytes={}-", self.offset)));
        }
        headers
    }
}

/// What the app's native downloader hears from [`Downloads::open_native`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferEvent {
    /// Start (or resume) downloading this file.
    Start(TransferJob),
    /// Stop the OS transfer for `(id, run)`: it was paused or removed.
    Cancel { id: OfflineId, run: u64 },
}

/// What the app gives [`Downloads::open_native`] to hear native transfer jobs.
/// Called on the runtime's threads.
pub trait OnTransfer: Fn(TransferEvent) + Send + Sync + 'static {}
impl<F: Fn(TransferEvent) + Send + Sync + 'static> OnTransfer for F {}

/// How a native transfer ended, reported to [`Downloads::transfer_ended`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferOutcome {
    /// The whole file is on disk at the job's path.
    Completed,
    /// Interrupted by the network or a timeout: queued again after a short wait,
    /// or once the copy connects again.
    NetworkLost,
    /// Stopped on an error retrying on its own will not fix (404, disk full,
    /// bad response...): marked [`OfflineState::Failed`].
    Failed(String),
}

/// A file kept offline: a media of a library.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct OfflineId {
    pub library: String,
    pub media: String,
}

impl OfflineId {
    pub fn new(library: &str, media: &str) -> OfflineId {
        OfflineId {
            library: library.to_owned(),
            media: media.to_owned(),
        }
    }
}

/// Where a file kept offline is in its life.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfflineState {
    /// In line: for a free slot, for the server, or for the system's downloader to
    /// start it.
    Queued,
    /// Its bytes are coming. In native mode, once the first ones came.
    Downloading,
    /// Stopped by the user; [`Downloads::resume`] goes on where it stopped.
    Paused,
    /// Complete: it plays without the server.
    Available,
    /// It was complete, but its file is gone or shorter: download it again.
    Missing,
    /// The download stopped on an error; [`Downloads::resume`] tries again.
    Failed(String),
}

/// A file kept offline, as it is now.
#[derive(Debug, Clone, PartialEq)]
pub struct OfflineFile {
    pub id: OfflineId,
    /// The movie or episode it is a file of.
    pub target: Playable,
    pub state: OfflineState,
    /// Bytes on disk.
    pub received: u64,
    /// The file's size, once the server gave it.
    pub total: Option<u64>,
    /// The size it should have, before the server gives [`Self::total`] too: the one the
    /// library says until then. `None` when neither does.
    pub expected: Option<u64>,
    /// When it was asked for, Unix milliseconds.
    pub added: i64,
}

impl OfflineFile {
    /// From 0 to 1, once the size is known.
    pub fn progress(&self) -> Option<f32> {
        let total = self.total.filter(|total| *total > 0)?;
        Some((self.received as f64 / total as f64).min(1.) as f32)
    }

    /// Whether it is on its way: in line, downloading or paused.
    pub fn in_progress(&self) -> bool {
        matches!(
            self.state,
            OfflineState::Queued | OfflineState::Downloading | OfflineState::Paused
        )
    }

    /// "1.4 GB · Available offline", "Downloading · 42%", "Waiting to download",
    /// "Paused · 42%", "File missing · Download again", or the failure.
    pub fn status(&self) -> String {
        let percent = || {
            self.progress()
                .map(|progress| format!("{}%", (progress * 100.).floor() as u32))
        };
        match &self.state {
            OfflineState::Available => {
                format!("{} · Available offline", text::bytes(self.received))
            }
            OfflineState::Downloading => match percent() {
                Some(percent) => format!("Downloading · {percent}"),
                None => "Downloading…".to_owned(),
            },
            OfflineState::Queued => "Waiting to download".to_owned(),
            OfflineState::Paused => match percent() {
                Some(percent) => format!("Paused · {percent}"),
                None => "Paused".to_owned(),
            },
            OfflineState::Missing => "File missing · Download again".to_owned(),
            OfflineState::Failed(error) => format!("Download failed: {error}"),
        }
    }
}

/// A file kept offline as the Downloads screen shows it, with its title read from the
/// copy.
#[derive(Debug, Clone, PartialEq)]
pub struct OfflineRow {
    pub file: OfflineFile,
    /// The movie's name, or the show's.
    pub title: String,
    /// "2019", or "S1, E2 · Pilot".
    pub subtitle: String,
    /// The media's file name.
    pub file_name: String,
    /// What the row shows of its state: [`OfflineFile::status`].
    pub status: String,
    /// The movie, for its poster; `None` for an episode or when the copy lost it.
    pub movie: Option<Movie>,
    /// The show and the episode, for the show's poster and the episode's still.
    pub serie: Option<Serie>,
    pub episode: Option<Episode>,
}

/// The Downloads screen.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DownloadsPage {
    /// Queued, downloading and paused, oldest first.
    pub downloading: Vec<OfflineRow>,
    /// Failed or missing.
    pub attention: Vec<OfflineRow>,
    /// Ready to play offline, newest first.
    pub available: Vec<OfflineRow>,
    /// The saved copies, newest first.
    pub copies: Vec<SavedCopy>,
    /// Bytes of the files kept offline on disk.
    pub used: u64,
    /// "2 movies · 5 episodes · 12 GB", or `None` when nothing is kept.
    pub summary: Option<String>,
}

impl DownloadsPage {
    pub fn is_empty(&self) -> bool {
        self.downloading.is_empty()
            && self.attention.is_empty()
            && self.available.is_empty()
            && self.copies.is_empty()
    }
}

/// Where a saved copy is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CopyState {
    Saving,
    Saved,
    Failed(String),
}

/// A media's file saved where the user chose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedCopy {
    /// Unique among this server's copies.
    pub id: u64,
    pub media: String,
    /// The media's name.
    pub name: String,
    pub path: PathBuf,
    pub state: CopyState,
    /// Bytes written.
    pub received: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    /// When it ended, Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<i64>,
}

impl SavedCopy {
    /// From 0 to 1, once the size is known.
    pub fn progress(&self) -> Option<f32> {
        let total = self.total.filter(|total| *total > 0)?;
        Some((self.received as f64 / total as f64).min(1.) as f32)
    }

    /// "Saving · 42%", "1.4 GB", or the failure.
    pub fn status(&self) -> String {
        match &self.state {
            CopyState::Saving => match self.progress() {
                Some(progress) => format!("Saving · {}%", (progress * 100.).floor() as u32),
                None => "Saving…".to_owned(),
            },
            CopyState::Saved => text::bytes(self.received),
            CopyState::Failed(error) => format!("Failed: {error}"),
        }
    }
}

/// What a player reads to play a file kept offline.
// One per video played: its size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum OfflineSource {
    /// A plain file.
    File(PathBuf),
    /// An encrypted library's file, decrypted as it is read.
    Encrypted(EncryptedMediaReader),
}

/// The files of a server downloaded to this device. A cheap handle: clones share
/// them. Dropping the last one stops the downloads; those kept offline go on at the
/// next [`Downloads::open`].
#[derive(Clone)]
pub struct Downloads {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Downloads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Downloads")
            .field("dir", &self.shared.dir)
            .finish_non_exhaustive()
    }
}

enum TransferMsg {
    Event(TransferEvent),
    /// Completes once all prior events have been delivered to `on_transfer`.
    Flush(oneshot::Sender<()>),
}

struct Shared {
    copy: ServerCopy,
    dir: PathBuf,
    runtime: tokio::runtime::Handle,
    /// Ordered delivery to the [`OnDownloads`] listener on the runtime.
    events: mpsc::UnboundedSender<DownloadsEvent>,
    /// Ordered delivery to the [`OnTransfer`] listener in native mode; `None` in
    /// in-process mode.
    transfers: Option<mpsc::UnboundedSender<TransferMsg>>,
    state: Mutex<State>,
    /// When the listener last heard of progress alone.
    last_progress: Mutex<Option<Instant>>,
    /// Follows the copy's connection.
    follow: Mutex<Option<AbortHandle>>,
    /// Held from a snapshot of the state to its file, so writers never mix.
    saving: Mutex<()>,
    /// Per file in `files/`, held by the download writing it until its last write is
    /// on disk, aborted or not: the next one goes on from the end of that.
    writers: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl Shared {
    /// Tells the listener on the runtime, in order, as [`OnDownloads`] promises:
    /// never inside the app's own call, whatever executor it makes it from.
    fn tell(&self, event: DownloadsEvent) {
        let _ = self.events.send(event);
    }

    /// Tells the native transfer listener on the runtime, in order.
    fn tell_transfer(&self, event: TransferEvent) {
        if let Some(transfers) = &self.transfers {
            let _ = transfers.send(TransferMsg::Event(event));
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(follow) = lock(&self.follow).take() {
            follow.abort();
        }
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        for kept in &mut state.offline {
            // Abort in-process tasks and native preparations; active OS transfers
            // are left running (keeping `transfer_run` in `offline.json`) so
            // background downloads survive app close.
            match kept.active.take() {
                Some(Active::Task(task) | Active::Preparing(task)) => task.abort(),
                Some(Active::Native(_) | Active::Restored(_) | Active::Refreshing) | None => {}
            }
        }
        for copy in &mut state.copies {
            if let Some(task) = copy.task.take() {
                task.abort();
            }
        }
    }
}

#[derive(Default)]
struct State {
    /// In the order asked.
    offline: Vec<Kept>,
    /// Newest first.
    copies: Vec<Copy>,
    next_copy: u64,
    /// Numbers each download started, so an old one never ends a newer one.
    next_run: u64,
    settings: DownloadSettings,
    /// The token that was current when a transfer of a previous session was first
    /// refused: theirs, never written to disk, are no newer.
    refused: Option<String>,
}

/// Active work on a kept file. In-process, it occupies one [`CONCURRENT`] slot.
enum Active {
    /// In-process task downloading the file.
    Task(AbortHandle),
    /// Native transfer being prepared (reading disk offset and server token).
    Preparing(AbortHandle),
    /// Native transfer handed to the app in this session.
    Native(TransferJob),
    /// Native transfer left running in the OS from a previous session, until it
    /// ends, refreshes, cancels, or [`Downloads::reconcile_transfers`] reports
    /// that the OS no longer has it.
    Restored(u64),
    /// Previous native run cancelled; waiting for `on_transfer` to finish
    /// cancelling it and settling the disk offset before starting the replacement.
    Refreshing,
}

struct Kept {
    record: OfflineRecord,
    /// Bytes on disk, counted as they are written.
    received: Arc<AtomicU64>,
    /// While it downloads (in-process task, native prep, or handed to the app).
    active: Option<Active>,
    /// The run of `active`.
    run: u64,
    /// After a lost network: not started again before.
    wait_until: Option<Instant>,
}

impl Kept {
    fn file(&self) -> OfflineFile {
        let received = self.received.load(Ordering::Relaxed);
        // The system says nothing of a transfer it did not start yet.
        let moving = match &self.active {
            Some(Active::Task(_)) => true,
            Some(_) => received > 0,
            None => false,
        };
        let state = match &self.record.status {
            Stored::Queued if moving => OfflineState::Downloading,
            Stored::Queued => OfflineState::Queued,
            Stored::Paused => OfflineState::Paused,
            Stored::Completed => OfflineState::Available,
            Stored::Missing => OfflineState::Missing,
            Stored::Failed(error) => OfflineState::Failed(error.clone()),
        };
        OfflineFile {
            id: self.record.id(),
            target: self.record.target.playable(),
            state,
            received,
            total: self.record.total,
            expected: self.size(),
            added: self.record.added,
        }
    }

    fn is_preparing_run(&self, run: u64) -> bool {
        matches!(self.active, Some(Active::Preparing(_))) && self.run == run
    }

    fn is_refreshing_run(&self, run: u64) -> bool {
        matches!(self.active, Some(Active::Refreshing)) && self.run == run
    }

    fn is_native_run(&self, run: u64) -> bool {
        matches!(self.active, Some(Active::Native(_) | Active::Restored(_))) && self.run == run
    }

    /// Stops any active work on this file. Returns the run number if a native
    /// transfer had been handed to the app and must be cancelled.
    fn stop(&mut self) -> Option<u64> {
        self.record.transfer_run = None;
        match self.active.take() {
            Some(Active::Task(task) | Active::Preparing(task)) => {
                task.abort();
                None
            }
            Some(Active::Native(job)) => Some(job.run),
            Some(Active::Restored(run)) => Some(run),
            // Cancel for the previous run was already enqueued by `refresh_transfer`.
            Some(Active::Refreshing) | None => None,
        }
    }
}

struct Copy {
    copy: SavedCopy,
    received: Arc<AtomicU64>,
    task: Option<AbortHandle>,
}

impl Copy {
    fn saved(&self) -> SavedCopy {
        SavedCopy {
            received: self.received.load(Ordering::Relaxed),
            ..self.copy.clone()
        }
    }
}

/// A file kept offline, as `offline.json` keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OfflineRecord {
    library: String,
    media: String,
    target: Target,
    /// Its file in `files/`.
    file: String,
    /// The media's IV, in an encrypted library: the file stays encrypted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    iv: Option<String>,
    /// The file is encrypted in the second version of the format, which has no IV here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    object: bool,
    /// Its size on the server, once a download gave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total: Option<u64>,
    /// Its size as the library says it: what it counts for until `total` is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected: Option<u64>,
    /// Run number of the native transfer handed to the OS, kept across restarts
    /// until it ends or [`Downloads::reconcile_transfers`] clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transfer_run: Option<u64>,
    /// Highest native run number issued for this record, so `next_run` stays
    /// monotonic across restarts.
    #[serde(default, skip_serializing_if = "is_zero")]
    last_run: u64,
    status: Stored,
    added: i64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl OfflineRecord {
    fn id(&self) -> OfflineId {
        OfflineId::new(&self.library, &self.media)
    }

    /// Whether its file is encrypted, in either version of the format.
    fn encrypted(&self) -> bool {
        self.object || self.iv.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Stored {
    /// To download, or downloading while its task runs.
    Queued,
    Paused,
    Completed,
    Missing,
    Failed(String),
}

/// [`Playable`], as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Target {
    Movie(String),
    Episode {
        serie: String,
        season: u32,
        number: u32,
    },
}

impl Target {
    fn of(playable: &Playable) -> Target {
        match playable {
            Playable::Movie(movie) => Target::Movie(movie.clone()),
            Playable::Episode {
                serie,
                season,
                number,
            } => Target::Episode {
                serie: serie.clone(),
                season: *season,
                number: *number,
            },
        }
    }

    fn playable(&self) -> Playable {
        match self {
            Target::Movie(movie) => Playable::Movie(movie.clone()),
            Target::Episode {
                serie,
                season,
                number,
            } => Playable::Episode {
                serie: serie.clone(),
                season: *season,
                number: *number,
            },
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn storage(what: &str) -> impl Fn(std::io::Error) -> Error + '_ {
    move |error| Error::Storage {
        message: format!("{what}: {error}"),
    }
}

fn offline_error() -> Error {
    Error::Network {
        message: "Not connected to the server.".to_owned(),
        path: None,
    }
}

impl Downloads {
    /// The downloads of `copy`'s server, kept in `dir` (give each server its own,
    /// beside its copy). Those that were downloading go on once the server is reached.
    /// `listener` hears every change. Call it on a tokio runtime: the downloads run
    /// there.
    pub async fn open(copy: ServerCopy, dir: PathBuf, listener: impl OnDownloads) -> Result<Self> {
        Self::open_inner(copy, dir, listener, None).await
    }

    /// Like [`Self::open`], but hands offline file transfers to the app's native
    /// downloader (iOS `URLSession`, Android `WorkManager` / `DownloadManager`)
    /// through `on_transfer` instead of fetching bytes in-process.
    ///
    /// Native transfers that were running before an app restart are restored as
    /// active so no duplicate [`TransferEvent::Start`] is emitted and surviving OS
    /// callbacks match their persisted run numbers. Call
    /// [`Self::reconcile_transfers`] after launch with the `(id, run)` pairs still
    /// alive in the OS so dropped transfers restart and orphaned OS tasks cancel.
    ///
    /// The app reports progress with [`Self::transferred`], completion or failure
    /// with [`Self::transfer_ended`], and asks [`Self::refresh_transfer`] for a fresh
    /// job when a token expires or the server answers 401. Active jobs issued in
    /// this session are also listed by [`Self::pending_transfers`].
    pub async fn open_native(
        copy: ServerCopy,
        dir: PathBuf,
        listener: impl OnDownloads,
        on_transfer: impl OnTransfer,
    ) -> Result<Self> {
        Self::open_inner(copy, dir, listener, Some(Arc::new(on_transfer))).await
    }

    async fn open_inner(
        copy: ServerCopy,
        dir: PathBuf,
        listener: impl OnDownloads,
        on_transfer: Option<Arc<dyn Fn(TransferEvent) + Send + Sync>>,
    ) -> Result<Self> {
        let dir = std::path::absolute(&dir).unwrap_or(dir);
        tokio::fs::create_dir_all(dir.join("files"))
            .await
            .map_err(storage("cannot create the downloads folder"))?;
        let records: Vec<OfflineRecord> = read_json(&dir.join("offline.json")).await;
        let copies: Vec<SavedCopy> = read_json(&dir.join("copies.json")).await;
        let settings: DownloadSettings = read_json(&dir.join("settings.json")).await;
        let native = on_transfer.is_some();
        let mut next_run = 0u64;
        let mut offline = Vec::with_capacity(records.len());
        for mut record in records {
            next_run = next_run
                .max(record.last_run)
                .max(record.transfer_run.unwrap_or(0));
            let len = tokio::fs::metadata(dir.join("files").join(&record.file))
                .await
                .map(|meta| meta.len())
                .unwrap_or(0);
            if record.status == Stored::Completed && record.total.is_some_and(|t| t != len) {
                record.status = Stored::Missing;
            } else if record.status == Stored::Missing && record.total == Some(len) {
                record.status = Stored::Completed;
            }
            let (active, run) = if native && record.status == Stored::Queued {
                if let Some(run) = record.transfer_run {
                    (Some(Active::Restored(run)), run)
                } else {
                    (None, 0)
                }
            } else {
                record.transfer_run = None;
                (None, 0)
            };
            offline.push(Kept {
                record,
                received: Arc::new(AtomicU64::new(len)),
                active,
                run,
                wait_until: None,
            });
        }
        let next_copy = copies.iter().map(|c| c.id + 1).max().unwrap_or(0);
        let copies = (copies.into_iter())
            .map(|mut copy| {
                // A copy saving when the app closed did not end.
                if copy.state == CopyState::Saving {
                    copy.state = CopyState::Failed("The app closed before it was saved.".into());
                }
                Copy {
                    received: Arc::new(AtomicU64::new(copy.received)),
                    copy,
                    task: None,
                }
            })
            .collect();
        let runtime = tokio::runtime::Handle::current();
        let (events, mut events_rx) = mpsc::unbounded_channel();
        runtime.spawn(async move {
            while let Some(event) = events_rx.recv().await {
                listener(event);
            }
        });
        let transfers = on_transfer.map(|on_transfer| {
            let (tx, mut rx) = mpsc::unbounded_channel::<TransferMsg>();
            runtime.spawn(async move {
                while let Some(msg) = rx.recv().await {
                    match msg {
                        TransferMsg::Event(event) => on_transfer(event),
                        TransferMsg::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            });
            tx
        });
        let downloads = Downloads {
            shared: Arc::new(Shared {
                copy,
                dir,
                runtime,
                events,
                transfers,
                state: Mutex::new(State {
                    offline,
                    copies,
                    next_copy,
                    next_run,
                    settings,
                    refused: None,
                }),
                last_progress: Mutex::new(None),
                follow: Mutex::new(None),
                saving: Mutex::new(()),
                writers: Mutex::default(),
            }),
        };
        downloads.save_offline();
        downloads.save_copies();
        downloads.follow_connection();
        downloads.pump();
        Ok(downloads)
    }

    /// Starts the queued downloads each time the copy connects.
    fn follow_connection(&self) {
        let mut events = self.shared.copy.mirror().subscribe();
        let weak = Arc::downgrade(&self.shared);
        let task = self.shared.runtime.spawn(async move {
            loop {
                match events.recv().await {
                    Ok(MirrorEvent::Connection(_))
                    | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let Some(shared) = weak.upgrade() else {
                            return;
                        };
                        for kept in &mut lock(&shared.state).offline {
                            kept.wait_until = None;
                        }
                        Downloads { shared }.pump();
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        *lock(&self.shared.follow) = Some(task.abort_handle());
    }

    // --- Kept offline

    /// Downloads a file of a movie or an episode (`target`) to play it without the
    /// server. Already kept, it is left as it is (a failed or missing one starts
    /// again). It waits in line for a free slot and for the server.
    ///
    /// With a storage limit ([`DownloadSettings::storage_limit`]), a file that would pass
    /// it is refused ([`Error::StorageLimit`]), and so is one of unknown size.
    pub fn keep_offline(&self, library: &str, media: &Media, target: &Playable) -> Result<()> {
        let id = OfflineId::new(library, &media.id);
        {
            let mut state = lock(&self.shared.state);
            if let Some(ix) = state.offline.iter().position(|k| k.record.id() == id) {
                if !state.offline[ix].stopped_short() {
                    return Ok(());
                }
                let kept = &state.offline[ix];
                let object = media.record.is_some();
                let replaced = kept.record.object != object || kept.record.iv != media.iv;
                // The server's size, once known, is what counts, as for `resume`.
                let expected = media.size.or(kept.record.expected);
                let total = kept.record.total.filter(|_| !replaced);
                state.check_room(total.or(expected), kept.on_disk())?;
                let kept = &mut state.offline[ix];
                if replaced {
                    // Its file was replaced on the server, encrypted another way: what is
                    // here is not the beginning of the new one.
                    let path = self.files_dir().join(&kept.record.file);
                    match std::fs::remove_file(path) {
                        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                            return Err(storage("cannot remove a file kept offline")(error));
                        }
                        _ => {}
                    }
                    kept.received.store(0, Ordering::Relaxed);
                    kept.record.iv = media.iv.clone();
                    kept.record.object = object;
                }
                kept.record.total = total;
                kept.record.expected = expected;
                kept.record.status = Stored::Queued;
                kept.wait_until = None;
            } else {
                state.check_room(media.size, 0)?;
                let encrypted = is_media_encrypted(media);
                state.offline.push(Kept {
                    record: OfflineRecord {
                        library: library.to_owned(),
                        media: media.id.clone(),
                        target: Target::of(target),
                        file: file_name(library, media, encrypted),
                        iv: media.iv.clone(),
                        object: media.record.is_some(),
                        total: None,
                        expected: media.size,
                        transfer_run: None,
                        last_run: 0,
                        status: Stored::Queued,
                        added: now_ms(),
                    },
                    received: Arc::new(AtomicU64::new(0)),
                    active: None,
                    run: 0,
                    wait_until: None,
                });
            }
        }
        self.save_offline();
        self.changed();
        self.pump();
        Ok(())
    }

    /// Stops a download where it is; [`Self::resume`] goes on from there.
    pub fn pause(&self, id: &OfflineId) {
        {
            let mut state = lock(&self.shared.state);
            let Some(kept) = state.offline.iter_mut().find(|k| &k.record.id() == id) else {
                return;
            };
            if kept.record.status != Stored::Queued {
                return;
            }
            // Enqueue Cancel while holding `state` so it stays strictly ordered
            // after the corresponding Start.
            if let Some(run) = kept.stop() {
                self.cancel_transfer(id.clone(), run);
            }
            kept.record.status = Stored::Paused;
        }
        self.save_offline();
        self.changed();
        self.pump();
    }

    /// Goes on with a paused download, or tries a failed or missing one again. A paused
    /// one had its room counted all along; the others are refused as
    /// [`Self::keep_offline`] refuses a file, past the storage limit.
    pub fn resume(&self, id: &OfflineId) -> Result<()> {
        {
            let mut state = lock(&self.shared.state);
            let Some(ix) = state.offline.iter().position(|k| &k.record.id() == id) else {
                return Ok(());
            };
            let kept = &state.offline[ix];
            if kept.stopped_short() {
                state.check_room(kept.size(), kept.on_disk())?;
            } else if kept.record.status != Stored::Paused {
                return Ok(());
            }
            let kept = &mut state.offline[ix];
            kept.record.status = Stored::Queued;
            kept.wait_until = None;
        }
        self.save_offline();
        self.changed();
        self.pump();
        Ok(())
    }

    /// Removes a file kept offline, or stops its download: the file is deleted. The
    /// media stays in the library. A file that cannot be deleted stays listed (its
    /// download paused), to remove again.
    ///
    /// In native mode, waits until `on_transfer` has finished processing any
    /// preceding [`TransferEvent::Start`] and [`TransferEvent::Cancel`] before
    /// deleting the file so a queued start cannot recreate it after removal.
    pub async fn remove(&self, id: &OfflineId) -> Result<()> {
        let file = {
            let mut state = lock(&self.shared.state);
            let Some(kept) = state.offline.iter_mut().find(|k| &k.record.id() == id) else {
                return Ok(());
            };
            if let Some(run) = kept.stop() {
                self.cancel_transfer(id.clone(), run);
            }
            if kept.record.status == Stored::Queued {
                kept.record.status = Stored::Paused;
            }
            kept.record.file.clone()
        };
        self.save_offline();
        self.changed();
        self.pump();
        // Wait for `on_transfer` to finish processing any queued Start and Cancel
        // (including from a preceding pause) before deleting the destination file.
        self.flush_transfers().await;
        // Once its writer stopped, else a write would come after the removal.
        let _writing = self.writer(&file).lock_owned().await;
        // On the runtime: the app may await this on its own executor.
        let path = self.files_dir().join(&file);
        (self
            .shared
            .runtime
            .spawn_blocking(move || remove_file(&path)))
        .await
        .map_err(|error| Error::Storage {
            message: format!("cannot remove the file: {error}"),
        })??;
        let resumed_path = {
            let mut state = lock(&self.shared.state);
            if let Some(ix) = state.offline.iter().position(|k| &k.record.id() == id) {
                // Resumed meanwhile: stopped for good.
                let mut removed = state.offline.remove(ix);
                if let Some(run) = removed.stop() {
                    self.cancel_transfer(id.clone(), run);
                    Some(self.files_dir().join(&removed.record.file))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(path) = resumed_path {
            self.flush_transfers().await;
            let _ = self
                .shared
                .runtime
                .spawn_blocking(move || remove_file(&path))
                .await;
        }
        self.save_offline();
        self.changed();
        self.pump();
        Ok(())
    }

    /// Removes every file kept offline of a library, as [`Self::remove`].
    pub async fn remove_library(&self, library: &str) -> Result<()> {
        let ids: Vec<OfflineId> = (lock(&self.shared.state).offline.iter())
            .filter(|kept| kept.record.library == library)
            .map(|kept| kept.record.id())
            .collect();
        for id in ids {
            self.remove(&id).await?;
        }
        Ok(())
    }

    /// Every file kept offline, in the order asked.
    pub fn offline_files(&self) -> Vec<OfflineFile> {
        (lock(&self.shared.state).offline.iter())
            .map(Kept::file)
            .collect()
    }

    /// A media's file kept offline.
    pub fn offline_file(&self, library: &str, media: &str) -> Option<OfflineFile> {
        let state = lock(&self.shared.state);
        (state.offline.iter())
            .find(|kept| kept.record.library == library && kept.record.media == media)
            .map(Kept::file)
    }

    /// The files kept offline of a movie or an episode.
    pub fn offline_files_of(&self, library: &str, target: &Playable) -> Vec<OfflineFile> {
        let target = Target::of(target);
        let state = lock(&self.shared.state);
        (state.offline.iter())
            .filter(|kept| kept.record.library == library && kept.record.target == target)
            .map(Kept::file)
            .collect()
    }

    /// Whether files download now or wait in line.
    pub fn busy(&self) -> bool {
        let state = lock(&self.shared.state);
        state
            .offline
            .iter()
            .any(|kept| kept.record.status == Stored::Queued)
            || state.copies.iter().any(|copy| copy.task.is_some())
    }

    /// How many files are on their way (kept offline or saved copies), and their
    /// share already written, from 0 to 1, when every size is known.
    pub fn activity(&self) -> (usize, Option<f32>) {
        let state = lock(&self.shared.state);
        let mut count = 0;
        let mut sizes = Some((0u64, 0u64));
        let mut add = |received: u64, total: Option<u64>| {
            count += 1;
            sizes = match (sizes, total) {
                (Some((r, t)), Some(total)) => Some((r + received, t + total)),
                _ => None,
            };
        };
        for kept in &state.offline {
            if kept.record.status == Stored::Queued {
                add(kept.received.load(Ordering::Relaxed), kept.record.total);
            }
        }
        for copy in &state.copies {
            if copy.task.is_some() {
                add(copy.received.load(Ordering::Relaxed), copy.copy.total);
            }
        }
        let progress = sizes
            .filter(|(_, total)| *total > 0)
            .map(|(received, total)| (received as f64 / total as f64).min(1.) as f32);
        (count, progress)
    }

    /// What a player reads to play a media's file kept offline: `None` until it is
    /// complete. An encrypted library's needs its passphrase set on the copy
    /// ([`Error::PassphraseRequired`] otherwise). A file found missing or short is
    /// marked [`OfflineState::Missing`] and gives `None`.
    pub async fn source(&self, library: &str, media: &str) -> Result<Option<OfflineSource>> {
        let id = OfflineId::new(library, media);
        let record = {
            let state = lock(&self.shared.state);
            (state.offline.iter())
                .find(|kept| kept.record.id() == id && kept.record.status == Stored::Completed)
                .map(|kept| kept.record.clone())
        };
        let Some(record) = record else {
            return Ok(None);
        };
        let path = self.files_dir().join(&record.file);
        // On the runtime: the player may await this on its own executor.
        let (len, start) = {
            let path = path.clone();
            (self.shared.runtime)
                .spawn_blocking(move || {
                    let len = std::fs::metadata(&path).ok().map(|file| file.len());
                    (len, file_start(&path).unwrap_or_default())
                })
                .await
                .unwrap_or_default()
        };
        if len.is_none() || len != record.total {
            self.set_status(&id, Stored::Missing, |kept| {
                kept.received.store(len.unwrap_or(0), Ordering::Relaxed);
            });
            return Ok(None);
        }
        let form = match record.iv {
            _ if record.object => MediaForm::Second(record.media),
            // Encrypted again on the server since it was asked for.
            Some(_) if is_object(&start) => MediaForm::Second(record.media),
            Some(iv) => MediaForm::First {
                iv: decode_iv(&iv)?,
                size: None,
            },
            None => return Ok(Some(OfflineSource::File(path))),
        };
        let keys = self.shared.copy.mirror().library_keys(library);
        let runtime = self.shared.runtime.clone();
        let reader = EncryptedMediaReader::open_file(path, runtime, keys, form).await?;
        Ok(Some(OfflineSource::Encrypted(reader)))
    }

    /// The Downloads screen: the files kept offline by state, with their titles read
    /// from the copy, and the saved copies.
    pub async fn page(&self) -> Result<DownloadsPage> {
        let files = self.offline_files();
        let mut page = DownloadsPage {
            copies: self.copies(),
            ..Default::default()
        };
        let (mut movies, mut episodes) = (0, 0);
        for file in files {
            let row = self.row(file).await?;
            match row.file.state {
                OfflineState::Available => {
                    page.used += row.file.received;
                    match row.file.target {
                        Playable::Movie(_) => movies += 1,
                        Playable::Episode { .. } => episodes += 1,
                    }
                    page.available.push(row);
                }
                OfflineState::Missing | OfflineState::Failed(_) => {
                    page.used += row.file.received;
                    page.attention.push(row)
                }
                _ => {
                    page.used += row.file.received;
                    page.downloading.push(row)
                }
            }
        }
        page.available.reverse();
        let mut parts = Vec::new();
        match movies {
            0 => {}
            1 => parts.push("1 movie".to_owned()),
            n => parts.push(format!("{n} movies")),
        }
        match episodes {
            0 => {}
            1 => parts.push("1 episode".to_owned()),
            n => parts.push(format!("{n} episodes")),
        }
        if page.used > 0 {
            parts.push(text::bytes(page.used));
        }
        page.summary = (!parts.is_empty()).then(|| parts.join(" · "));
        Ok(page)
    }

    async fn row(&self, file: OfflineFile) -> Result<OfflineRow> {
        let copy = &self.shared.copy;
        let library = &file.id.library.clone();
        let file_name = (copy.media(library, &file.id.media).await?)
            .map(|media| media.item.name)
            .unwrap_or_default();
        let mut row = OfflineRow {
            status: file.status(),
            title: String::new(),
            subtitle: String::new(),
            file_name,
            movie: None,
            serie: None,
            episode: None,
            file,
        };
        match &row.file.target {
            Playable::Movie(id) => {
                if let Some(movie) = copy.movie(library, id).await? {
                    row.title = movie.item.name.clone();
                    row.subtitle = (movie.item.year)
                        .map(|year| year.to_string())
                        .unwrap_or_default();
                    row.movie = Some(movie.item);
                }
            }
            Playable::Episode {
                serie,
                season,
                number,
            } => {
                if let Some(found) = copy.serie(library, serie).await? {
                    row.title = found.item.name.clone();
                    row.serie = Some(found.item);
                }
                let id = format!("{serie}x{season}x{number}");
                let label = format!("S{season}, E{number}");
                row.subtitle = label;
                if let Some(episode) = copy.episode(library, &id).await? {
                    row.subtitle = match episode.name.as_deref().filter(|n| !n.is_empty()) {
                        Some(name) => format!("{} · {name}", episode_label(&episode)),
                        None => episode_label(&episode),
                    };
                    row.episode = Some(episode);
                }
            }
        }
        if row.title.is_empty() {
            row.title = row.file_name.clone();
        }
        Ok(row)
    }

    // --- Saved copies

    /// Saves a media's file to `path`, replacing what is there, decrypted in an
    /// encrypted library (set its passphrase first). It goes to a partial file of its
    /// own beside `path` (`<name>.part`, `<name>.1.part`...), which takes its place
    /// once complete: a failure or a cancel never leaves a truncated file, nor removes
    /// the file it was to replace. Returns its id.
    pub fn save_copy(&self, library: &str, media: &Media, path: PathBuf) -> Result<u64> {
        let api = (self.shared.copy.mirror())
            .library_api(library)
            .ok_or_else(offline_error)?;
        let received = Arc::new(AtomicU64::new(0));
        let weak = Arc::downgrade(&self.shared);
        let id = {
            // Held until the copy is listed: its task, ending at once (a file that
            // cannot be created), finds it there.
            let mut state = lock(&self.shared.state);
            let id = state.next_copy;
            state.next_copy += 1;
            let task = {
                let (media, path, received) = (media.clone(), path.clone(), received.clone());
                self.shared.runtime.spawn(async move {
                    let result = save_media(&api, &media, &path, &received, &weak).await;
                    if let Some(shared) = weak.upgrade() {
                        Downloads { shared }.copy_ended(id, result);
                    }
                })
            };
            state.copies.insert(
                0,
                Copy {
                    copy: SavedCopy {
                        id,
                        media: media.id.clone(),
                        name: media.name.clone(),
                        path,
                        state: CopyState::Saving,
                        received: 0,
                        total: media.size,
                        finished: None,
                    },
                    received,
                    task: Some(task.abort_handle()),
                },
            );
            id
        };
        self.changed();
        Ok(id)
    }

    /// Stops a copy being saved, removing its partial file, and forgets it.
    pub fn cancel_copy(&self, id: u64) {
        {
            let mut state = lock(&self.shared.state);
            let Some(ix) = state.copies.iter().position(|c| c.copy.id == id) else {
                return;
            };
            let mut copy = state.copies.remove(ix);
            if let Some(task) = copy.task.take() {
                task.abort();
            }
        }
        self.save_copies();
        self.changed();
    }

    /// Forgets the copies that ended (their files stay).
    pub fn clear_copies(&self) {
        lock(&self.shared.state)
            .copies
            .retain(|copy| copy.task.is_some());
        self.save_copies();
        self.changed();
    }

    /// The saved copies, newest first: being saved, saved or failed.
    pub fn copies(&self) -> Vec<SavedCopy> {
        (lock(&self.shared.state).copies.iter())
            .map(Copy::saved)
            .collect()
    }

    /// Whether a media's file is being saved somewhere.
    pub fn is_saving(&self, media: &str) -> bool {
        (lock(&self.shared.state).copies.iter())
            .any(|copy| copy.task.is_some() && copy.copy.media == media)
    }

    fn copy_ended(&self, id: u64, result: Result<()>) {
        let ended = {
            let mut state = lock(&self.shared.state);
            let Some(copy) = state.copies.iter_mut().find(|c| c.copy.id == id) else {
                return;
            };
            copy.task = None;
            copy.copy.received = copy.received.load(Ordering::Relaxed);
            copy.copy.finished = Some(now_ms());
            copy.copy.state = match result {
                Ok(()) => CopyState::Saved,
                Err(error) => CopyState::Failed(error.to_string()),
            };
            let ended = copy.copy.clone();
            // Only ended copies count against the limit.
            let mut ended_seen = 0;
            state.copies.retain(|copy| {
                if copy.task.is_some() {
                    return true;
                }
                ended_seen += 1;
                ended_seen <= COPIES_KEPT
            });
            ended
        };
        self.save_copies();
        self.shared.tell(DownloadsEvent::CopyEnded(ended));
        self.changed();
    }

    // --- Native transfers

    /// Active native transfer jobs handed to the app in this session (empty in
    /// in-process mode). Transfers restored from a previous session are not listed
    /// here because tokens are never written to disk; call [`Self::refresh_transfer`]
    /// if a restored transfer needs a fresh URL and token.
    pub fn pending_transfers(&self) -> Vec<TransferJob> {
        let state = lock(&self.shared.state);
        state
            .offline
            .iter()
            .filter_map(|kept| match &kept.active {
                Some(Active::Native(job)) => Some(job.clone()),
                _ => None,
            })
            .collect()
    }

    /// Reconciles OS background transfers that survived an app restart.
    ///
    /// Pass the `(id, run)` pairs still alive in the OS downloader (from
    /// `URLSession.getAllTasks` or Android `WorkManager`) right after
    /// [`Self::open_native`]:
    ///
    /// - Restored transfers still in `running` stay active without emitting a
    ///   duplicate [`TransferEvent::Start`] and keep accepting
    ///   [`Self::transferred`], [`Self::transfer_ended`] and
    ///   [`Self::refresh_transfer`].
    /// - Restored transfers absent from `running` (dropped by the OS while the app
    ///   was closed, or already finished without delivering a callback) are
    ///   requeued and pumped with a higher run number resuming from the bytes on
    ///   disk (or marked [`OfflineState::Available`] if already complete).
    /// - Any `(id, run)` in `running` that is not active here (for example paused
    ///   or removed before a crash) gets a [`TransferEvent::Cancel`].
    pub fn reconcile_transfers(&self, running: &[(OfflineId, u64)]) {
        let mut changed = false;
        {
            let mut state = lock(&self.shared.state);
            for (_, run) in running {
                state.next_run = state.next_run.max(*run);
            }
            for kept in &mut state.offline {
                if let Some(Active::Restored(run)) = kept.active {
                    let id = kept.record.id();
                    if !running
                        .iter()
                        .any(|(r_id, r_run)| r_id == &id && *r_run == run)
                    {
                        kept.active = None;
                        kept.record.transfer_run = None;
                        changed = true;
                    }
                }
            }
            for (id, run) in running {
                let active = state
                    .offline
                    .iter()
                    .any(|kept| &kept.record.id() == id && kept.is_native_run(*run));
                if !active {
                    self.cancel_transfer(id.clone(), *run);
                }
            }
        }
        if changed {
            self.save_offline();
            self.changed();
            self.pump();
        }
    }

    /// Reports progress of a running native transfer: `received` bytes are now on
    /// disk, out of `total` once known. Ignored if `id` is not running `run`.
    pub fn transferred(&self, id: &OfflineId, run: u64, received: u64, total: Option<u64>) {
        // The system started it: it is no longer in line.
        let started;
        let total_changed = {
            let mut state = lock(&self.shared.state);
            let Some(kept) = state
                .offline
                .iter_mut()
                .find(|k| &k.record.id() == id && k.is_native_run(run))
            else {
                return;
            };
            started = kept.received.swap(received, Ordering::Relaxed) == 0 && received > 0;
            match total {
                Some(total) if kept.record.total != Some(total) => {
                    kept.record.total = Some(total);
                    true
                }
                _ => false,
            }
        };
        if total_changed {
            self.save_offline();
        }
        if started {
            self.changed();
        } else {
            progressed(&Arc::downgrade(&self.shared));
        }
    }

    /// Reports the end of a running native transfer (`id`, `run`). Ignored if `id`
    /// is no longer running `run` (for example after a pause, removal or refresh).
    ///
    /// On [`TransferOutcome::Completed`], checks the file on disk (on the runtime's
    /// blocking pool) so its stored size matches what was written before marking it
    /// [`OfflineState::Available`].
    pub async fn transfer_ended(&self, id: &OfflineId, run: u64, outcome: TransferOutcome) {
        let outcome = match outcome {
            TransferOutcome::Completed => {
                let info = {
                    let state = lock(&self.shared.state);
                    (state.offline.iter())
                        .find(|kept| &kept.record.id() == id && kept.is_native_run(run))
                        .map(|kept| (kept.record.file.clone(), kept.record.total))
                };
                let Some((file, expected_total)) = info else {
                    return;
                };
                let _writing = self.writer(&file).lock_owned().await;
                let path = self.files_dir().join(&file);
                let len = (self
                    .shared
                    .runtime
                    .spawn_blocking(move || std::fs::metadata(&path).map(|m| m.len())))
                .await;
                match len {
                    Ok(Ok(len)) => {
                        if let Some(expected) = expected_total
                            && len != expected
                        {
                            let state = lock(&self.shared.state);
                            if let Some(kept) = state
                                .offline
                                .iter()
                                .find(|k| &k.record.id() == id && k.is_native_run(run))
                            {
                                kept.received.store(len, Ordering::Relaxed);
                            }
                            TransferOutcome::Failed(
                                "downloaded file size does not match expected size".to_owned(),
                            )
                        } else {
                            {
                                let mut state = lock(&self.shared.state);
                                let Some(kept) = state
                                    .offline
                                    .iter_mut()
                                    .find(|k| &k.record.id() == id && k.is_native_run(run))
                                else {
                                    return;
                                };
                                kept.received.store(len, Ordering::Relaxed);
                                kept.record.total = Some(len);
                            }
                            TransferOutcome::Completed
                        }
                    }
                    Ok(Err(error)) => {
                        TransferOutcome::Failed(format!("downloaded file is missing: {error}"))
                    }
                    Err(error) => {
                        TransferOutcome::Failed(format!("cannot check downloaded file: {error}"))
                    }
                }
            }
            other => other,
        };
        self.offline_ended(id, run, outcome, true);
    }

    /// Renews the server token and queues a fresh [`TransferJob`] on `on_transfer`
    /// for a running native transfer whose token expired or was refused with 401.
    ///
    /// Once the new token is obtained, cancels `run` on `on_transfer` and waits for
    /// `on_transfer` to finish processing that cancellation before reading the
    /// settled byte offset on disk (for proactive refreshes, ensure the OS task
    /// stops writing inside `on_transfer` or before calling this). Then advances
    /// [`TransferJob::run`] and enqueues [`TransferEvent::Start`] atomically with
    /// activating the new run so a concurrent [`Self::pause`] or [`Self::remove`]
    /// cannot deliver [`TransferEvent::Cancel`] ahead of it.
    ///
    /// Transfers refused together get one new token. On an error (the server or the cloud
    /// was not reached), report [`TransferOutcome::NetworkLost`]: the file goes back in
    /// line, and is given again with a valid token.
    ///
    /// Returns `Ok(true)` if a fresh job was emitted, or `Ok(false)` if `id` is no
    /// longer running `run` (for example after a pause, removal, concurrent
    /// refresh, or because the file finished on disk while refreshing and was
    /// marked [`OfflineState::Available`]).
    pub async fn refresh_transfer(&self, id: &OfflineId, run: u64) -> Result<bool> {
        let info = {
            let state = lock(&self.shared.state);
            (state.offline.iter())
                .find(|kept| &kept.record.id() == id && kept.is_native_run(run))
                .map(|kept| {
                    (
                        kept.record.library.clone(),
                        kept.record.media.clone(),
                        kept.record.file.clone(),
                        (kept.record.total, kept.record.encrypted()),
                        Arc::clone(&kept.received),
                        match &kept.active {
                            Some(Active::Native(job)) => Some(job.source.token.clone()),
                            _ => state.refused.clone(),
                        },
                    )
                })
        };
        let Some((library, media, file, (total, encrypted), received, refused)) = info else {
            return Ok(false);
        };
        let api = (self.shared.copy.mirror())
            .library_api(&library)
            .ok_or_else(offline_error)?;
        let refused = match refused {
            Some(refused) => refused,
            // Without a token yet, the first one asked for is new to them all: "" is no
            // one's.
            None => {
                let current = (api.client().current_token()).map_or_else(String::new, |t| t.token);
                (lock(&self.shared.state).refused.get_or_insert(current)).clone()
            }
        };
        api.client().renew_refused(refused).await?;
        let source = api.media_url(&media, &MediaFileQuery::default()).await?;
        // Stop the previous run before reading the resume offset so the old OS
        // transfer cannot write concurrently with the replacement.
        {
            let mut state = lock(&self.shared.state);
            let Some(kept) = state
                .offline
                .iter_mut()
                .find(|k| &k.record.id() == id && k.is_native_run(run))
            else {
                return Ok(false);
            };
            kept.active = Some(Active::Refreshing);
            kept.record.transfer_run = None;
            self.cancel_transfer(id.clone(), run);
        }
        // If this future is dropped or errors before activating the replacement,
        // requeue the file so it is never left stuck in `Active::Refreshing`.
        struct RefreshGuard<'a> {
            downloads: &'a Downloads,
            id: OfflineId,
            run: u64,
            armed: bool,
        }
        impl Drop for RefreshGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    self.downloads.offline_ended(
                        &self.id,
                        self.run,
                        TransferOutcome::NetworkLost,
                        false,
                    );
                }
            }
        }
        let mut guard = RefreshGuard {
            downloads: self,
            id: id.clone(),
            run,
            armed: true,
        };
        self.flush_transfers().await;
        // Re-check before touching disk in case pause/remove ran during flush.
        {
            let state = lock(&self.shared.state);
            let still_refreshing = state.offline.iter().any(|k| {
                &k.record.id() == id && matches!(k.active, Some(Active::Refreshing)) && k.run == run
            });
            if !still_refreshing {
                guard.armed = false;
                return Ok(false);
            }
        }
        let path = self.files_dir().join(&file);
        let writer = self.writer(&file);
        let settled = settled_offset(
            &api,
            &self.shared.runtime,
            (&media, encrypted),
            &path,
            &writer,
            total,
            &received,
            || {
                let state = lock(&self.shared.state);
                state
                    .offline
                    .iter()
                    .any(|k| &k.record.id() == id && k.is_refreshing_run(run))
            },
        )
        .await?;
        match settled {
            OffsetState::Cancelled => {
                guard.armed = false;
                Ok(false)
            }
            OffsetState::AlreadyComplete(len) => {
                {
                    let mut state = lock(&self.shared.state);
                    let Some(kept) = state
                        .offline
                        .iter_mut()
                        .find(|k| &k.record.id() == id && k.is_refreshing_run(run))
                    else {
                        guard.armed = false;
                        return Ok(false);
                    };
                    kept.received.store(len, Ordering::Relaxed);
                    kept.record.total = Some(len);
                    guard.armed = false;
                }
                self.offline_ended(id, run, TransferOutcome::Completed, false);
                Ok(false)
            }
            OffsetState::Resume { offset, new_total } => {
                // Persist the replacement run identity to `offline.json` before
                // making Start observable, while keeping `Active::Refreshing` so a
                // concurrent pause/remove cannot emit Cancel ahead of Start.
                let next_run = {
                    let _saving = lock(&self.shared.saving);
                    let (next_run, records) = {
                        let mut state = lock(&self.shared.state);
                        let Some(ix) = state
                            .offline
                            .iter()
                            .position(|k| &k.record.id() == id && k.is_refreshing_run(run))
                        else {
                            guard.armed = false;
                            return Ok(false);
                        };
                        state.next_run += 1;
                        let next_run = state.next_run;
                        let kept = &mut state.offline[ix];
                        if let Some(total) = new_total {
                            kept.record.total = Some(total);
                        }
                        kept.record.transfer_run = Some(next_run);
                        kept.record.last_run = kept.record.last_run.max(next_run);
                        let records: Vec<OfflineRecord> =
                            state.offline.iter().map(|k| k.record.clone()).collect();
                        (next_run, records)
                    };
                    write_json(&self.shared.dir.join("offline.json"), &records);
                    next_run
                };
                {
                    let mut state = lock(&self.shared.state);
                    let Some(ix) = state
                        .offline
                        .iter()
                        .position(|k| &k.record.id() == id && k.is_refreshing_run(run))
                    else {
                        guard.armed = false;
                        return Ok(false);
                    };
                    let job = TransferJob {
                        id: id.clone(),
                        run: next_run,
                        source,
                        path,
                        offset,
                        wifi_only: state.settings.wifi_only,
                    };
                    let kept = &mut state.offline[ix];
                    kept.received.store(offset, Ordering::Relaxed);
                    kept.run = next_run;
                    kept.active = Some(Active::Native(job.clone()));
                    // Enqueue Start while holding `state` so a concurrent pause or remove
                    // cannot enqueue Cancel ahead of it.
                    self.shared.tell_transfer(TransferEvent::Start(job));
                    guard.armed = false;
                }
                self.changed();
                Ok(true)
            }
        }
    }

    // --- The queue

    /// Starts queued downloads while the server is reached: in-process, while slots are
    /// free. In native mode every file goes to the system, each once the one before it is
    /// prepared: the system gets them in the order asked.
    fn pump(&self) {
        let native = self.shared.transfers.is_some();
        let mut started = false;
        {
            let mut guard = lock(&self.shared.state);
            let state = &mut *guard;
            let takes_a_slot = |kept: &&Kept| match &kept.active {
                Some(Active::Preparing(_)) => true,
                Some(_) => !native,
                None => false,
            };
            let running = state.offline.iter().filter(takes_a_slot).count();
            let slots = if native { 1 } else { CONCURRENT };
            let mut free = slots.saturating_sub(running);
            for kept in &mut state.offline {
                if free == 0 {
                    break;
                }
                if kept.record.status != Stored::Queued
                    || kept.active.is_some()
                    || kept.wait_until.is_some_and(|until| until > Instant::now())
                {
                    continue;
                }
                let Some(api) = self.shared.copy.mirror().library_api(&kept.record.library) else {
                    continue;
                };
                let weak = Arc::downgrade(&self.shared);
                let record = kept.record.clone();
                let wifi_only = state.settings.wifi_only;
                let received = kept.received.clone();
                let path = self.files_dir().join(&record.file);
                let writer = self.writer(&record.file);
                state.next_run += 1;
                let run = state.next_run;
                if native {
                    let task = self.shared.runtime.spawn(async move {
                        let id = record.id();
                        // Wait for any pending Cancel (e.g. from an immediate
                        // pause+resume) to finish in `on_transfer` so the disk
                        // offset is settled before preparing the new job.
                        if let Some(shared) = weak.upgrade() {
                            Downloads { shared }.flush_transfers().await;
                        } else {
                            return;
                        }
                        let still_owned = {
                            let weak = weak.clone();
                            let id = id.clone();
                            move || {
                                let Some(shared) = weak.upgrade() else {
                                    return false;
                                };
                                let state = lock(&shared.state);
                                state
                                    .offline
                                    .iter()
                                    .any(|k| k.record.id() == id && k.is_preparing_run(run))
                            }
                        };
                        let result = prepare_transfer(
                            &api,
                            &record,
                            (run, wifi_only),
                            path,
                            writer,
                            &received,
                            still_owned,
                        )
                        .await;
                        if let Some(shared) = weak.upgrade() {
                            Downloads { shared }.native_prepared(&id, run, result);
                        }
                    });
                    kept.active = Some(Active::Preparing(task.abort_handle()));
                } else {
                    let task = self.shared.runtime.spawn(async move {
                        let id = record.id();
                        let file = (&api, record.media.as_str(), path.as_path(), writer);
                        let encrypted = record.encrypted();
                        let result = fetch_to_file(file, encrypted, &received, &weak, {
                            let weak = weak.clone();
                            let id = id.clone();
                            move |total| {
                                if let Some(shared) = weak.upgrade() {
                                    Downloads { shared }.set_total(&id, total);
                                }
                            }
                        })
                        .await;
                        if let Some(shared) = weak.upgrade() {
                            Downloads { shared }.in_process_ended(&id, run, result);
                        }
                    });
                    kept.active = Some(Active::Task(task.abort_handle()));
                }
                kept.run = run;
                started = true;
                free -= 1;
            }
        }
        if started {
            self.changed();
        }
    }

    fn native_prepared(&self, id: &OfflineId, run: u64, result: Result<Prepared>) {
        match result {
            Ok(Prepared::Cancelled) => {}
            Ok(Prepared::AlreadyComplete(len)) => {
                {
                    let mut state = lock(&self.shared.state);
                    let Some(kept) = state
                        .offline
                        .iter_mut()
                        .find(|k| &k.record.id() == id && k.is_preparing_run(run))
                    else {
                        return;
                    };
                    kept.received.store(len, Ordering::Relaxed);
                    kept.record.total = Some(len);
                }
                self.offline_ended(id, run, TransferOutcome::Completed, false);
            }
            Ok(Prepared::Job { job, new_total }) => {
                // Persist the run identity before publishing Start while keeping
                // `Active::Preparing` so a concurrent pause/remove cannot emit
                // Cancel ahead of Start.
                {
                    let _saving = lock(&self.shared.saving);
                    let records = {
                        let mut state = lock(&self.shared.state);
                        let Some(kept) = state
                            .offline
                            .iter_mut()
                            .find(|k| &k.record.id() == id && k.is_preparing_run(run))
                        else {
                            return;
                        };
                        if let Some(total) = new_total {
                            kept.record.total = Some(total);
                        }
                        kept.record.transfer_run = Some(run);
                        kept.record.last_run = kept.record.last_run.max(run);
                        state
                            .offline
                            .iter()
                            .map(|k| k.record.clone())
                            .collect::<Vec<_>>()
                    };
                    write_json(&self.shared.dir.join("offline.json"), &records);
                }
                {
                    let mut state = lock(&self.shared.state);
                    let Some(kept) = state
                        .offline
                        .iter_mut()
                        .find(|k| &k.record.id() == id && k.is_preparing_run(run))
                    else {
                        return;
                    };
                    kept.active = Some(Active::Native(job.clone()));
                    // Enqueue Start while holding `state` so a concurrent pause or
                    // remove cannot enqueue Cancel ahead of it.
                    self.shared.tell_transfer(TransferEvent::Start(job));
                }
                self.changed();
                // The next one in line.
                self.pump();
            }
            Err(error) => {
                let outcome = outcome_from_error(self.shared.copy.api().is_some(), error);
                self.offline_ended(id, run, outcome, false);
            }
        }
    }

    fn in_process_ended(&self, id: &OfflineId, run: u64, result: Result<()>) {
        let connected = self.shared.copy.api().is_some();
        let outcome = match result {
            Ok(()) => TransferOutcome::Completed,
            Err(error) => outcome_from_error(connected, error),
        };
        self.offline_ended(id, run, outcome, false);
    }

    fn set_total(&self, id: &OfflineId, total: u64) {
        let changed = {
            let mut state = lock(&self.shared.state);
            match state.offline.iter_mut().find(|k| &k.record.id() == id) {
                Some(kept) if kept.record.total != Some(total) => {
                    kept.record.total = Some(total);
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.save_offline();
        }
    }

    /// Ends the download `run` of a kept file, unless it was stopped (paused,
    /// removed) or another one started since.
    fn offline_ended(&self, id: &OfflineId, run: u64, outcome: TransferOutcome, native_only: bool) {
        let connected = self.shared.copy.api().is_some();
        let retry = matches!(outcome, TransferOutcome::NetworkLost);
        {
            let mut state = lock(&self.shared.state);
            let Some(kept) = state.offline.iter_mut().find(|k| &k.record.id() == id) else {
                return;
            };
            let matches = if native_only {
                kept.is_native_run(run)
            } else {
                kept.active.is_some() && kept.run == run
            };
            if !matches {
                return;
            }
            kept.active = None;
            kept.record.transfer_run = None;
            kept.record.status = match &outcome {
                TransferOutcome::Completed => Stored::Completed,
                // Lost with the connection: it goes on once the server is back.
                TransferOutcome::NetworkLost if !connected => Stored::Queued,
                // Lost with the network: it goes on a little later, or once the copy
                // connects again.
                TransferOutcome::NetworkLost => {
                    kept.wait_until = Some(Instant::now() + RETRY_AFTER);
                    Stored::Queued
                }
                TransferOutcome::Failed(error) => Stored::Failed(error.clone()),
            };
        }
        if retry && connected {
            let weak = Arc::downgrade(&self.shared);
            self.shared.runtime.spawn(async move {
                tokio::time::sleep(RETRY_AFTER).await;
                if let Some(shared) = weak.upgrade() {
                    Downloads { shared }.pump();
                }
            });
        }
        self.save_offline();
        self.changed();
        if outcome == TransferOutcome::Completed {
            self.shared.tell(DownloadsEvent::Available(id.clone()));
        }
        self.pump();
    }

    fn cancel_transfer(&self, id: OfflineId, run: u64) {
        self.shared.tell_transfer(TransferEvent::Cancel { id, run });
    }

    /// Waits until `on_transfer` has processed every event enqueued so far.
    async fn flush_transfers(&self) {
        let Some(transfers) = &self.shared.transfers else {
            return;
        };
        let (tx, rx) = oneshot::channel();
        if transfers.send(TransferMsg::Flush(tx)).is_ok() {
            let _ = rx.await;
        }
    }

    /// Sets a kept file's status, then lets `change` change it further.
    fn set_status(&self, id: &OfflineId, status: Stored, change: impl FnOnce(&mut Kept)) {
        {
            let mut state = lock(&self.shared.state);
            let Some(kept) = state.offline.iter_mut().find(|k| &k.record.id() == id) else {
                return;
            };
            kept.record.status = status;
            change(kept);
        }
        self.save_offline();
        self.changed();
    }

    // --- Storage and listener

    fn files_dir(&self) -> PathBuf {
        self.shared.dir.join("files")
    }

    /// The writer lock of a file in `files/` (see [`Shared::writers`]).
    fn writer(&self, file: &str) -> Arc<AsyncMutex<()>> {
        let mut writers = lock(&self.shared.writers);
        Arc::clone(writers.entry(file.to_owned()).or_default())
    }

    fn changed(&self) {
        *lock(&self.shared.last_progress) = Some(Instant::now());
        self.shared.tell(DownloadsEvent::Changed);
    }

    fn save_offline(&self) {
        let _saving = lock(&self.shared.saving);
        let records: Vec<OfflineRecord> = (lock(&self.shared.state).offline.iter())
            .map(|kept| kept.record.clone())
            .collect();
        write_json(&self.shared.dir.join("offline.json"), &records);
    }

    fn save_copies(&self) {
        let _saving = lock(&self.shared.saving);
        let copies: Vec<SavedCopy> = (lock(&self.shared.state).copies.iter())
            .filter(|copy| copy.task.is_none())
            .map(Copy::saved)
            .collect();
        write_json(&self.shared.dir.join("copies.json"), &copies);
    }
}

/// Tells the listener of progress, at most every [`PROGRESS_EVERY`].
fn progressed(shared: &Weak<Shared>) {
    let Some(shared) = shared.upgrade() else {
        return;
    };
    {
        let mut last = lock(&shared.last_progress);
        if last.is_some_and(|last| last.elapsed() < PROGRESS_EVERY) {
            return;
        }
        *last = Some(Instant::now());
    }
    shared.tell(DownloadsEvent::Changed);
}

/// The name of a kept file in `files/`: the library and media ids, made safe, with
/// the extension of its name; an encrypted one's is `.enc` (its name is secret and
/// its bytes are not the plain file's).
fn file_name(library: &str, media: &Media, encrypted: bool) -> String {
    let safe = |text: &str| -> String {
        text.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let extension = if encrypted {
        "enc".to_owned()
    } else {
        Path::new(&media.name)
            .extension()
            .and_then(|e| e.to_str())
            .map(safe)
            .filter(|e| !e.is_empty() && e.len() <= 8)
            .unwrap_or_else(|| "bin".to_owned())
    };
    format!("{}.{}.{extension}", safe(library), safe(&media.id))
}

fn outcome_from_error(connected: bool, error: Error) -> TransferOutcome {
    if !connected || matches!(error, Error::Network { .. } | Error::Timeout { .. }) {
        TransferOutcome::NetworkLost
    } else {
        TransferOutcome::Failed(error.to_string())
    }
}

enum Prepared {
    Job {
        job: TransferJob,
        new_total: Option<u64>,
    },
    AlreadyComplete(u64),
    Cancelled,
}

enum OffsetState {
    Resume { offset: u64, new_total: Option<u64> },
    AlreadyComplete(u64),
    Cancelled,
}

/// Checks the settled bytes on disk for a native transfer: truncates if the file
/// outgrew `total` or the server's file changed size, confirms completion when the
/// file already reached the server's length (even if `total` was never persisted),
/// and otherwise returns the byte offset to resume from.
///
/// Re-checks `still_owned` under the per-file writer lock before mutating the file
/// or updating `received` so a superseded preparation or refresh never truncates a
/// newer run's destination.
#[allow(clippy::too_many_arguments)]
async fn settled_offset(
    api: &LibraryApi,
    runtime: &tokio::runtime::Handle,
    (media, encrypted): (&str, bool),
    path: &Path,
    writer: &Arc<AsyncMutex<()>>,
    total: Option<u64>,
    received: &AtomicU64,
    still_owned: impl Fn() -> bool,
) -> Result<OffsetState> {
    let mut offset = {
        let writing = Arc::new(Arc::clone(writer).lock_owned().await);
        if !still_owned() {
            return Ok(OffsetState::Cancelled);
        }
        let len = file_len(runtime, path).await;
        if total.is_some_and(|expected| len > expected) {
            if !still_owned() {
                return Ok(OffsetState::Cancelled);
            }
            truncate(runtime, path, &writing).await?;
            received.store(0, Ordering::Relaxed);
            0
        } else {
            received.store(len, Ordering::Relaxed);
            len
        }
    };
    let mut new_total = None;
    if encrypted
        && offset > 0
        && let Some(remote) = replaced(api, media, runtime, path).await?
    {
        let writing = Arc::new(Arc::clone(writer).lock_owned().await);
        if !still_owned() {
            return Ok(OffsetState::Cancelled);
        }
        truncate(runtime, path, &writing).await?;
        offset = 0;
        received.store(0, Ordering::Relaxed);
        new_total = Some(remote);
    }
    if offset > 0 && total.is_none_or(|expected| offset == expected) {
        let remote = remote_len(api, media).await?;
        if !still_owned() {
            return Ok(OffsetState::Cancelled);
        }
        if remote == offset {
            return Ok(OffsetState::AlreadyComplete(offset));
        }
        new_total = Some(remote);
        // Keep a partial file whose size was not yet known; truncate if it outgrew
        // the server's file or the server's file changed size since `total`.
        if offset > remote || total.is_some() {
            let writing = Arc::new(Arc::clone(writer).lock_owned().await);
            if !still_owned() {
                return Ok(OffsetState::Cancelled);
            }
            truncate(runtime, path, &writing).await?;
            offset = 0;
            received.store(0, Ordering::Relaxed);
        }
    }
    Ok(OffsetState::Resume { offset, new_total })
}

/// Prepares a [`TransferJob`] on the runtime: checks the bytes already on disk
/// (truncating if the file outgrew the expected size, or confirming completion if it
/// already reached it) and obtains an [`AuthorizedUrl`] with a valid server token.
async fn prepare_transfer(
    api: &LibraryApi,
    record: &OfflineRecord,
    (run, wifi_only): (u64, bool),
    path: PathBuf,
    writer: Arc<AsyncMutex<()>>,
    received: &AtomicU64,
    still_owned: impl Fn() -> bool,
) -> Result<Prepared> {
    let runtime = tokio::runtime::Handle::current();
    let (offset, new_total) = match settled_offset(
        api,
        &runtime,
        (&record.media, record.encrypted()),
        &path,
        &writer,
        record.total,
        received,
        still_owned,
    )
    .await?
    {
        OffsetState::Cancelled => return Ok(Prepared::Cancelled),
        OffsetState::AlreadyComplete(len) => return Ok(Prepared::AlreadyComplete(len)),
        OffsetState::Resume { offset, new_total } => (offset, new_total),
    };
    let source = api
        .media_url(&record.media, &MediaFileQuery::default())
        .await?;
    Ok(Prepared::Job {
        job: TransferJob {
            id: record.id(),
            run,
            source,
            path,
            offset,
            wifi_only,
        },
        new_total,
    })
}

async fn file_len(runtime: &tokio::runtime::Handle, path: &Path) -> u64 {
    let path = path.to_owned();
    runtime
        .spawn_blocking(move || std::fs::metadata(path).map(|m| m.len()).unwrap_or(0))
        .await
        .unwrap_or(0)
}

/// The media `.1` of the library `.0` to download to the file `.2`, with that
/// file's writer lock (see [`Shared::writers`]).
type FileToFetch<'a> = (&'a LibraryApi, &'a str, &'a Path, Arc<AsyncMutex<()>>);

/// Downloads a media's file (its data part in an encrypted library, as the server
/// serves it by ranges) to a file, going on from what the file already holds.
/// `received` follows the bytes on disk; `on_total` hears the size once known. Starts
/// over when the server's file is another one than what is there: an `encrypted` one by
/// its start, any by its `ETag` between two parts.
///
/// Holds the file's writer lock until its last write is on disk, even once aborted:
/// each write runs on the blocking pool with the lock and the file.
async fn fetch_to_file(
    (api, media, path, writer): FileToFetch<'_>,
    encrypted: bool,
    received: &AtomicU64,
    shared: &Weak<Shared>,
    on_total: impl Fn(u64),
) -> Result<()> {
    let writing = Arc::new(writer.lock_owned().await);
    let runtime = tokio::runtime::Handle::current();
    let opened = {
        let path = path.to_owned();
        runtime.spawn_blocking(move || {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?;
            let len = file.metadata()?.len();
            Ok::<_, std::io::Error>((Arc::new(file), len))
        })
    };
    let (file, mut offset) = (opened.await)
        .map_err(|error| Error::Storage {
            message: format!("cannot write the file: {error}"),
        })?
        .map_err(storage("cannot write the file"))?;
    if encrypted && offset > 0 && (replaced(api, media, &runtime, path).await?).is_some() {
        truncate(&runtime, path, &writing).await?;
        offset = 0;
    }
    received.store(offset, Ordering::Relaxed);
    let mut version: Option<String> = None;
    loop {
        let range = format!("bytes={}-{}", offset, offset + CHUNK - 1);
        let request = Request::get(api.media_path(media)).header("Range", range);
        let response = match api.client().request(request).await {
            // Asked past the end: complete if the server's file is that long, else it
            // changed since (now shorter): start over.
            Err(Error::Transport {
                status: Some(416), ..
            }) if offset > 0 => {
                if remote_len(api, media).await? == offset {
                    on_total(offset);
                    return Ok(());
                }
                truncate(&runtime, path, &writing).await?;
                offset = 0;
                received.store(0, Ordering::Relaxed);
                continue;
            }
            other => other?,
        };
        let total = match response.status {
            206 => content_range_total(response.header("content-range")).ok_or_else(|| {
                Error::malformed("a part of the file came without its size", None)
            })?,
            // No range support: the whole file, only from its start.
            200 if offset == 0 => response.body.len() as u64,
            200 => {
                return Err(Error::malformed(
                    "the server cannot send parts of this file: it needs an update",
                    None,
                ));
            }
            status => {
                return Err(Error::malformed(
                    format!("unexpected answer {status} to a part of the file"),
                    None,
                ));
            }
        };
        let now = response.header("etag").map(str::to_owned);
        if version.is_some() && now.is_some() && version != now {
            // Replaced since the last part.
            truncate(&runtime, path, &writing).await?;
            (offset, version) = (0, None);
            received.store(0, Ordering::Relaxed);
            continue;
        }
        version = now;
        on_total(total);
        if response.body.is_empty() && offset < total {
            return Err(Error::malformed("the server sent an empty part", None));
        }
        let len = response.body.len() as u64;
        write_part(&runtime, &file, &writing, response.body).await?;
        offset += len;
        received.store(offset, Ordering::Relaxed);
        progressed(shared);
        if offset >= total {
            break;
        }
    }
    Ok(())
}

/// The length of a media's file on the server (its data part in an encrypted
/// library).
async fn remote_len(api: &LibraryApi, media: &str) -> Result<u64> {
    let request = Request::get(api.media_path(media)).header("Range", "bytes=0-0");
    let response = api.client().request(request).await?;
    match response.status {
        206 => content_range_total(response.header("content-range"))
            .ok_or_else(|| Error::malformed("a part of the file came without its size", None)),
        _ => Ok(response.body.len() as u64),
    }
}

/// How many bytes tell an encrypted file from another: the fixed part of the header of the
/// second version, which ends with a salt that each encryption draws.
const START: usize = 56;

/// The first bytes of a file, [`START`] at most.
fn file_start(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut start = Vec::with_capacity(START);
    (std::fs::File::open(path)?.take(START as u64)).read_to_end(&mut start)?;
    Ok(start)
}

/// The size of the encrypted file of a media on the server when it is not the one the file
/// at `path` is the beginning of: encrypted again since, its other bytes don't go with
/// those. `None` while it is the same.
async fn replaced(
    api: &LibraryApi,
    media: &str,
    runtime: &tokio::runtime::Handle,
    path: &Path,
) -> Result<Option<u64>> {
    let here = {
        let path = path.to_owned();
        runtime.spawn_blocking(move || file_start(&path)).await
    };
    let here = here
        .map_err(|error| Error::storage(format!("cannot read the file: {error}")))?
        .map_err(storage("cannot read the file"))?;
    let range = format!("bytes=0-{}", START - 1);
    let request = Request::get(api.media_path(media)).header("Range", range);
    let response = api.client().request(request).await?;
    let total = match response.status {
        206 => content_range_total(response.header("content-range"))
            .ok_or_else(|| Error::malformed("a part of the file came without its size", None))?,
        _ => response.body.len() as u64,
    };
    let there = &response.body[..response.body.len().min(START)];
    Ok((here != there).then_some(total))
}

/// Empties the file at `path` on the blocking pool, holding `writing` until done.
/// Through a handle of its own: one that appends cannot truncate (Windows).
async fn truncate(
    runtime: &tokio::runtime::Handle,
    path: &Path,
    writing: &Arc<OwnedMutexGuard<()>>,
) -> Result<()> {
    let (path, writing) = (path.to_owned(), Arc::clone(writing));
    let emptied = runtime.spawn_blocking(move || {
        let _writing = writing;
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)?
            .set_len(0)
    });
    (emptied.await)
        .map_err(|error| Error::Storage {
            message: format!("cannot write the file: {error}"),
        })?
        .map_err(storage("cannot write the file"))
}

/// Appends `bytes` to `file` on the blocking pool, holding `writing` until done.
async fn write_part(
    runtime: &tokio::runtime::Handle,
    file: &Arc<std::fs::File>,
    writing: &Arc<OwnedMutexGuard<()>>,
    bytes: Vec<u8>,
) -> Result<()> {
    use std::io::Write as _;
    let (file, writing) = (Arc::clone(file), Arc::clone(writing));
    let written = runtime.spawn_blocking(move || {
        let _writing = writing;
        (&*file).write_all(&bytes)
    });
    (written.await)
        .map_err(|error| Error::Storage {
            message: format!("cannot write the file: {error}"),
        })?
        .map_err(storage("cannot write the file"))
}

/// The total of a `Content-Range: bytes a-b/total` header.
fn content_range_total(header: Option<&str>) -> Option<u64> {
    header?.rsplit('/').next()?.trim().parse().ok()
}

/// Saves a media's file to `path` through a partial file of its own (see
/// [`Downloads::save_copy`]).
async fn save_media(
    api: &LibraryApi,
    media: &Media,
    path: &Path,
    received: &AtomicU64,
    shared: &Weak<Shared>,
) -> Result<()> {
    let part = create_part(path).await?;
    let written = async {
        if api.is_encrypted() {
            let reader = api.open_encrypted_media(media).await?;
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .open(&part.path)
                .await
                .map_err(storage("cannot write the file"))?;
            let mut offset = 0;
            while offset < reader.len() {
                let chunk = reader.read_at(offset, CHUNK as usize).await?;
                if chunk.is_empty() {
                    break;
                }
                file.write_all(&chunk)
                    .await
                    .map_err(storage("cannot write the file"))?;
                offset += chunk.len() as u64;
                received.store(offset, Ordering::Relaxed);
                progressed(shared);
            }
            file.flush().await.map_err(storage("cannot write the file"))
        } else {
            let file = (api, media.id.as_str(), part.path.as_path(), Arc::default());
            fetch_to_file(file, false, received, shared, |_| {}).await
        }
    }
    .await;
    written?;
    part.finish(path).await
}

/// A partial file, removed when dropped unless [`Part::finish`]ed.
struct Part {
    path: PathBuf,
    done: bool,
}

impl Drop for Part {
    fn drop(&mut self) {
        if !self.done {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Part {
    /// Moves it in place of `path`.
    async fn finish(mut self, path: &Path) -> Result<()> {
        tokio::fs::rename(&self.path, path)
            .await
            .map_err(storage("cannot save the file"))?;
        self.done = true;
        Ok(())
    }
}

/// The partial file of `path` at `attempt`: `photo.jpg` downloads to `photo.jpg.part`,
/// then `photo.jpg.1.part`...
fn part_path(path: &Path, attempt: u32) -> PathBuf {
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    if attempt > 0 {
        name.push(format!(".{attempt}"));
    }
    name.push(".part");
    path.with_file_name(name)
}

/// Creates a partial file of its own beside `path`, never an existing one.
async fn create_part(path: &Path) -> Result<Part> {
    for attempt in 0..PART_ATTEMPTS {
        let candidate = part_path(path, attempt);
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
            .await
        {
            Ok(_) => {
                return Ok(Part {
                    path: candidate,
                    done: false,
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(storage("cannot create the file")(error)),
        }
    }
    Err(Error::Storage {
        message: "too many partial files beside this one".to_owned(),
    })
}

fn remove_file(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(storage("cannot remove the file")(error))
        }
        _ => Ok(()),
    }
}

/// A missing or unreadable file gives the default.
async fn read_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    tokio::fs::read(path)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Written through a temporary file, so a crash never leaves half of it.
fn write_json<T: Serialize>(path: &Path, value: &T) {
    let write = || -> std::io::Result<()> {
        let json = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, json)?;
        std::fs::rename(&temp, path)
    };
    // The state stays right in memory; the next write tries again.
    let _ = write();
}
