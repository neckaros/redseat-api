//! Files already on the device, downloaded by another version of the app, kept offline
//! without downloading them again: [`Downloads::take_over`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use super::{
    Downloads, Kept, OfflineId, OfflineRecord, Stored, Target, file_name, lock, remove_file,
};
use crate::app::catalog::Playable;
use crate::client::now_ms;
use crate::library::decode_iv;
use crate::types::media::Media;

/// A complete file already on the device, of a media of the server.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ExistingFile {
    pub library: String,
    /// The media's id.
    pub media: String,
    /// The media's file name, for its extension.
    pub name: String,
    /// The media's IV, when its library is encrypted. The file must then be as the server
    /// serves it: the encrypted data, without the header of the whole file.
    pub iv: Option<String>,
    /// The movie or episode it is a file of.
    pub target: Playable,
    pub path: PathBuf,
    /// The size it must have, in bytes: the media's.
    pub size: u64,
}

/// What became of a file given to [`Downloads::take_over`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum TakeOver {
    /// It is kept offline now, and no longer where it was.
    Taken,
    /// The media is among the files kept offline already, in whatever state: that one is
    /// left as it is, and so is the file given.
    AlreadyKept,
    /// There is no file at its path.
    Missing,
    /// It has not the size it must have: it is not whole, or not the media's. Left where
    /// it is.
    WrongSize { found: u64 },
    /// It could not be moved or read. Left where it is.
    Failed { error: String },
}

/// The result for one file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TakeOverResult {
    pub library: String,
    pub media: String,
    pub result: TakeOver,
}

impl Downloads {
    /// Keeps offline complete files already on the device, each moved (never copied) to
    /// the folder of the downloads, which must be on the same volume. Gives what became of
    /// each, in the same order: only a whole file is ever recorded, as
    /// [`OfflineState::Available`](super::OfflineState::Available). Give them in the order
    /// they were downloaded.
    ///
    /// Call it again with the same files as often as needed, for example at each start
    /// until none is left: a file taken is `AlreadyKept`, and one moved just before the
    /// app was killed is found where it went. The files were on the device before: the
    /// storage limit refuses none, then counts them.
    pub async fn take_over(&self, files: Vec<ExistingFile>) -> Vec<TakeOverResult> {
        let mut results = Vec::with_capacity(files.len());
        for file in files {
            let (library, media) = (file.library.clone(), file.media.clone());
            let result = self.take_one(file).await;
            results.push(TakeOverResult {
                library,
                media,
                result,
            });
        }
        results
    }

    async fn take_one(&self, file: ExistingFile) -> TakeOver {
        let failed = |error: String| TakeOver::Failed { error };
        let id = OfflineId::new(&file.library, &file.media);
        if let Some(iv) = &file.iv {
            if let Err(error) = decode_iv(iv) {
                return failed(error.to_string());
            }
            // Whole blocks, else it does not decrypt.
            if !file.size.is_multiple_of(16) {
                return failed("an encrypted file's size is a multiple of 16".to_owned());
            }
        }
        let media = Media {
            id: file.media,
            name: file.name,
            ..Default::default()
        };
        let name = file_name(&file.library, &media, file.iv.is_some());
        // Nothing else writes there meanwhile.
        let _writing = self.writer(&name).lock_owned().await;
        let is_kept = || (lock(&self.shared.state).offline.iter()).any(|k| k.record.id() == id);
        if is_kept() {
            return TakeOver::AlreadyKept;
        }
        // On the runtime: the app may await this on its own executor.
        let kept_at = self.files_dir().join(&name);
        let (path, size) = (file.path, file.size);
        let moved = (self.shared.runtime)
            .spawn_blocking(move || move_whole(&path, &kept_at, size))
            .await;
        match moved {
            Ok(Ok(TakeOver::Taken)) => {}
            Ok(Ok(refused)) => return refused,
            Ok(Err(error)) => return failed(format!("cannot move the file: {error}")),
            Err(error) => return failed(format!("cannot move the file: {error}")),
        }
        self.record_whole(OfflineRecord {
            library: id.library,
            media: id.media,
            target: Target::of(&file.target),
            file: name,
            iv: file.iv,
            object: false,
            total: Some(size),
            expected: Some(size),
            transfer_run: None,
            last_run: 0,
            status: Stored::Completed,
            added: now_ms(),
        })
        .await;
        TakeOver::Taken
    }

    /// Records a whole file moved to the folder. Its media asked for while it was moved
    /// ([`Self::keep_offline`]) needs no download any more: this file takes its place, and
    /// what the download began under another name is deleted.
    pub(super) async fn record_whole(&self, mut record: OfflineRecord) {
        let id = record.id();
        let name = record.file.clone();
        let begun = {
            let mut state = lock(&self.shared.state);
            let asked = state.offline.iter().position(|k| k.record.id() == id);
            let whole = |record: OfflineRecord| Kept {
                received: Arc::new(AtomicU64::new(record.total.unwrap_or(0))),
                run: record.last_run,
                record,
                active: None,
                wait_until: None,
            };
            match asked {
                Some(ix) => {
                    let kept = &mut state.offline[ix];
                    if let Some(run) = kept.stop() {
                        self.cancel_transfer(id, run);
                    }
                    record.last_run = kept.record.last_run;
                    let begun = std::mem::replace(kept, whole(record)).record.file;
                    Some(begun).filter(|begun| *begun != name)
                }
                None => {
                    state.offline.push(whole(record));
                    None
                }
            }
        };
        self.save_offline();
        self.changed();
        self.pump();
        if let Some(begun) = begun {
            // Once its writer stopped, as for a removal.
            self.flush_transfers().await;
            let _writing = self.writer(&begun).lock_owned().await;
            let path = self.files_dir().join(&begun);
            let _ = (self.shared.runtime)
                .spawn_blocking(move || remove_file(&path))
                .await;
        }
    }
}

/// Moves the file at `path` to `kept_at` when it has `size` bytes. One that is there
/// already, and no longer at `path`, was moved by a call cut short.
fn move_whole(path: &Path, kept_at: &Path, size: u64) -> std::io::Result<TakeOver> {
    let length = |path: &Path| match std::fs::metadata(path) {
        Ok(found) if found.is_file() => Ok(Some(found.len())),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    let is_whole = |found: u64| found == size && size > 0;
    match length(path)? {
        Some(found) if is_whole(found) => {
            std::fs::rename(path, kept_at)?;
            Ok(TakeOver::Taken)
        }
        Some(found) => Ok(TakeOver::WrongSize { found }),
        None if length(kept_at)?.is_some_and(is_whole) => Ok(TakeOver::Taken),
        None => Ok(TakeOver::Missing),
    }
}
