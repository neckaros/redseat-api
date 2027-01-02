//! Photos sent by the system instead of this process ([`PhotoBackup::open_native`]), so
//! a send goes on while the app is suspended or closed: iOS background `URLSession`,
//! Android's equivalents.
//!
//! The system sends a file as the body of a request, so a photo is written first with
//! all that goes around it, encrypted for an encrypted library, in a file of the
//! backup's folder named by its run. The app starts what [`TransferEvent::Start`] gives,
//! reports [`PhotoBackup::transferred`] and [`PhotoBackup::transfer_ended`], and tells at
//! launch what still runs ([`PhotoBackup::reconcile_transfers`]). The run is stored
//! before the job is given, and a run is never used twice: the end of one replaced,
//! cancelled or already counted is ignored. The server token goes with the job, never to
//! the disk.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::StreamExt as _;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::mpsc;

use super::{
    BackupPhoto, DevicePhotos, OnPhotoBackup, PhotoBackup, PhotoId, PhotoProblem, PhotoState,
    RETRY_FIRST, Removed, Step, VideoReader, lock, millis, progressed,
};
use crate::app::ServerCopy;
use crate::client::{AuthorizedUrl, now_ms};
use crate::error::{Error, Result};
use crate::library::{LibraryApi, UploadFile};
use crate::mirror::photos::{MediaOrigin, PhotoFilter, media_of};
use crate::record;
use crate::transport::StreamBody;
use crate::types::media::{Media, MediaForUpdate};

/// How many transfers the system is given at once.
pub const TRANSFERS: usize = 4;

/// The end of a body file's name, after its run.
const BODY: &str = ".body";

/// A photo ready for the system to send: a `POST` of `body` to `target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferJob {
    pub id: PhotoId,
    /// Identifies this attempt: given back to [`PhotoBackup::transferred`] and
    /// [`PhotoBackup::transfer_ended`].
    pub run: u64,
    /// Where to send it, with the server token: not to be written to disk.
    pub target: AuthorizedUrl,
    /// The type of the body, with its boundary.
    pub content_type: String,
    /// The file that is the whole body of the request. The backup removes it.
    pub body: PathBuf,
    /// Its length in bytes.
    pub length: u64,
}

impl TransferJob {
    /// The headers to send: the authorization and the content type. The system adds the
    /// length.
    pub fn headers(&self) -> Vec<(String, String)> {
        vec![
            ("Authorization".to_owned(), self.target.authorization()),
            ("Content-Type".to_owned(), self.content_type.clone()),
        ]
    }
}

/// What the app does with the system's transfers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferEvent {
    /// Start it.
    Start(TransferJob),
    /// Stop it: nothing is to report.
    Cancel { id: PhotoId, run: u64 },
}

/// What the app gives to run the transfers. Called in order, on the runtime's threads.
pub trait OnTransfer: Fn(TransferEvent) + Send + Sync + 'static {}
impl<F: Fn(TransferEvent) + Send + Sync + 'static> OnTransfer for F {}

/// How a transfer ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum TransferEnd {
    /// The server answered, whatever it said.
    Answered { status: u16, body: Vec<u8> },
    /// No answer: the network was lost, or the system stopped it.
    Lost,
}

/// Where the bodies are written, and who runs the transfers.
pub(super) struct Native {
    dir: PathBuf,
    jobs: mpsc::UnboundedSender<TransferEvent>,
}

impl Native {
    fn body(&self, run: u64) -> PathBuf {
        self.dir.join(format!("{run}{BODY}"))
    }

    fn tell(&self, event: TransferEvent) {
        let _ = self.jobs.send(event);
    }

    /// Stops a transfer, unless it ended, and removes its body.
    fn cancel(&self, id: PhotoId, transfer: &Transfer) {
        let run = transfer.run;
        if !transfer.ended {
            self.tell(TransferEvent::Cancel { id, run });
        }
        drop(Removed(Some(self.body(run))));
    }
}

/// A photo the system sends.
pub(super) struct Transfer {
    run: u64,
    row: BackupPhoto,
    /// `None` for one given before the app started.
    job: Option<TransferJob>,
    /// The id its media was sent with, in a library with a keyring.
    media: Option<String>,
    /// The app reported its end: here until what came of it is stored.
    ended: bool,
}

impl PhotoBackup {
    /// Like [`Self::open`], the files sent by the system: `on_transfer` is given each,
    /// its body written in `dir` (the backup's own folder, one per server).
    ///
    /// Then, at each launch, report the ends the system kept for the app, before the copy
    /// connects ([`ServerCopy::connect`]): else a media deleted since would be linked
    /// after the server told its deletion. And call [`Self::reconcile_transfers`] once
    /// with what the system still runs: until then the transfers of before count as
    /// running. A pass in the foreground waits for its
    /// transfers; one in the background gives [`TRANSFERS`] and ends: run another when
    /// one ended.
    pub async fn open_native(
        copy: ServerCopy,
        dir: PathBuf,
        photos: Arc<dyn DevicePhotos>,
        reader: Option<Arc<dyn VideoReader>>,
        listener: impl OnPhotoBackup,
        on_transfer: impl OnTransfer,
    ) -> Result<PhotoBackup> {
        let dir = std::path::absolute(&dir).unwrap_or(dir);
        (tokio::fs::create_dir_all(&dir).await).map_err(storage)?;
        let (jobs, mut given) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(event) = given.recv().await {
                on_transfer(event);
            }
        });
        let native = Some(Native { dir, jobs });
        Self::open_inner(copy, photos, reader, listener, native).await
    }

    /// Takes the transfers of before the app started, and removes the bodies of no
    /// transfer. Without native transfers, what the system was sending is sent again.
    pub(super) async fn restore_transfers(&self) -> Result<()> {
        let filter = PhotoFilter::State {
            library: None,
            state: PhotoState::Sending,
        };
        let sending = self.store().photos(filter).await?;
        let Some(native) = &self.shared.native else {
            if !sending.is_empty() {
                self.store()
                    .update_photos(sending.into_iter().map(due_again).collect())
                    .await?;
            }
            return Ok(());
        };
        let mut runs = HashSet::new();
        {
            let mut state = lock(&self.shared.state);
            for row in sending {
                let run = row.run.unwrap_or(0);
                runs.insert(run);
                state.last_run = state.last_run.max(run);
                let transfer = Transfer {
                    run,
                    row: row.clone(),
                    job: None,
                    media: None,
                    ended: false,
                };
                state.transfers.insert(PhotoId::of(&row), transfer);
            }
        }
        let mut files = (tokio::fs::read_dir(&native.dir).await).map_err(storage)?;
        while let Some(file) = files.next_entry().await.map_err(storage)? {
            let name = file.file_name().to_string_lossy().into_owned();
            // Only what this wrote.
            if let Some(run) = (name.strip_suffix(BODY)).and_then(|run| run.parse::<u64>().ok())
                && !runs.contains(&run)
            {
                let _ = tokio::fs::remove_file(file.path()).await;
            }
        }
        Ok(())
    }

    /// Writes the body of a photo and gives it to the app.
    pub(super) async fn give(
        &self,
        native: &Native,
        api: &LibraryApi,
        row: BackupPhoto,
        info: &MediaForUpdate,
        file: UploadFile,
    ) -> Result<()> {
        let run = {
            let mut state = lock(&self.shared.state);
            // Never one of before, even if its row was forgotten since.
            let now = u64::try_from(now_ms()).unwrap_or(0);
            state.last_run = now.max(state.last_run + 1);
            state.last_run
        };
        let id = PhotoId::of(&row);
        let media = info.id.clone();
        let body = api.upload_body(info, file, |_, _| {})?;
        let (content_type, length) = (body.content_type.clone(), body.length);
        let path = native.body(run);
        let written = Removed(Some(path.clone()));
        write_body(&path, body).await?;
        let target = (api.client())
            .authorized_url(&api.uploads_path(), &[])
            .await?;
        let job = TransferJob {
            id: id.clone(),
            run,
            target,
            content_type,
            body: path,
            length,
        };
        let sending = BackupPhoto {
            state: PhotoState::Sending,
            run: Some(run),
            ..row.clone()
        };
        // Whole even if the pass stops now: a run stored is a job given.
        let this = self.clone();
        let task = self.shared.runtime.spawn(async move {
            // The library is not turned off, or on again, in the middle.
            let _settings = this.shared.settings.lock().await;
            let Some(native) = &this.shared.native else {
                return Ok(());
            };
            // Off, no longer shared, or the photo forgotten: nothing is to send.
            if !lock(&this.shared.state).is_on(&id.library)
                || !(this.store().update_photos(vec![(row, sending.clone())])).await?
            {
                return Ok(());
            }
            let transfer = Transfer {
                run,
                row: sending,
                job: Some(job.clone()),
                media,
                ended: false,
            };
            let mut state = lock(&this.shared.state);
            // One of another photo the device gave this id since: nobody waits for it.
            if let Some(old) = state.transfers.insert(id.clone(), transfer) {
                native.cancel(id, &old);
            }
            written.keep();
            // Under the lock: never after its own cancel.
            native.tell(TransferEvent::Start(job));
            Ok(())
        });
        task.await.unwrap_or_else(|error| {
            Err(Error::Cancelled {
                message: error.to_string(),
            })
        })
    }

    /// Waits until the system makes `most` transfers at most.
    pub(super) async fn wait_transfers(&self, most: usize) {
        loop {
            let mut freed = std::pin::pin!(self.shared.freed.notified());
            freed.as_mut().enable();
            if lock(&self.shared.state).transfers.len() <= most {
                return;
            }
            freed.await;
        }
    }

    /// Cancels the transfers `which` says, and removes their bodies. Gives their photos,
    /// to send again, for [`crate::mirror::MirrorStore::update_photos`].
    pub(super) fn cancel_transfers(
        &self,
        which: impl Fn(&PhotoId) -> bool,
    ) -> Vec<(BackupPhoto, BackupPhoto)> {
        let Some(native) = &self.shared.native else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        let mut state = lock(&self.shared.state);
        let ids: Vec<PhotoId> = (state.transfers.keys())
            .filter(|id| which(id))
            .cloned()
            .collect();
        for id in ids {
            if let Some(transfer) = state.transfers.remove(&id) {
                native.cancel(id, &transfer);
                rows.push(due_again(transfer.row));
            }
        }
        drop(state);
        self.shared.freed.notify_waiters();
        rows
    }

    /// The jobs given since the app started and not ended.
    pub fn pending_transfers(&self) -> Vec<TransferJob> {
        (lock(&self.shared.state).transfers.values())
            .filter(|transfer| !transfer.ended)
            .filter_map(|transfer| transfer.job.clone())
            .collect()
    }

    /// Tells what the system still runs, once after [`Self::open_native`]: a transfer of
    /// before the app started that it no longer does is sent again at the next pass, one
    /// it does that is not known here is cancelled.
    pub async fn reconcile_transfers(&self, running: &[(PhotoId, u64)]) -> Result<()> {
        let Some(native) = &self.shared.native else {
            return Ok(());
        };
        let mut lost = Vec::new();
        {
            let mut state = lock(&self.shared.state);
            for (id, run) in running {
                state.last_run = state.last_run.max(*run);
                if (state.transfers.get(id)).is_none_or(|transfer| transfer.run != *run) {
                    native.tell(TransferEvent::Cancel {
                        id: id.clone(),
                        run: *run,
                    });
                }
            }
            state.transfers.retain(|id, transfer| {
                let kept = transfer.ended
                    || transfer.job.is_some()
                    || (running.iter()).any(|(r, run)| r == id && *run == transfer.run);
                if !kept {
                    lost.push(transfer.row.clone());
                }
                kept
            });
        }
        self.shared.freed.notify_waiters();
        if !lost.is_empty() {
            for row in &lost {
                drop(Removed(Some(native.body(row.run.unwrap_or(0)))));
            }
            self.store()
                .update_photos(lost.into_iter().map(due_again).collect())
                .await?;
        }
        self.refresh().await
    }

    /// Reports the progress of a transfer, in bytes of its body. Ignored when `id` is
    /// not running `run`.
    pub fn transferred(&self, id: &PhotoId, run: u64, sent: u64, total: u64) {
        let running = (lock(&self.shared.state).transfers.get(id)).is_some_and(|t| t.run == run);
        if running {
            progressed(&Arc::downgrade(&self.shared), id, sent, total);
        }
    }

    /// Reports the end of a transfer. Ignored when `id` is not running `run`: cancelled,
    /// or counted already. Once this returns, what came of it is stored.
    pub async fn transfer_ended(&self, id: &PhotoId, run: u64, end: TransferEnd) -> Result<()> {
        let Some(native) = &self.shared.native else {
            return Ok(());
        };
        let body = native.body(run);
        let (row, sent) = {
            let mut state = lock(&self.shared.state);
            // Kept until its row is stored: a pass waits for that, not for the answer.
            let transfer = state.transfers.get_mut(id);
            let Some(transfer) = transfer.filter(|t| t.run == run && !t.ended) else {
                return Ok(());
            };
            transfer.ended = true;
            let (row, sent) = (transfer.row.clone(), transfer.media.clone());
            // No longer the one shown as sent.
            state
                .shown
                .current
                .take_if(|current| current.photo.id == id.photo && current.library == id.library);
            (row, sent)
        };
        let (this, id) = (self.clone(), id.clone());
        // Whole even if the caller stops waiting.
        let task = self.shared.runtime.spawn(async move {
            drop(Removed(Some(body)));
            let stored = this.answered(row, sent, end).await;
            {
                let transfers = &mut lock(&this.shared.state).transfers;
                if transfers.get(&id).is_some_and(|t| t.run == run) {
                    transfers.remove(&id);
                }
            }
            this.shared.freed.notify_waiters();
            stored?;
            this.refresh().await
        });
        task.await.unwrap_or_else(|error| {
            Err(Error::Cancelled {
                message: error.to_string(),
            })
        })
    }

    /// Whether the media a server with a keyring answers to a photo is the photo's: the one
    /// `sent`, when it is still known, or one whose record says that it was sent from it.
    /// `None` when that can't be read, the library being locked.
    fn is_of_photo(&self, row: &BackupPhoto, sent: Option<&str>, media: &Media) -> Option<bool> {
        if sent == Some(media.id.as_str()) {
            return Some(true);
        }
        let keys = self.shared.copy.mirror().keys(&row.library)?;
        let record = (media.record.as_deref())
            .and_then(|record| record::open(&keys, &media.id, record).ok());
        let origin = (record.as_ref().and_then(record::origin))
            .filter(|origin| origin.id == row.photo.id)
            .map(|origin| MediaOrigin::of(media.id.clone(), &origin));
        let platform = self.shared.photos.platform();
        Some(media_of(origin.as_slice(), &platform, &row.photo).is_some())
    }

    /// Stores what came of a transfer, `sent` as the media of this id.
    async fn answered(
        &self,
        row: BackupPhoto,
        sent: Option<String>,
        end: TransferEnd,
    ) -> Result<()> {
        // With a keyring, only the record of a media says that it has this photo.
        let keyring = (self.shared.copy.mirror().keyring_state(&row.library))
            .is_some_and(|state| state.created);
        let error = match end {
            TransferEnd::Answered { status, body } if (200..300).contains(&status) && keyring => {
                let media = serde_json::from_slice::<Media>(&body).ok();
                let ours = media
                    .as_ref()
                    .map(|media| self.is_of_photo(&row, sent.as_deref(), media));
                return match (media, ours) {
                    (Some(media), Some(Some(true))) => self.done_as(row, media.id, false).await,
                    // Once unlocked, the next pass finds it, if it is there.
                    (_, Some(None)) => {
                        self.store().update_photos(vec![due_again(row)]).await?;
                        Ok(())
                    }
                    // The next try asks for the file's hash, and checks it.
                    _ => self.failed_as(row, PhotoProblem::Server).await,
                };
            }
            TransferEnd::Answered { status, body } if (200..300).contains(&status) => {
                #[derive(serde::Deserialize)]
                struct Added {
                    id: String,
                }
                return match serde_json::from_slice::<Added>(&body) {
                    Ok(media) if !media.id.is_empty() => self.done_as(row, media.id, false).await,
                    // The media may be there: the next try finds it.
                    _ => self.failed_as(row, PhotoProblem::Server).await,
                };
            }
            TransferEnd::Answered { status, body } => Error::from_status(status, None, &body),
            TransferEnd::Lost => Error::Network {
                message: "the transfer was lost".to_owned(),
                path: None,
            },
        };
        if let Error::Duplicate { id, .. } = error {
            // As above.
            return match keyring {
                true => self.failed_as(row, PhotoProblem::Server).await,
                false => self.done_as(row, id, true).await,
            };
        }
        if !matches!(self.not_sent(row.clone(), &error).await?, Step::Next) {
            // Not its fault: not counted, but not at once either.
            let (read, due) = due_again(row);
            let later = BackupPhoto {
                next_try: now_ms().saturating_add(millis(RETRY_FIRST)),
                ..due
            };
            self.store().update_photos(vec![(read, later)]).await?;
        }
        Ok(())
    }
}

/// A photo the system no longer sends, as it was and to send again.
fn due_again(row: BackupPhoto) -> (BackupPhoto, BackupPhoto) {
    let due = BackupPhoto {
        state: PhotoState::Waiting,
        run: None,
        next_try: 0,
        ..row.clone()
    };
    (row, due)
}

/// Writes a body as it is read: never whole in memory.
async fn write_body(path: &Path, mut body: StreamBody) -> Result<()> {
    let mut file = tokio::fs::File::create(path).await.map_err(storage)?;
    while let Some(chunk) = body.chunks.next().await {
        file.write_all(&chunk?).await.map_err(storage)?;
    }
    file.flush().await.map_err(storage)
}

fn storage(error: std::io::Error) -> Error {
    Error::storage(format!("photo backup: {error}"))
}
