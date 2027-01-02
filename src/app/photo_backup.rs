//! The backup of a device's photos and videos to photo libraries ([`PhotoBackup`]): the
//! phone app's `photo-sync.ts` and what is around it.
//!
//! The app gives the device's photos ([`DevicePhotos`]) and calls [`PhotoBackup::run`]
//! when it can: at launch, when the photos changed, in the time the system gives it in
//! the background, and at [`BackupPass::next`]. A pass takes the libraries the user
//! turned on ([`PhotoBackup::set_enabled`]) in turn, the last begun last: it lists the
//! photos taken since the last pass (all of them at first, once a day, and after
//! [`PhotoBackup::photos_changed`]), then sends those due, the oldest first.
//!
//! **What is where** is one row per library and photo, in the copy's store
//! ([`crate::mirror::photos`]): what is to send, and the media each photo sent became.
//! A pass stopped at any point, by the app or its end, loses nothing: a photo is to
//! send until the server's answer is stored. Before one is sent:
//!
//! 1. a media of the copy with this photo as its origin (platform, id, file name) is
//!    linked, and nothing is read;
//! 2. a media with the file's hash, asked of the server, is linked;
//! 3. else it is sent; refused as a duplicate, the media the server names is linked.
//!
//! So a photo whose answer was lost is only tried again.
//!
//! **Retries**: after a failure a photo waits [`RETRY_FIRST`], doubled each time up to
//! [`RETRY_MOST`]. One the server refuses is [`PhotoState::Failed`] until the user asks
//! ([`PhotoBackup::retry`]); one no longer on the device is forgotten. Without the
//! server the pass stops, and nothing is counted.
//!
//! **Encrypted libraries** are sent to in the foreground only, once their passphrase is
//! set: else they are in [`BackupPass::locked`]. What is sent there is what
//! [`super::uploads`] sends: everything the app knows of the photo, encrypted.
//!
//! **Links**: a grid asks for the photos of its medias ([`PhotoBackup::photos_of`]) and
//! the medias of the device's photos ([`PhotoBackup::medias_of`]). Only the rows prove
//! that a photo is on this device: ids are local to a device, so a media's origin does
//! not.
//!
//! **Deleting on the device**: when the server says it deleted the media of a photo,
//! the photo is in [`PhotoBackup::photos_to_delete`] until the app answers with
//! [`PhotoBackup::photos_deleted`] or [`PhotoBackup::keep_photos`]. Only what the
//! server says it deleted counts, by its deletions list or its events: not a media a
//! sync no longer finds, a library removed or no longer shared, nor a deletion of the
//! user's still waiting to be sent.
//!
//! **Transfers by the system** (iOS background `URLSession`, Android's):
//! [`PhotoBackup::open_native`] writes the whole request body of a photo to a file and
//! gives the app a [`TransferJob`], as [`super::downloads`] does; see `transfers.rs`.

mod transfers;

#[cfg(all(test, feature = "sqlite"))]
mod tests;

pub use transfers::{OnTransfer, TRANSFERS, TransferEnd, TransferEvent, TransferJob};

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle};

use super::ServerCopy;
use super::uploads::add_access;
use super::uploads::send::{FileRead, FileSender, SentFile, VideoReader};
use crate::client::now_ms;
use crate::error::{Error, ErrorKind, Result};
use crate::library::UploadFile;
use crate::mirror::photos::{PhotoBackupLibrary, PhotoFilter, PhotoScan};
use crate::mirror::{MirrorEvent, MirrorStore};
use crate::types::library::{LibraryType, ServerLibraryForRead};
use crate::types::media::MediaForUpdate;
use rs_plugin_common_interfaces::RsLink;
use transfers::{Native, Transfer};

pub use crate::mirror::photos::{
    BackupCounts, BackupPhoto, DevicePhoto, KnownPhoto, PhotoProblem, PhotoState,
};

/// The wait after a photo's first failure; doubled after each other.
pub const RETRY_FIRST: Duration = Duration::from_secs(30);
/// The longest wait between two tries of a photo.
pub const RETRY_MOST: Duration = Duration::from_secs(6 * 3600);
/// How often all the photos of the device are listed again.
pub const FULL_SCAN_EVERY: Duration = Duration::from_secs(24 * 3600);
/// How long before the last scan the next one starts from: a photo may come in the
/// device's library after the date it bears (a long video, one received).
pub const SCAN_OVERLAP: Duration = Duration::from_secs(3600);
/// Photos asked from the device at once.
pub const SCAN_PAGE: u32 = 100;
/// The listener is told of progress alone at most this often.
pub const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// Photos read from the queue at once.
const DUE_PAGE: usize = 100;
/// How long the server has to answer when a transfer lost its network.
const PING_TIMEOUT: Duration = Duration::from_secs(5);

/// Why the device did not give photos.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Error))]
pub enum PhotoError {
    /// [`PhotosQuery::after`] is no longer valid: the scan starts again.
    #[error("the cursor is no longer valid")]
    Cursor,
    /// The photo is no longer on the device.
    #[error("the photo is gone")]
    Gone,
    /// The device cannot give it now: in the cloud, without a network or in the
    /// background.
    #[error("the photo is not available now")]
    Unavailable,
    #[error("{message}")]
    Other { message: String },
}

#[cfg(feature = "uniffi")]
impl From<uniffi::UnexpectedUniFFICallbackError> for PhotoError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        PhotoError::Other {
            message: error.reason,
        }
    }
}

/// Which photos a page has ([`DevicePhotos::photos`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PhotosQuery {
    /// Those after this cursor ([`PhotosPage::next`]).
    pub after: Option<String>,
    /// Those taken since then, in Unix milliseconds; `None`: all.
    pub since: Option<i64>,
    /// How many at most.
    pub limit: u32,
}

/// A page of the device's photos and videos.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PhotosPage {
    pub photos: Vec<DevicePhoto>,
    /// The cursor of the next page; `None` for the last.
    pub next: Option<String>,
}

/// A photo ready to read.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PreparedPhoto {
    /// Its file, and what the device knows of it. Its origin is set by the backup, its
    /// name and date are the listed ones when it has none.
    pub file: SentFile,
    /// The file is a copy made for the backup: removed once read.
    pub temporary: bool,
}

/// The photos and videos of the device, given by the app.
#[cfg_attr(feature = "uniffi", uniffi::export(with_foreign))]
#[async_trait::async_trait]
pub trait DevicePhotos: Send + Sync {
    /// The device's platform, `ios` or `android`: the platform of the origin of what is
    /// sent.
    fn platform(&self) -> String;

    /// A page of the photos and videos, the oldest first.
    async fn photos(&self, query: PhotosQuery) -> std::result::Result<PhotosPage, PhotoError>;

    /// Makes a photo readable. In the `background`, one that is only in the cloud is
    /// not downloaded: [`PhotoError::Unavailable`].
    async fn prepare(
        &self,
        id: String,
        background: bool,
    ) -> std::result::Result<PreparedPhoto, PhotoError>;
}

/// When a pass runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum BackupMode {
    /// The user has the app open.
    Foreground,
    /// In the time the system gives: nothing is downloaded from the device's cloud,
    /// encrypted libraries wait, and transfers made by the system are not waited for.
    Background,
}

/// Why a pass ended before all was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum PassStop {
    /// [`PhotoBackup::cancel`].
    Cancelled,
    /// The server cannot be reached, or no longer takes the user's token.
    Offline,
}

/// What a pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct BackupPass {
    /// Photos sent.
    pub sent: u64,
    /// Photos the library had, linked.
    pub already_there: u64,
    /// Photos the server refused: not tried again unless the user asks.
    pub failed: u64,
    /// How many photos there were to send, once listed.
    pub total: u64,
    /// Transfers the system still makes ([`PhotoBackup::open_native`]).
    pub transferring: u64,
    /// The encrypted libraries passed over: [`LibraryBackup::locked`], or the pass was in
    /// the background.
    pub locked: Vec<String>,
    /// The device did not list all its photos (the user does not allow it...).
    pub unlisted: bool,
    pub stopped: Option<PassStop>,
    /// When to run again for what is left, in Unix milliseconds; `None` when nothing
    /// waits for a time: run again when the photos change, a library is unlocked or a
    /// transfer ends.
    pub next: Option<i64>,
}

/// What the backup is doing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum BackupPhase {
    /// Nothing: no pass ran, or the last was stopped.
    #[default]
    Idle,
    /// The device's photos are listed.
    Scanning,
    /// A photo is read.
    Preparing,
    /// A photo is sent.
    Sending,
    /// Done for now: some are tried again later.
    Waiting,
    /// The last pass sent all it could.
    Completed,
}

/// The photo being sent.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct CurrentPhoto {
    pub library: String,
    pub photo: DevicePhoto,
    /// Bytes sent, out of `total` once known.
    pub sent: u64,
    pub total: Option<u64>,
}

/// The backup to one library.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LibraryBackup {
    pub library: String,
    pub enabled: bool,
    /// Encrypted, its passphrase not set, or restored and not confirmed yet
    /// ([`KeyringState::to_confirm`](crate::mirror::KeyringState::to_confirm)): nothing is
    /// sent until it is.
    pub locked: bool,
    pub counts: BackupCounts,
}

/// Where the backup stands, to show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PhotoBackupState {
    pub phase: BackupPhase,
    /// The library of the pass under way.
    pub library: Option<String>,
    pub current: Option<CurrentPhoto>,
    /// The pass under way, or the last.
    pub pass: BackupPass,
    /// The libraries photos can be backed up to, on or off, in the sidebar's order.
    pub libraries: Vec<LibraryBackup>,
}

impl PhotoBackupState {
    /// Photos done in the pass, out of how many: `None` while they are listed.
    pub fn progress(&self) -> Option<(u64, u64)> {
        let pass = &self.pass;
        let done = pass.sent + pass.already_there + pass.failed;
        (self.phase != BackupPhase::Scanning && pass.total > 0)
            .then_some((done.min(pass.total), pass.total))
    }

    /// Photos that need the user, in every library backed up to.
    pub fn failed(&self) -> u64 {
        (self.libraries.iter())
            .filter(|library| library.enabled)
            .map(|library| library.counts.failed)
            .sum()
    }

    /// What the pass did: "3 uploaded · 2 already on server".
    pub fn message(&self) -> String {
        let mut parts = vec![format!("{} uploaded", self.pass.sent)];
        if self.pass.already_there > 0 {
            parts.push(format!("{} already on server", self.pass.already_there));
        }
        let failed = self.failed();
        if failed > 0 {
            parts.push(format!("{failed} need attention"));
        }
        if self.phase == BackupPhase::Waiting {
            parts.push(RETRYING.to_owned());
        }
        parts.join(" · ")
    }

    /// Where it stands: "Backed up 3/10"; empty when there is nothing to say.
    pub fn status(&self) -> String {
        let done = || {
            self.progress()
                .map(|(done, total)| format!("Backed up {done}/{total}"))
        };
        match self.phase {
            BackupPhase::Idle => String::new(),
            BackupPhase::Scanning => "Scanning device photos…".to_owned(),
            BackupPhase::Preparing | BackupPhase::Sending => done().unwrap_or_default(),
            BackupPhase::Waiting => match done() {
                Some(done) => format!("{done} · {RETRYING}"),
                None => RETRYING.to_owned(),
            },
            BackupPhase::Completed => match self.failed() {
                0 => "Backup complete".to_owned(),
                1 => "Backup incomplete · 1 photo needs attention".to_owned(),
                failed => format!("Backup incomplete · {failed} photos need attention"),
            },
        }
    }
}

const RETRYING: &str = "Waiting to retry automatically";

/// A device photo in one library.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PhotoId {
    pub library: String,
    pub photo: String,
}

impl PhotoId {
    fn of(row: &BackupPhoto) -> PhotoId {
        PhotoId {
            library: row.library.clone(),
            photo: row.photo.id.clone(),
        }
    }
}

/// A photo of the device whose media was deleted from the library it was backed up to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PhotoToDelete {
    pub library: String,
    pub photo: DevicePhoto,
    /// The media deleted.
    pub media: String,
}

/// What the listener hears.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum PhotoBackupEvent {
    /// The state changed, or a photo moved on: read [`PhotoBackup::state`] again.
    Changed,
    /// Photos were linked to medias of this library, or no longer are.
    Links { library: String },
    /// [`PhotoBackup::photos_to_delete`] changed.
    ToDelete,
}

/// What the app gives to hear the changes. Called on the runtime's threads.
pub trait OnPhotoBackup: Fn(PhotoBackupEvent) + Send + Sync + 'static {}
impl<F: Fn(PhotoBackupEvent) + Send + Sync + 'static> OnPhotoBackup for F {}

/// Whether the user may back up photos to `library`: a photo library they can add files
/// to.
pub fn can_back_up(library: &ServerLibraryForRead) -> bool {
    library.kind == LibraryType::Photos && add_access(library).files
}

/// How long a photo waits after it failed `attempts` times.
pub fn retry_delay(attempts: u32) -> Duration {
    (RETRY_FIRST.saturating_mul(1 << attempts.saturating_sub(1).min(16))).min(RETRY_MOST)
}

/// The backup of the device's photos to the libraries of one server. Cheap to clone:
/// clones share it. Dropping the last one leaves the system's transfers running.
#[derive(Clone)]
pub struct PhotoBackup {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for PhotoBackup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PhotoBackup").finish_non_exhaustive()
    }
}

struct Shared {
    copy: ServerCopy,
    photos: Arc<dyn DevicePhotos>,
    reader: Option<Arc<dyn VideoReader>>,
    runtime: tokio::runtime::Handle,
    events: mpsc::UnboundedSender<PhotoBackupEvent>,
    /// `None`: files are sent in this process.
    native: Option<Native>,
    /// Held by the pass under way.
    passing: AsyncMutex<()>,
    /// Held while the libraries' settings are changed or read again.
    settings: AsyncMutex<()>,
    /// Raised by [`PhotoBackup::cancel`].
    cancels: watch::Sender<u64>,
    /// Raised when a library is turned off or goes away.
    offs: watch::Sender<u64>,
    /// A transfer of the system ended.
    freed: Notify,
    state: Mutex<State>,
    last_progress: Mutex<Option<Instant>>,
    follow: Mutex<Option<AbortHandle>>,
}

#[derive(Default)]
struct State {
    shown: PhotoBackupState,
    /// Photos the app is deleting from the device: not sent meanwhile.
    reserved: HashSet<String>,
    /// Those the system makes.
    transfers: HashMap<PhotoId, Transfer>,
    /// The last [`TransferJob::run`] given.
    last_run: u64,
}

impl State {
    fn is_on(&self, library: &str) -> bool {
        (self.shown.libraries.iter()).any(|l| l.library == library && l.enabled)
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(follow) = lock(&self.follow).take() {
            follow.abort();
        }
    }
}

/// What came of a photo.
enum Step {
    /// On with the next.
    Next,
    /// The server cannot be reached, or no longer takes the user's token.
    Offline,
    /// The library's passphrase is no longer set.
    Locked,
    /// The system has as many transfers as it is given at once, in the background.
    Full,
}

/// Why a photo was not sent.
enum Cause {
    Locked,
    /// [`PhotoProblem::Server`] is not the photo's fault when the server is not usable
    /// ([`PhotoBackup::is_usable`]).
    Problem(PhotoProblem),
}

fn cause(error: &Error) -> Cause {
    match error.kind() {
        ErrorKind::PassphraseRequired | ErrorKind::KeyringNotConfirmed => Cause::Locked,
        ErrorKind::Storage => Cause::Problem(PhotoProblem::Unreadable),
        _ => Cause::Problem(match error.status() {
            Some(401 | 403 | 408 | 409 | 429) => PhotoProblem::Server,
            Some(400..=499) => PhotoProblem::Refused,
            _ => PhotoProblem::Server,
        }),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// A task stopped when nobody waits for it any more.
struct Waited<T>(JoinHandle<T>);

impl<T> Drop for Waited<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A file removed when dropped.
struct Removed(Option<PathBuf>);

impl Removed {
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for Removed {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The end of a pass, whatever ends it: what it was doing is no longer shown.
struct Passing(Arc<Shared>);

impl Drop for Passing {
    fn drop(&mut self) {
        {
            let shown = &mut lock(&self.0.state).shown;
            shown.library = None;
            if self.0.native.is_none() {
                shown.current = None;
            }
            if !matches!(shown.phase, BackupPhase::Waiting | BackupPhase::Completed) {
                shown.phase = BackupPhase::Idle;
            }
        }
        self.0.changed();
    }
}

impl Shared {
    fn tell(&self, event: PhotoBackupEvent) {
        let _ = self.events.send(event);
    }

    fn changed(&self) {
        *lock(&self.last_progress) = Some(Instant::now());
        self.tell(PhotoBackupEvent::Changed);
    }

    /// Whether [`PROGRESS_EVERY`] went by since the listener was last told.
    fn is_time(&self) -> bool {
        lock(&self.last_progress).is_none_or(|last| last.elapsed() >= PROGRESS_EVERY)
    }

    /// Tells of progress, at most every [`PROGRESS_EVERY`].
    fn moved(&self) {
        if self.is_time() {
            self.changed();
        }
    }

    fn set_phase(&self, phase: BackupPhase) {
        let was = std::mem::replace(&mut lock(&self.state).shown.phase, phase);
        // From one photo to the next it goes back and forth: grouped as progress.
        let quiet = |phase| matches!(phase, BackupPhase::Preparing | BackupPhase::Sending);
        if was != phase && !(quiet(was) && quiet(phase)) {
            self.changed();
        } else {
            self.moved();
        }
    }
}

impl PhotoBackup {
    /// The backup of the photos of this device to `copy`'s server, sent in this process:
    /// on phones, only while the app runs. `reader` reads the videos sent to an
    /// encrypted library; `listener` hears every change. Call it on a tokio runtime: the
    /// backup runs there. One per copy; opening it starts nothing ([`Self::run`]).
    pub async fn open(
        copy: ServerCopy,
        photos: Arc<dyn DevicePhotos>,
        reader: Option<Arc<dyn VideoReader>>,
        listener: impl OnPhotoBackup,
    ) -> Result<PhotoBackup> {
        Self::open_inner(copy, photos, reader, listener, None).await
    }

    async fn open_inner(
        copy: ServerCopy,
        photos: Arc<dyn DevicePhotos>,
        reader: Option<Arc<dyn VideoReader>>,
        listener: impl OnPhotoBackup,
        native: Option<Native>,
    ) -> Result<PhotoBackup> {
        let runtime = tokio::runtime::Handle::current();
        let (events, mut heard) = mpsc::unbounded_channel();
        runtime.spawn(async move {
            while let Some(event) = heard.recv().await {
                listener(event);
            }
        });
        let backup = PhotoBackup {
            shared: Arc::new(Shared {
                copy,
                photos,
                reader,
                runtime,
                events,
                native,
                passing: AsyncMutex::default(),
                settings: AsyncMutex::default(),
                cancels: watch::Sender::new(0),
                offs: watch::Sender::new(0),
                freed: Notify::new(),
                state: Mutex::default(),
                last_progress: Mutex::default(),
                follow: Mutex::default(),
            }),
        };
        backup.follow();
        backup.restore_transfers().await?;
        backup.refresh().await?;
        Ok(backup)
    }

    fn store(&self) -> &dyn MirrorStore {
        self.shared.copy.mirror().store()
    }

    /// Runs `future` on the backup's runtime, so it can be awaited from any executor;
    /// stopped if this is dropped.
    async fn on_runtime<T: Send + 'static>(
        &self,
        future: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Result<T> {
        let mut task = Waited(self.shared.runtime.spawn(future));
        (&mut task.0).await.unwrap_or_else(|error| {
            Err(Error::Cancelled {
                message: error.to_string(),
            })
        })
    }

    /// Follows what the server deletes, the library list, and the encrypted libraries
    /// unlocked: their photos to delete were not listed before.
    fn follow(&self) {
        let mut events = self.shared.copy.mirror().subscribe();
        let weak = Arc::downgrade(&self.shared);
        let task = self.shared.runtime.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                let event = match events.recv().await {
                    Ok(
                        event @ (MirrorEvent::Photos { .. }
                        | MirrorEvent::Unlocked { .. }
                        | MirrorEvent::Libraries),
                    ) => Some(event),
                    Ok(_) => continue,
                    Err(RecvError::Lagged(_)) => None,
                    Err(RecvError::Closed) => return,
                };
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                // A failed read leaves the counts as they were until the next change.
                let _ = PhotoBackup {
                    shared: Arc::clone(&shared),
                }
                .refresh()
                .await;
                if let Some(MirrorEvent::Photos { library }) = &event {
                    shared.tell(PhotoBackupEvent::Links {
                        library: library.clone(),
                    });
                }
                if !matches!(event, Some(MirrorEvent::Libraries)) {
                    shared.tell(PhotoBackupEvent::ToDelete);
                }
            }
        });
        *lock(&self.shared.follow) = Some(task.abort_handle());
    }

    // --- Settings

    /// Turns the backup to a library on or off, kept across restarts. On, every photo is
    /// looked at again at the next pass. Off, what is being sent stops and what waits is
    /// forgotten; what was sent stays linked. Turning it on where the user cannot back
    /// up ([`can_back_up`]) fails.
    pub async fn set_enabled(&self, library: &str, enabled: bool) -> Result<()> {
        let (this, library) = (self.clone(), library.to_owned());
        // Not stopped halfway: the transfers of a library turned off are cancelled.
        let task = self.shared.runtime.spawn(async move {
            {
                let _settings = this.shared.settings.lock().await;
                let found = this.shared.copy.mirror().library(&library).await?;
                if enabled && !found.is_some_and(|library| can_back_up(&library)) {
                    return Err(Error::Forbidden {
                        message: "photos cannot be backed up to this library".to_owned(),
                        path: None,
                    });
                }
                if !enabled {
                    // First what runs stops: nothing new is given for it.
                    for shown in &mut lock(&this.shared.state).shown.libraries {
                        shown.enabled &= shown.library != library;
                    }
                    this.shared.offs.send_modify(|count| *count += 1);
                }
                this.store().set_photo_backup(&library, enabled).await?;
                this.cancel_transfers(|id| !enabled && id.library == library);
            }
            this.refresh().await
        });
        task.await.unwrap_or_else(|error| {
            Err(Error::Cancelled {
                message: error.to_string(),
            })
        })
    }

    /// Reads the libraries, their settings and counts again.
    async fn refresh(&self) -> Result<()> {
        {
            let _settings = self.shared.settings.lock().await;
            let stored = self.store().photo_backups().await?;
            let mut libraries = Vec::new();
            for library in self.shared.copy.libraries().await? {
                if can_back_up(&library) {
                    let on = |b: &PhotoBackupLibrary| b.library == library.id && b.enabled;
                    libraries.push(LibraryBackup {
                        enabled: stored.iter().any(on),
                        locked: false,
                        counts: self.store().photo_counts(&library.id).await?,
                        library: library.id,
                    });
                }
            }
            let gone = {
                let mut state = lock(&self.shared.state);
                state.shown.libraries = libraries;
                (state.transfers.keys()).any(|id| !state.is_on(&id.library))
            };
            // No longer shared, or read only: what is being sent there stops.
            self.shared.offs.send_modify(|count| *count += 1);
            if gone {
                let on: HashSet<String> = (lock(&self.shared.state).shown.libraries.iter())
                    .filter(|library| library.enabled)
                    .map(|library| library.library.clone())
                    .collect();
                let rows = self.cancel_transfers(|id| !on.contains(&id.library));
                self.store().update_photos(rows).await?;
            }
        }
        self.shared.changed();
        Ok(())
    }

    /// The device's photos changed other than by a new one (some edited, imported with
    /// an old date, allowed to the app): the next pass lists them all.
    pub async fn photos_changed(&self) -> Result<()> {
        self.store().ask_photo_scan().await
    }

    /// Takes over what another version of the app knows of the photos it backed up to a
    /// library, before the backup is turned on: those sent stay linked to their media,
    /// those whose media was deleted are not sent again. Those known here stay as they
    /// are, so it can be asked again. Fails when the copy does not have the library (yet).
    pub async fn take_over(&self, library: &str, photos: Vec<KnownPhoto>) -> Result<()> {
        if !self.store().known_photos(library, photos).await? {
            return Err(Error::NotFound {
                message: "the library is not in the copy".to_owned(),
                path: None,
            });
        }
        self.refresh().await?;
        self.shared.tell(PhotoBackupEvent::Links {
            library: library.to_owned(),
        });
        Ok(())
    }

    // --- State

    /// Where the backup stands, at once.
    pub fn state(&self) -> PhotoBackupState {
        let mut shown = {
            let state = lock(&self.shared.state);
            let mut shown = state.shown.clone();
            shown.pass.transferring = state.transfers.len() as u64;
            shown
        };
        for library in &mut shown.libraries {
            library.locked = self.is_locked(&library.library);
        }
        shown
    }

    /// The photos of a library the server refused, the oldest first.
    pub async fn failed(&self, library: &str) -> Result<Vec<BackupPhoto>> {
        let filter = PhotoFilter::State {
            library: Some(library.to_owned()),
            state: PhotoState::Failed,
        };
        self.store().photos(filter).await
    }

    /// Where these photos of the device stand in a library; those the backup does not know
    /// are not there.
    pub async fn photos(&self, library: &str, photos: Vec<String>) -> Result<Vec<BackupPhoto>> {
        let filter = PhotoFilter::Photos {
            library: Some(library.to_owned()),
            ids: photos,
        };
        self.store().photos(filter).await
    }

    /// Sends these photos of a library again at the next pass, refused or waiting for
    /// their next try.
    pub async fn retry(&self, library: &str, photos: Vec<String>) -> Result<()> {
        (self.store())
            .retry_photos(Some(library.to_owned()), Some(photos))
            .await?;
        self.refresh().await
    }

    /// Sends again at the next pass all that was refused or waits for its next try, in
    /// a library or in all.
    pub async fn retry_failed(&self, library: Option<&str>) -> Result<()> {
        (self.store())
            .retry_photos(library.map(str::to_owned), None)
            .await?;
        self.refresh().await
    }

    // --- Links

    /// The photos of this device each of these medias of `library` was sent from.
    pub async fn photos_of(
        &self,
        library: &str,
        medias: Vec<String>,
    ) -> Result<HashMap<String, Vec<String>>> {
        let filter = PhotoFilter::Medias {
            library: library.to_owned(),
            ids: medias,
        };
        let mut found: HashMap<String, Vec<String>> = HashMap::new();
        for row in self.store().photos(filter).await? {
            if let Some(media) = row.media {
                found.entry(media).or_default().push(row.photo.id);
            }
        }
        Ok(found)
    }

    /// The media of `library` each of these photos of the device is backed up as.
    pub async fn medias_of(
        &self,
        library: &str,
        photos: Vec<String>,
    ) -> Result<HashMap<String, String>> {
        let rows = self.done(Some(library.to_owned()), photos).await?;
        Ok((rows.into_iter())
            .filter_map(|row| Some((row.photo.id, row.media?)))
            .collect())
    }

    /// Those of these photos of the device that are backed up, to any library.
    pub async fn backed_up(&self, photos: Vec<String>) -> Result<HashSet<String>> {
        let rows = self.done(None, photos).await?;
        Ok(rows.into_iter().map(|row| row.photo.id).collect())
    }

    async fn done(&self, library: Option<String>, ids: Vec<String>) -> Result<Vec<BackupPhoto>> {
        let mut rows = (self.store())
            .photos(PhotoFilter::Photos { library, ids })
            .await?;
        rows.retain(|row| row.state == PhotoState::Done);
        Ok(rows)
    }

    // --- Deleting on the device

    /// Keeps photos from being sent while the app deletes them from the device, until
    /// [`Self::release`] or [`Self::photos_deleted`]. Not kept across restarts.
    pub fn reserve(&self, photos: &[String]) {
        (lock(&self.shared.state).reserved).extend(photos.iter().cloned());
    }

    /// The user did not delete these photos after all: they are sent again.
    pub fn release(&self, photos: &[String]) {
        let mut state = lock(&self.shared.state);
        for photo in photos {
            state.reserved.remove(photo);
        }
    }

    /// The photos of this device whose media the server deleted, the oldest first: for
    /// the app to delete with the system's own dialog, then answer with
    /// [`Self::photos_deleted`] or [`Self::keep_photos`]. One with another media in the
    /// same library is linked to it instead. The same photo is there once per library.
    /// Those of an encrypted library wait for its passphrase: whether it has another media
    /// of a photo is not known before.
    pub async fn photos_to_delete(&self) -> Result<Vec<PhotoToDelete>> {
        let platform = self.shared.photos.platform();
        let mut list = Vec::new();
        let mut kept = Vec::new();
        for row in self.store().photos(PhotoFilter::ToDelete).await? {
            let mirror = self.shared.copy.mirror();
            let other = mirror.media_of_photo(&row.library, &platform, &row.photo);
            let other = match other.await {
                Err(Error::PassphraseRequired) => continue,
                other => other?,
            };
            match (other, row.media.clone()) {
                (Some(media), _) => {
                    let linked = BackupPhoto {
                        state: PhotoState::Done,
                        media: Some(media),
                        ..row.clone()
                    };
                    kept.push((row, linked));
                }
                (None, Some(media)) => list.push(PhotoToDelete {
                    library: row.library,
                    photo: row.photo,
                    media,
                }),
                (None, None) => {}
            }
        }
        if !kept.is_empty() {
            self.store().update_photos(kept).await?;
            self.refresh().await?;
        }
        Ok(list)
    }

    /// These photos are no longer on the device: forgotten in every library. For those
    /// of [`Self::photos_to_delete`], and any other the app deletes. What the system is
    /// sending of them to another library goes on: its whole body is written.
    pub async fn photos_deleted(&self, photos: Vec<String>) -> Result<()> {
        self.release(&photos);
        self.store().forget_photos(photos).await?;
        self.refresh().await?;
        for library in self.state().libraries {
            self.shared.tell(PhotoBackupEvent::Links {
                library: library.library,
            });
        }
        self.shared.tell(PhotoBackupEvent::ToDelete);
        Ok(())
    }

    /// The user keeps these photos of [`Self::photos_to_delete`] on the device: they are
    /// not asked about again, nor sent again.
    pub async fn keep_photos(&self, photos: Vec<String>) -> Result<()> {
        self.store().keep_photos(photos).await?;
        self.shared.tell(PhotoBackupEvent::ToDelete);
        Ok(())
    }

    // --- Passes

    /// Lists the new photos and sends what is due, to each library turned on. One pass
    /// at a time: a second call waits for the first, then does what is left. Dropping it
    /// stops it, as [`Self::cancel`]. An error is the copy's (closed, its disk full).
    pub async fn run(&self, mode: BackupMode) -> Result<BackupPass> {
        let this = self.clone();
        let mut cancels = self.shared.cancels.subscribe();
        self.on_runtime(async move {
            let _passing = this.shared.passing.lock().await;
            {
                let mut state = lock(&this.shared.state);
                state.shown.pass = BackupPass::default();
                state.shown.current = None;
                state.shown.phase = BackupPhase::Idle;
            }
            let ending = Passing(Arc::clone(&this.shared));
            let stopped = tokio::select! {
                biased;
                _ = cancels.changed() => Some(PassStop::Cancelled),
                stopped = this.pass(mode) => stopped?,
            };
            this.refresh().await?;
            let pass = this.end(stopped);
            drop(ending);
            Ok(pass)
        })
        .await
    }

    /// Stops the pass under way, and those waiting for it: each gives what it did. What
    /// the system transfers goes on.
    pub fn cancel(&self) {
        self.shared.cancels.send_modify(|count| *count += 1);
    }

    /// The result of a pass, once its counts are read.
    fn end(&self, stopped: Option<PassStop>) -> BackupPass {
        let now = now_ms();
        let mut state = lock(&self.shared.state);
        let transferring = state.transfers.len() as u64;
        let shown = &mut state.shown;
        let open = |library: &&LibraryBackup| {
            library.enabled && !shown.pass.locked.contains(&library.library)
        };
        let waiting = || shown.libraries.iter().filter(open);
        let retry = waiting()
            .filter_map(|library| library.counts.next_try)
            .min();
        // One due already was passed over (reserved, in the cloud in the background, no
        // transfer free) or became due during the pass: soon, but not at once, or passes
        // would run in a loop.
        let soon = now.saturating_add(millis(RETRY_FIRST));
        let retry = retry.map(|at| if at > now { at } else { soon });
        let next = match stopped {
            Some(PassStop::Offline) => Some(soon),
            Some(PassStop::Cancelled) if waiting().any(|l| l.counts.waiting > 0) => Some(now),
            _ => retry,
        };
        shown.phase = match stopped {
            Some(PassStop::Cancelled) => BackupPhase::Idle,
            _ if next.is_some() => BackupPhase::Waiting,
            _ => BackupPhase::Completed,
        };
        shown.pass.transferring = transferring;
        shown.pass.stopped = stopped;
        shown.pass.next = next;
        shown.pass.clone()
    }

    /// An encrypted library that can't be written: its passphrase is not set, or it was
    /// restored and is not confirmed yet.
    fn is_locked(&self, library: &str) -> bool {
        let keyring = self.shared.copy.mirror().keyring_state(library);
        keyring.is_some_and(|state| !state.unlocked || state.to_confirm)
    }

    async fn pass(&self, mode: BackupMode) -> Result<Option<PassStop>> {
        self.refresh().await?;
        let mut libraries = self.store().photo_backups().await?;
        libraries.sort_by(|a, b| (a.begun, &a.library).cmp(&(b.begun, &b.library)));
        for library in libraries {
            let id = library.library.as_str();
            if !lock(&self.shared.state).is_on(id) {
                continue;
            }
            let encrypted = self.shared.copy.mirror().is_encrypted(id);
            if self.is_locked(id) || (encrypted && mode == BackupMode::Background) {
                lock(&self.shared.state)
                    .shown
                    .pass
                    .locked
                    .push(id.to_owned());
                continue;
            }
            self.store().begin_photo_backup(id).await?;
            lock(&self.shared.state).shown.library = Some(id.to_owned());
            // Turned off meanwhile, its work stops there and the next library goes.
            let step = tokio::select! {
                biased;
                () = self.turned_off(id) => Step::Next,
                step = self.back_up(&library, mode) => step?,
            };
            match step {
                Step::Next => {}
                // The next pass begins with the libraries after this one.
                Step::Full => break,
                Step::Offline => return Ok(Some(PassStop::Offline)),
                Step::Locked => {
                    lock(&self.shared.state)
                        .shown
                        .pass
                        .locked
                        .push(id.to_owned());
                }
            }
        }
        if mode == BackupMode::Foreground {
            self.wait_transfers(0).await;
        }
        Ok(None)
    }

    /// Ends once the backup of `library` is off.
    async fn turned_off(&self, library: &str) {
        let mut offs = self.shared.offs.subscribe();
        while lock(&self.shared.state).is_on(library) {
            if offs.changed().await.is_err() {
                return;
            }
        }
    }

    async fn back_up(&self, library: &PhotoBackupLibrary, mode: BackupMode) -> Result<Step> {
        self.shared.set_phase(BackupPhase::Scanning);
        let id = library.library.as_str();
        if !self.scan(library).await? {
            lock(&self.shared.state).shown.pass.unlisted = true;
        }
        self.recount(id).await?;
        {
            let shown = &mut lock(&self.shared.state).shown;
            let counts = (shown.libraries.iter())
                .find(|library| library.library == id)
                .map(|library| library.counts)
                .unwrap_or_default();
            shown.pass.total += counts.waiting;
            shown.phase = BackupPhase::Preparing;
        }
        self.shared.changed();
        let mut after = None;
        loop {
            let due = PhotoFilter::Due {
                library: id.to_owned(),
                now: now_ms(),
                after: after.clone(),
                limit: DUE_PAGE,
            };
            let rows = self.store().photos(due).await?;
            if rows.is_empty() {
                return Ok(Step::Next);
            }
            for row in rows {
                after = Some((row.photo.created, row.photo.id.clone()));
                if lock(&self.shared.state).reserved.contains(&row.photo.id) {
                    continue;
                }
                match self.send(row, mode).await? {
                    Step::Next => {}
                    step => return Ok(step),
                }
            }
        }
    }

    /// Lists the photos of the device into the queue of a library, from where the last
    /// pass stopped. False when the device did not give them all.
    async fn scan(&self, library: &PhotoBackupLibrary) -> Result<bool> {
        let mut scan = library.scan.clone();
        if scan.started.is_none() || scan.asked != library.asked {
            begin_scan(&mut scan, library.asked, now_ms());
        }
        let mut seen = HashSet::new();
        let mut restarted = false;
        loop {
            let query = PhotosQuery {
                after: scan.after.clone(),
                since: scan.since,
                limit: SCAN_PAGE,
            };
            let page = match self.shared.photos.photos(query).await {
                Ok(page) => page,
                Err(PhotoError::Cursor) if scan.after.is_some() && !restarted => {
                    restarted = true;
                    seen.clear();
                    scan.after = None;
                    continue;
                }
                Err(_) => return Ok(false),
            };
            let next = page.next.filter(|next| !next.is_empty());
            // A cursor already read would list the same photos forever.
            let stuck = (next.as_ref()).is_some_and(|next| !seen.insert(next.clone()));
            let ended = next.is_none();
            scan.after = next.filter(|_| !stuck);
            if ended {
                end_scan(&mut scan);
            }
            // Turned off meanwhile: nothing is added.
            let added = (self.store())
                .add_photos(&library.library, page.photos, scan.clone())
                .await?;
            if ended || stuck || !added {
                return Ok(!stuck);
            }
        }
    }

    /// Links a photo, or sends it.
    async fn send(&self, row: BackupPhoto, mode: BackupMode) -> Result<Step> {
        if self.shared.native.is_some() {
            let background = mode == BackupMode::Background;
            if background && lock(&self.shared.state).transfers.len() >= TRANSFERS {
                return Ok(Step::Full);
            }
            self.wait_transfers(TRANSFERS - 1).await;
        }
        let platform = self.shared.photos.platform();
        let mirror = self.shared.copy.mirror();
        let there = mirror.media_of_photo(&row.library, &platform, &row.photo);
        match there.await {
            Ok(Some(media)) => {
                self.done_as(row, media, true).await?;
                return Ok(Step::Next);
            }
            Ok(None) => {}
            // Locked since the pass took the library.
            Err(Error::PassphraseRequired) => return Ok(Step::Locked),
            Err(error) => return Err(error),
        }
        lock(&self.shared.state).shown.current = Some(CurrentPhoto {
            library: row.library.clone(),
            photo: row.photo.clone(),
            sent: 0,
            total: None,
        });
        self.shared.set_phase(BackupPhase::Preparing);
        let sender = FileSender::new(
            &self.shared.copy,
            &row.library,
            self.shared.reader.clone(),
            Some(self.shared.runtime.clone()),
        );
        let sender = match sender {
            Ok(sender) => sender,
            Err(error) => return self.not_sent(row, &error).await,
        };
        let background = mode == BackupMode::Background;
        let prepared = (self.shared.photos)
            .prepare(row.photo.id.clone(), background)
            .await;
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(PhotoError::Gone) => {
                self.store().forget_photos(vec![row.photo.id]).await?;
                return Ok(Step::Next);
            }
            // In the cloud: a pass in the foreground gets it, without waiting.
            Err(PhotoError::Unavailable) if background => return Ok(Step::Next),
            Err(PhotoError::Unavailable) => {
                self.failed_as(row, PhotoProblem::Unavailable).await?;
                return Ok(Step::Next);
            }
            Err(_) => {
                self.failed_as(row, PhotoProblem::Unreadable).await?;
                return Ok(Step::Next);
            }
        };
        let _copy = Removed((prepared.temporary).then(|| prepared.file.path.clone()));
        let mut file = prepared.file;
        file.infos.origin = Some(RsLink {
            platform,
            id: row.photo.id.clone(),
            file: Some(row.photo.filename.clone()),
            ..Default::default()
        });
        file.infos.created = file.infos.created.or(Some(row.photo.created));
        if file.name.as_ref().is_none_or(String::is_empty) {
            file.name = Some(row.photo.filename.clone());
        }
        let upload = format!("photo-{}", redseat_crypto::random_iv().map(hex)?);
        let read = sender.read(&file, &upload, MediaForUpdate::default());
        let (info, body) = match read.await {
            Ok(FileRead::New(info, body)) => (info, body),
            Ok(FileRead::There(media)) => {
                self.done_as(row, media.item.id, true).await?;
                return Ok(Step::Next);
            }
            Err(error) => return self.not_sent(row, &error).await,
        };
        self.shared.set_phase(BackupPhase::Sending);
        if let Some(native) = &self.shared.native {
            return match self
                .give(native, &sender.api, row.clone(), &info, body)
                .await
            {
                Ok(()) => Ok(Step::Next),
                Err(error) => self.not_sent(row, &error).await,
            };
        }
        self.send_here(&sender, row, &info, body).await
    }

    /// Sends a file read, in this process.
    async fn send_here(
        &self,
        sender: &FileSender,
        row: BackupPhoto,
        info: &MediaForUpdate,
        body: UploadFile,
    ) -> Result<Step> {
        let weak = Arc::downgrade(&self.shared);
        let id = PhotoId::of(&row);
        let sent = (sender.api).upload_media(info, body, move |sent, total| {
            progressed(&weak, &id, sent, total);
        });
        match sent.await {
            Ok(media) => self.done_as(row, media.id, false).await?,
            // Added by another device since its hash was asked.
            Err(Error::Duplicate { id, .. }) => self.done_as(row, id, true).await?,
            Err(error) => return self.not_sent(row, &error).await,
        }
        Ok(Step::Next)
    }

    /// What an error means for a photo, and for the pass.
    async fn not_sent(&self, row: BackupPhoto, error: &Error) -> Result<Step> {
        let problem = match cause(error) {
            Cause::Locked => return Ok(Step::Locked),
            // The next photos would fail alike, each read for nothing.
            Cause::Problem(PhotoProblem::Server) if !self.is_usable(error).await => {
                return Ok(Step::Offline);
            }
            // The server answers: something about this photo loses the connection. It
            // waits like another failure, so those after it are sent.
            Cause::Problem(problem) => problem,
        };
        self.failed_as(row, problem).await?;
        Ok(Step::Next)
    }

    /// Whether the server still answers this user after `error`: a proxy may answer for
    /// one that is down, and a token refused on a file is not renewed by itself (its
    /// body is gone).
    async fn is_usable(&self, error: &Error) -> bool {
        let Some(api) = self.shared.copy.api() else {
            return false;
        };
        match error.kind() {
            ErrorKind::Unauthorized => api.client().renew_token().await.is_ok(),
            _ => api.ping(Some(PING_TIMEOUT)).await.is_ok(),
        }
    }

    /// The photo is `media`: sent, or `there` already.
    async fn done_as(&self, row: BackupPhoto, media: String, there: bool) -> Result<()> {
        let library = row.library.clone();
        let done = BackupPhoto {
            state: PhotoState::Done,
            media: Some(media),
            run: None,
            next_try: 0,
            problem: None,
            ..row.clone()
        };
        if self.store().update_photos(vec![(row, done)]).await? {
            {
                let pass = &mut lock(&self.shared.state).shown.pass;
                match there {
                    true => pass.already_there += 1,
                    false => pass.sent += 1,
                }
            }
            self.shared.tell(PhotoBackupEvent::Links {
                library: library.clone(),
            });
        }
        self.photo_ended(&library).await
    }

    async fn failed_as(&self, row: BackupPhoto, problem: PhotoProblem) -> Result<()> {
        let library = row.library.clone();
        let refused = problem == PhotoProblem::Refused;
        let attempts = row.attempts.saturating_add(1);
        let failed = BackupPhoto {
            state: match refused {
                true => PhotoState::Failed,
                false => PhotoState::Waiting,
            },
            run: None,
            attempts,
            next_try: match refused {
                true => 0,
                false => now_ms().saturating_add(millis(retry_delay(attempts))),
            },
            problem: Some(problem),
            ..row.clone()
        };
        if self.store().update_photos(vec![(row, failed)]).await? && refused {
            lock(&self.shared.state).shown.pass.failed += 1;
        }
        self.photo_ended(&library).await
    }

    /// A photo ended: the counts are read again and told, as progress is.
    async fn photo_ended(&self, library: &str) -> Result<()> {
        if self.shared.is_time() {
            self.recount(library).await?;
            self.shared.changed();
        }
        Ok(())
    }

    async fn recount(&self, library: &str) -> Result<()> {
        let counts = self.store().photo_counts(library).await?;
        for shown in &mut lock(&self.shared.state).shown.libraries {
            if shown.library == library {
                shown.counts = counts;
            }
        }
        Ok(())
    }
}

/// The bytes of a photo sent: shown when it is the current one.
fn progressed(shared: &Weak<Shared>, id: &PhotoId, sent: u64, total: u64) {
    let Some(shared) = shared.upgrade() else {
        return;
    };
    if let Some(current) = &mut lock(&shared.state).shown.current
        && current.photo.id == id.photo
        && current.library == id.library
    {
        current.sent = sent;
        current.total = Some(total);
    }
    shared.moved();
}

fn hex(bytes: [u8; 16]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Starts a scan: of every photo at first, once a day and when asked; else of those
/// taken since a little before the last one.
fn begin_scan(scan: &mut PhotoScan, asked: i64, now: i64) {
    // A last scan in the future: the clock was changed.
    let recent = (scan.last_full)
        .is_some_and(|last| (0..millis(FULL_SCAN_EVERY)).contains(&now.saturating_sub(last)));
    let since = (scan.last)
        .filter(|_| recent && scan.asked == asked)
        .map(|last| last.saturating_sub(millis(SCAN_OVERLAP)));
    scan.started = Some(now);
    scan.after = None;
    scan.since = since;
    scan.asked = asked;
}

fn end_scan(scan: &mut PhotoScan) {
    scan.last = scan.started.take();
    if scan.since.take().is_none() {
        scan.last_full = scan.last;
    }
    scan.after = None;
}
