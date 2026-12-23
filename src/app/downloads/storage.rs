//! What the user set for the files kept offline ([`DownloadSettings`]), and the space
//! they take ([`DownloadStorage`]).

use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};

use super::{Downloads, Kept, State, Stored, lock, write_json};
use crate::app::text;
use crate::error::{Error, Result};

/// What the user set for the files kept offline, kept beside them (`settings.json`). It is
/// for the downloads of one server, as [`Downloads`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase", default)]
pub struct DownloadSettings {
    /// Bytes the files kept offline may take; `None`, as at first, for no limit.
    ///
    /// A new file must fit beside those on disk and what the ones under way still need.
    /// Lowered under that, nothing is deleted nor stopped: new files are refused until
    /// there is room. The room left on the disk itself is the app's to check.
    pub storage_limit: Option<u64>,
    /// Not over mobile data, as at first. It goes to the app's native downloader with each
    /// transfer ([`TransferJob::wifi_only`](super::TransferJob::wifi_only)). Files
    /// downloaded in-process do not read it, since nothing here knows the network: an app
    /// that does pauses them.
    pub wifi_only: bool,
}

impl Default for DownloadSettings {
    fn default() -> Self {
        DownloadSettings {
            storage_limit: None,
            wifi_only: true,
        }
    }
}

/// The space the files kept offline take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct DownloadStorage {
    /// Bytes on disk.
    pub used: u64,
    /// Bytes the files in line, downloading or paused still need. One of unknown size
    /// counts once the server gives it.
    pub reserved: u64,
    /// [`DownloadSettings::storage_limit`].
    pub limit: Option<u64>,
}

impl DownloadStorage {
    /// Bytes left under the limit, 0 past it; `None` without one.
    pub fn left(&self) -> Option<u64> {
        let taken = self.used.saturating_add(self.reserved);
        self.limit.map(|limit| limit.saturating_sub(taken))
    }
}

impl Kept {
    /// Bytes on disk.
    pub(super) fn on_disk(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    /// The whole file's size, as far as it is known.
    pub(super) fn size(&self) -> Option<u64> {
        self.record.total.or(self.record.expected)
    }

    /// Whether it stopped before its end: it counts for what is on disk, and needs room
    /// again to go on.
    pub(super) fn stopped_short(&self) -> bool {
        matches!(self.record.status, Stored::Failed(_) | Stored::Missing)
    }
}

impl State {
    /// `concealed`: the libraries whose files do not count.
    pub(super) fn storage(&self, concealed: &[String]) -> DownloadStorage {
        let mut storage = DownloadStorage {
            limit: self.settings.storage_limit,
            ..Default::default()
        };
        for kept in &self.offline {
            if concealed.contains(&kept.record.library) {
                continue;
            }
            storage.used += kept.on_disk();
            if matches!(kept.record.status, Stored::Queued | Stored::Paused) {
                let size = kept.size().unwrap_or(0);
                storage.reserved += size.saturating_sub(kept.on_disk());
            }
        }
        storage
    }

    /// Whether a file of `size` bytes, `on_disk` of them there already, fits under the
    /// limit. Checked and added under one lock, so two files never take the same room.
    pub(super) fn check_room(&self, size: Option<u64>, on_disk: u64) -> Result<()> {
        let storage = self.storage(&[]);
        let (Some(limit), Some(left)) = (storage.limit, storage.left()) else {
            return Ok(());
        };
        let size = size.filter(|size| *size > 0);
        let needed = size.map(|size| size.saturating_sub(on_disk));
        let message = match needed {
            Some(needed) if needed <= left => return Ok(()),
            Some(_) => format!(
                "This download would pass your storage limit of {}.",
                text::bytes(limit)
            ),
            None => "The size of this file is unknown, so it cannot be kept within your \
                     storage limit."
                .to_owned(),
        };
        Err(Error::StorageLimit {
            needed,
            left,
            message,
        })
    }
}

impl Downloads {
    /// What the user set.
    pub fn settings(&self) -> DownloadSettings {
        lock(&self.shared.state).settings
    }

    /// Keeps what the user set. The storage limit is for the files asked from now on.
    /// Changed, `wifi_only` is for every file not complete: those the native downloader
    /// has are cancelled and given again, going on from the bytes on disk.
    pub fn set_settings(&self, settings: DownloadSettings) {
        {
            let mut state = lock(&self.shared.state);
            if state.settings == settings {
                return;
            }
            let given_again =
                self.shared.transfers.is_some() && state.settings.wifi_only != settings.wifi_only;
            state.settings = settings;
            for kept in state.offline.iter_mut().filter(|_| given_again) {
                if let Some(run) = kept.stop() {
                    self.cancel_transfer(kept.record.id(), run);
                }
            }
        }
        {
            // The state read under the lock, so the last file written is the last set.
            let _saving = lock(&self.shared.saving);
            let settings = self.settings();
            write_json(&self.shared.dir.join("settings.json"), &settings);
        }
        self.save_offline();
        self.changed();
        self.pump();
    }

    /// The space the files kept offline take, and what is left under the limit.
    pub fn storage(&self) -> DownloadStorage {
        lock(&self.shared.state).storage(&[])
    }

    /// [`Self::storage`] without the files of the `concealed` libraries, for an app that
    /// hides some until the user unlocks them: what to show then. The limit still counts
    /// every file, so [`DownloadStorage::left`] is more here than what a new file gets:
    /// read that from [`Self::storage`].
    pub fn storage_without(&self, concealed: &[String]) -> DownloadStorage {
        lock(&self.shared.state).storage(concealed)
    }
}
