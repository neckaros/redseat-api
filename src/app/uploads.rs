//! The files the server adds to its libraries as they go (the web app's
//! `LibraryUploadStore` and its Uploads dialog): downloaded from a link or a source
//! the server's plugins found, or sent by a device. Told by the server's
//! `upload_progress` events, which the copy hands over ([`MirrorEvent::Upload`]); the
//! server keeps no list of them, so those started while the app did not listen are
//! not known.
//!
//! This device's own adds go in the same list (native only, [`send`]): files sent
//! ([`Uploads::send_files`]), dropped on a grid or a title's page, and links the server
//! downloads ([`Uploads::add_link`]). A file is read here first: skipped when the
//! library has it (its hash), and in an encrypted library everything the server cannot
//! read (size, duration, thumbnail) is read here and the file encrypted as it is sent.

#[cfg(all(feature = "http", not(target_arch = "wasm32")))]
mod fetch;
#[cfg(not(target_arch = "wasm32"))]
pub mod send;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use tokio::sync::broadcast::error::RecvError;

use crate::app::{ServerCopy, text};
use crate::mirror::MirrorEvent;
use crate::mirror::runtime::{Task, spawn};
use crate::types::library::{LibraryRole, ServerLibraryForRead};
use crate::types::media::UploadProgressMessage;
use crate::types::progress::RsProgressType;

/// How many ended uploads stay listed: past them, the oldest are forgotten (a device
/// sending a thousand photos lists the last ones only).
pub const ENDED_KEPT: usize = 50;

/// What the user may add to a library from this device: whether to offer a drop, an
/// add button, a link field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct AddAccess {
    /// Files sent ([`Uploads::send_files`]): with the write role, not in a virtual
    /// library (it holds links only).
    pub files: bool,
    /// Links the server downloads ([`Uploads::add_link`]): with the write role, not in
    /// an encrypted library (its server cannot write it).
    pub links: bool,
}

/// What the user may add to `library`. A library without roles is the server admin's
/// view, who may do everything.
pub fn add_access(library: &ServerLibraryForRead) -> AddAccess {
    let write = (library.roles.as_ref()).is_none_or(|roles| {
        (roles.iter()).any(|r| matches!(r, LibraryRole::Admin | LibraryRole::Write))
    });
    AddAccess {
        files: write && !library.is_virtual(),
        links: write && !library.is_crypted(),
    }
}

/// Where an upload stands.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum UploadStatus {
    /// Sent from this device, after the files before it.
    Waiting,
    /// Read on this device before it is sent: its hash, and in an encrypted library
    /// its infos and thumbnail.
    Preparing,
    /// The server downloads the file, from a link or a source.
    Downloading,
    /// The file is written to the library: sent by a device, or downloaded.
    Uploading,
    /// The server reads the new media: its infos, its thumbnail.
    Analyzing,
    Added,
    /// The library has it already: the media there.
    Duplicate(String),
    /// Why it failed.
    Failed(String),
    /// Nothing downloaded: its source holds several files and none was chosen
    /// ([`Upload::files`]). A link added here is chosen with
    /// [`Uploads::choose_file`]; a source's add asks on its own screen
    /// ([`crate::app::sources::SourceAction::ChooseFile`]).
    ChooseFile,
}

impl UploadStatus {
    /// Whether it ended, well or not.
    pub fn ended(&self) -> bool {
        matches!(
            self,
            UploadStatus::Added
                | UploadStatus::Duplicate(_)
                | UploadStatus::Failed(_)
                | UploadStatus::ChooseFile
        )
    }

    fn from_server(kind: RsProgressType) -> Self {
        match kind {
            RsProgressType::Download => Self::Downloading,
            RsProgressType::Transfert => Self::Uploading,
            RsProgressType::Analysing => Self::Analyzing,
            RsProgressType::Finished => Self::Added,
            RsProgressType::Duplicate(media) => Self::Duplicate(media),
            RsProgressType::Failed(error) => Self::Failed(error),
            RsProgressType::NeedFileSelection(_) => Self::ChooseFile,
        }
    }
}

/// One file the server adds.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Upload {
    /// The upload's id (a request's, or the one a device gave).
    pub id: String,
    pub library: String,
    /// The file's name, "File" until the server says.
    pub filename: String,
    pub status: UploadStatus,
    /// The media it becomes, given when the server accepted it; once a duplicate, the
    /// media already there. `None` from an older server, or for a device's upload.
    pub media: Option<String>,
    /// Bytes done, when the server says.
    pub current: Option<u64>,
    /// Bytes in all, when the server knows (a download's may be a guess).
    pub total: Option<u64>,
    /// Seconds left, when the server says.
    pub remaining: Option<u64>,
    /// Where it stands, in a few words ([`Self::status_text`]): what an app shows.
    pub status_text: String,
    /// From 0 to 1, when the size is known ([`Self::progress`]).
    pub progress: Option<f64>,
    /// Added from this device ([`Uploads::send_files`], [`Uploads::add_link`]): it can
    /// be canceled while it waits, is read or sent ([`Uploads::cancel`]).
    pub sent_here: bool,
    /// Once [`UploadStatus::ChooseFile`]: the names of the files to choose from.
    pub files: Vec<String>,
}

impl Upload {
    /// An event's upload: its file named as the event says, else `known` (the name an
    /// earlier event gave), else "File".
    pub(crate) fn from_message(message: UploadProgressMessage, known: Option<String>) -> Upload {
        let progress = message.progress;
        let filename = (progress.filename.filter(|name| !name.is_empty()))
            .or(known)
            .unwrap_or_else(|| "File".to_owned());
        let files = match &progress.kind {
            RsProgressType::NeedFileSelection(request) => (request.files.iter().flatten())
                .map(|file| file.name.clone())
                .collect(),
            _ => Vec::new(),
        };
        let status = UploadStatus::from_server(progress.kind);
        // A duplicate names the media already there, whatever the event's media says.
        let media = match &status {
            UploadStatus::Duplicate(there) => Some(there.clone()),
            _ => progress.media,
        };
        let mut upload = Upload {
            id: progress.id,
            library: message.library,
            filename,
            remaining: message.remaining_secondes.filter(|_| !status.ended()),
            status,
            media,
            current: progress.current,
            total: progress.total,
            status_text: String::new(),
            progress: None,
            sent_here: false,
            files,
        };
        upload.update();
        upload
    }

    /// [`Self::progress`] and [`Self::status_text`], from the other fields.
    pub(crate) fn update(&mut self) {
        let upload = self;
        upload.progress = match (upload.current, upload.total) {
            (Some(current), Some(total)) if total > 0 => {
                Some((current as f64 / total as f64).clamp(0.0, 1.0))
            }
            _ => None,
        };
        upload.status_text = upload.line();
    }

    /// From 0 to 1, when the size is known.
    pub fn progress(&self) -> Option<f64> {
        self.progress
    }

    /// Where it stands, in a few words: "Downloading · 12 MB of 40 MB · 0:30 left",
    /// "Uploading · 3.2 MB", "Analyzing…", "Added", "Already in the library",
    /// "Failed: …", and for this device's own "Waiting", "Preparing…".
    pub fn status_text(&self) -> String {
        self.status_text.clone()
    }

    /// [`Self::status_text`], from the other fields.
    fn line(&self) -> String {
        let going = |verb: &str| {
            let mut parts = vec![verb.to_owned()];
            match (self.current, self.total) {
                (Some(current), Some(total)) if total > 0 => parts.push(format!(
                    "{} of {}",
                    text::bytes(current.min(total)),
                    text::bytes(total)
                )),
                (Some(current), _) if current > 0 => parts.push(text::bytes(current)),
                _ => {}
            }
            if let Some(left) = self.remaining.filter(|left| *left > 0) {
                parts.push(format!("{} left", text::duration(left)));
            }
            parts.join(" · ")
        };
        match &self.status {
            UploadStatus::Waiting => "Waiting".to_owned(),
            UploadStatus::Preparing => "Preparing…".to_owned(),
            UploadStatus::Downloading => going("Downloading"),
            UploadStatus::Uploading => going("Uploading"),
            UploadStatus::Analyzing => "Analyzing…".to_owned(),
            UploadStatus::Added => "Added".to_owned(),
            UploadStatus::Duplicate(_) => "Already in the library".to_owned(),
            UploadStatus::Failed(error) if error.is_empty() => "Failed".to_owned(),
            UploadStatus::Failed(error) => format!("Failed: {error}"),
            UploadStatus::ChooseFile => "Choose a file to add".to_owned(),
        }
    }
}

/// The files a server adds to its libraries, in the order they started. Cheap to
/// clone; clones share them. The listener is called on the copy's runtime each time
/// they change; read [`Self::list`] again then.
#[derive(Clone)]
pub struct Uploads {
    shared: Arc<Shared>,
}

struct Shared {
    copy: ServerCopy,
    listener: Arc<dyn Fn() + Send + Sync>,
    list: Mutex<Vec<Upload>>,
    follow: Mutex<Option<Task>>,
    #[cfg(not(target_arch = "wasm32"))]
    sending: send::Sending,
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.follow).take() {
            task.abort();
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.sending.abort_all();
    }
}

impl Uploads {
    /// Follows the uploads of `copy`'s server, as its events tell them. `listener` is
    /// called on the copy's runtime.
    pub fn open(copy: ServerCopy, listener: impl Fn() + Send + Sync + 'static) -> Uploads {
        let uploads = Uploads {
            shared: Arc::new(Shared {
                copy,
                listener: Arc::new(listener),
                list: Mutex::default(),
                follow: Mutex::default(),
                #[cfg(not(target_arch = "wasm32"))]
                sending: send::Sending::default(),
            }),
        };
        uploads.follow();
        uploads
    }

    /// Every upload, in the order they started.
    pub fn list(&self) -> Vec<Upload> {
        lock(&self.shared.list).clone()
    }

    /// The uploads not ended.
    pub fn active(&self) -> usize {
        (lock(&self.shared.list).iter())
            .filter(|u| !u.status.ended())
            .count()
    }

    /// The progress of those under way whose size is known, on average, from 0 to 1:
    /// `None` when none is.
    pub fn progress(&self) -> Option<f64> {
        progress(&lock(&self.shared.list))
    }

    /// Takes an upload out of the list. The server goes on with one under way: it
    /// comes back with its next event.
    pub fn remove(&self, id: &str) {
        let mut list = lock(&self.shared.list);
        list.retain(|u| u.id != id);
        #[cfg(not(target_arch = "wasm32"))]
        self.shared.sending.forget_links(&list);
        drop(list);
        self.shared.tell();
    }

    /// Takes every ended upload out of the list (the web app's "clear").
    pub fn clear_ended(&self) {
        let mut list = lock(&self.shared.list);
        list.retain(|u| !u.status.ended());
        #[cfg(not(target_arch = "wasm32"))]
        self.shared.sending.forget_links(&list);
        drop(list);
        self.shared.tell();
    }

    /// Applies the copy's upload events.
    fn follow(&self) {
        let mut events = self.shared.copy.mirror().subscribe();
        let weak: Weak<Shared> = Arc::downgrade(&self.shared);
        let future = async move {
            loop {
                let event = events.recv().await;
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                match event {
                    Ok(MirrorEvent::Upload(message)) => {
                        #[cfg(not(target_arch = "wasm32"))]
                        let link = shared.sending.heard(&message);
                        #[cfg(target_arch = "wasm32")]
                        let link = Some(false);
                        if let Some(link) = link {
                            put(&mut lock(&shared.list), *message, link);
                            shared.tell();
                        }
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                }
            }
        };
        let task = spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
        *lock(&self.shared.follow) = Some(task);
    }
}

/// The average progress of the uploads under way whose size is known.
pub fn progress(list: &[Upload]) -> Option<f64> {
    let known: Vec<f64> = (list.iter())
        .filter(|u| !u.status.ended())
        .filter_map(Upload::progress)
        .collect();
    (!known.is_empty()).then(|| known.iter().sum::<f64>() / known.len() as f64)
}

/// Lists an event's upload, or moves on the one known; past [`ENDED_KEPT`] ended
/// ones, forgets the oldest. The media known stays when the event names none (an older
/// server's).
///
/// One added from this device keeps its flag. Once ended it stays as it is, but for a
/// duplicate the server found after its send was answered: a late event of the
/// server's own write does not take it back. A file sent (not a `link`) keeps its own
/// name: the server's is the one sent, encrypted in an encrypted library.
fn put(list: &mut Vec<Upload>, message: UploadProgressMessage, link: bool) {
    let known = list.iter().position(|u| u.id == message.progress.id);
    let mut upload = Upload::from_message(message, known.map(|at| list[at].filename.clone()));
    match known {
        Some(at) => {
            let before = &mut list[at];
            if before.sent_here && before.status.ended() {
                if before.status == UploadStatus::Added
                    && let UploadStatus::Duplicate(there) = &upload.status
                {
                    before.media = Some(there.clone());
                    before.status = upload.status;
                    before.update();
                }
                return;
            }
            if before.sent_here && !link {
                upload.filename = before.filename.clone();
            }
            upload.sent_here = before.sent_here;
            upload.media = upload.media.or_else(|| before.media.clone());
            upload.update();
            *before = upload;
        }
        None => list.push(upload),
    }
    forget_ended(list);
}

/// Past [`ENDED_KEPT`] ended uploads, forgets the oldest.
fn forget_ended(list: &mut Vec<Upload>) {
    let ended = list.iter().filter(|u| u.status.ended()).count();
    let mut forget = ended.saturating_sub(ENDED_KEPT);
    list.retain(|u| {
        let gone = forget > 0 && u.status.ended();
        forget -= usize::from(gone);
        !gone
    });
}

impl Shared {
    /// Tells the listener on the copy's runtime, never inside the app's own call.
    fn tell(&self) {
        let listener = Arc::clone(&self.listener);
        spawn(
            self.copy.runtime().as_ref(),
            Box::pin(async move { listener() }),
        );
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::progress::RsProgress;

    fn message(id: &str, kind: RsProgressType, current: u64, total: u64) -> UploadProgressMessage {
        UploadProgressMessage {
            library: "lib".into(),
            progress: RsProgress {
                id: id.into(),
                total: Some(total),
                current: Some(current),
                filename: None,
                kind,
                media: None,
            },
            remaining_secondes: Some(30),
        }
    }

    #[test]
    fn says_where_an_upload_stands() {
        let mut list = Vec::new();
        let mut first = message(
            "a",
            RsProgressType::Download,
            2 * 1024 * 1024,
            8 * 1024 * 1024,
        );
        first.progress.filename = Some("movie.mkv".into());
        put(&mut list, first, false);
        assert_eq!(list[0].filename, "movie.mkv");
        assert_eq!(list[0].progress(), Some(0.25));
        assert_eq!(
            list[0].status_text(),
            "Downloading · 2 MB of 8 MB · 0:30 left"
        );
        // The same as fields, for an app built with UniFFI.
        assert_eq!(list[0].progress, Some(0.25));
        assert_eq!(
            list[0].status_text,
            "Downloading · 2 MB of 8 MB · 0:30 left"
        );

        // A later event without a name keeps the one known.
        put(
            &mut list,
            message("a", RsProgressType::Analysing, 8, 8),
            false,
        );
        assert_eq!(list[0].filename, "movie.mkv");
        assert_eq!(list[0].status_text(), "Analyzing…");

        put(
            &mut list,
            message("a", RsProgressType::Duplicate("m1".into()), 8, 8),
            false,
        );
        assert_eq!(list[0].status, UploadStatus::Duplicate("m1".into()));
        assert_eq!(list[0].remaining, None);
        assert_eq!(list[0].status_text(), "Already in the library");

        let failed = RsProgressType::Failed("Not found".into());
        put(&mut list, message("b", failed, 1, 1), false);
        assert_eq!(list[1].filename, "File");
        assert_eq!(list[1].status_text(), "Failed: Not found");
        assert_eq!(list[1].status_text, "Failed: Not found");
        assert_eq!(progress(&list), None);
    }

    #[test]
    fn keeps_the_last_ended_ones() {
        let mut list = Vec::new();
        put(
            &mut list,
            message("going", RsProgressType::Transfert, 1, 4),
            false,
        );
        for n in 0..ENDED_KEPT + 3 {
            put(
                &mut list,
                message(&n.to_string(), RsProgressType::Finished, 1, 1),
                false,
            );
        }
        assert_eq!(list.len(), ENDED_KEPT + 1);
        assert_eq!(list[0].id, "going");
        assert_eq!(list[1].id, "3");
        assert_eq!(progress(&list), Some(0.25));
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod live {
    use std::sync::Arc;

    use serde_json::json;

    use super::{UploadStatus, Uploads};
    use crate::Error;
    use crate::app::ServerCopy;
    use crate::mirror::MirrorOptions;
    use crate::mirror::tests::{FakeServer, TempDir, sample_library, server_api, until};

    #[tokio::test]
    async fn follows_the_server_events() {
        let dir = TempDir::new();
        let fake = FakeServer::new(vec![sample_library("lib")]);
        let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
            .await
            .unwrap();
        let server = Arc::clone(&fake);
        copy.connect(async move { Ok::<_, Error>(server_api(server)) });
        until("connected", async || fake.has_event_stream()).await;
        let uploads = Uploads::open(copy.clone(), || {});

        let event = |kind: serde_json::Value, current: u64| {
            json!({"library": "lib", "remainingSecondes": 10, "progress": {
                "id": "up", "total": 100, "current": current, "filename": "song.mp3",
                "type": kind
            }})
        };
        fake.send_event(
            "upload_progress",
            "uploadProgress",
            event(json!("download"), 40),
        );
        until("listed", async || uploads.list().len() == 1).await;
        assert_eq!(uploads.list()[0].status, UploadStatus::Downloading);
        assert_eq!(uploads.active(), 1);
        assert_eq!(uploads.progress(), Some(0.4));

        fake.send_event(
            "upload_progress",
            "uploadProgress",
            event(json!({"failed": "Too big"}), 100),
        );
        until("failed", async || uploads.active() == 0).await;
        assert_eq!(
            uploads.list()[0].status,
            UploadStatus::Failed("Too big".into())
        );

        uploads.clear_ended();
        assert!(uploads.list().is_empty());
    }
}
