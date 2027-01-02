//! What the copy keeps of the backup of a device's photos: which libraries they are
//! backed up to, and one row per library and photo, the queue of what is to send and
//! the link of what was sent to its media. The backup itself is
//! [`app::photo_backup`](crate::app::photo_backup) (feature `app`).
//!
//! A photo's id is the device's own: only these rows say that a media is of a photo of
//! this device. The `origin` of a media does not: another device may have the same ids.

use serde::{Deserialize, Serialize};

use super::{Inner, MirrorEvent};
#[cfg(all(feature = "app", not(target_arch = "wasm32")))]
use super::{
    Mirror,
    actions::{Action, Undo},
    queue::Queue,
};
use crate::error::Result;
#[cfg(all(feature = "app", not(target_arch = "wasm32")))]
use crate::library::MediaItem;
#[cfg(all(feature = "app", not(target_arch = "wasm32")))]
use crate::texts::Texts;
use rs_plugin_common_interfaces::url::RsLink;

/// A photo or a video of the device.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct DevicePhoto {
    /// Its id on the device (PhotoKit's, MediaStore's).
    pub id: String,
    pub filename: String,
    /// When it was taken, in Unix milliseconds.
    pub created: i64,
}

/// A photo another version of the app backed up to a library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct KnownPhoto {
    pub photo: DevicePhoto,
    /// The media it was sent as; `None` when that media was deleted from the library:
    /// the photo is not sent again.
    pub media: Option<String>,
}

/// Where the backup of a photo stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum PhotoState {
    /// To send, at once or from [`BackupPhoto::next_try`].
    Waiting,
    /// Being sent by the system, as [`BackupPhoto::run`]. One sent in the app's own
    /// process stays [`Self::Waiting`] until it is done.
    Sending,
    /// In the library: [`BackupPhoto::media`].
    Done,
    /// Refused: not sent again unless the user asks.
    Failed,
    /// Its media was deleted from the library: never sent again.
    Deleted,
}

impl PhotoState {
    /// Its name in the store.
    #[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
    pub(crate) fn name(self) -> &'static str {
        match self {
            PhotoState::Waiting => "waiting",
            PhotoState::Sending => "sending",
            PhotoState::Done => "done",
            PhotoState::Failed => "failed",
            PhotoState::Deleted => "deleted",
        }
    }

    /// The state of this name; an unknown one is to send: nothing is lost.
    #[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
    pub(crate) fn from_name(name: &str) -> PhotoState {
        match name {
            "sending" => PhotoState::Sending,
            "done" => PhotoState::Done,
            "failed" => PhotoState::Failed,
            "deleted" => PhotoState::Deleted,
            _ => PhotoState::Waiting,
        }
    }
}

/// Why a photo was not sent the last time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum PhotoProblem {
    /// The device cannot give it now (in the cloud, no network): tried again.
    Unavailable,
    /// It could not be read on the device: tried again.
    Unreadable,
    /// The server refused it: not tried again.
    Refused,
    /// The server failed, or its answer was lost: tried again.
    Server,
}

impl PhotoProblem {
    /// The reason, for the user.
    pub fn text(self) -> &'static str {
        match self {
            PhotoProblem::Unavailable => "The photo is not on this device right now.",
            PhotoProblem::Unreadable => "The photo could not be read.",
            PhotoProblem::Refused => "The server refused the photo.",
            PhotoProblem::Server => "The photo could not be sent.",
        }
    }

    #[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
    pub(crate) fn name(self) -> &'static str {
        match self {
            PhotoProblem::Unavailable => "unavailable",
            PhotoProblem::Unreadable => "unreadable",
            PhotoProblem::Refused => "refused",
            PhotoProblem::Server => "server",
        }
    }

    #[cfg(all(feature = "sqlite", not(target_arch = "wasm32")))]
    pub(crate) fn from_name(name: &str) -> Option<PhotoProblem> {
        Some(match name {
            "unavailable" => PhotoProblem::Unavailable,
            "unreadable" => PhotoProblem::Unreadable,
            "refused" => PhotoProblem::Refused,
            "server" => PhotoProblem::Server,
            _ => return None,
        })
    }
}

/// A photo of the device and where its backup to one library stands.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct BackupPhoto {
    pub library: String,
    pub photo: DevicePhoto,
    pub state: PhotoState,
    /// Its media in the library, once done; the one deleted for
    /// [`PhotoState::Deleted`].
    pub media: Option<String>,
    /// The transfer the system makes, while [`PhotoState::Sending`].
    pub run: Option<u64>,
    /// How many times sending it failed.
    pub attempts: u32,
    /// When it is tried again, in Unix milliseconds; 0: at once.
    pub next_try: i64,
    pub problem: Option<PhotoProblem>,
}

/// The backup of a library, as stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhotoBackupLibrary {
    pub library: String,
    pub enabled: bool,
    /// Its place among the last begun: the lowest goes first in the next pass.
    pub begun: i64,
    /// How many times a full scan was asked ([`PhotoScan::asked`]).
    pub asked: i64,
    pub scan: PhotoScan,
}

/// How far the listing of the device's photos is, for one library.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PhotoScan {
    /// When the scan under way started, in Unix milliseconds; `None` between two.
    pub started: Option<i64>,
    /// Where it goes on from: the cursor of the last page read.
    pub after: Option<String>,
    /// It lists the photos created since then; `None` lists them all.
    pub since: Option<i64>,
    /// When the last scan that ended started.
    pub last: Option<i64>,
    /// When the last full one that ended started.
    pub last_full: Option<i64>,
    /// The [`PhotoBackupLibrary::asked`] the last full scan answers.
    pub asked: i64,
}

/// How many photos of a library are in each state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct BackupCounts {
    /// To send, those being sent included.
    pub waiting: u64,
    /// In the library.
    pub done: u64,
    /// Refused: they need the user.
    pub failed: u64,
    /// The earliest next try of those to send, in Unix milliseconds; 0: at once. `None`
    /// when there are none.
    pub next_try: Option<i64>,
}

/// Which rows [`super::MirrorStore::photos`] reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhotoFilter {
    /// Those of a library to send at `now`, the oldest first, after the photo
    /// (`created`, id) given: `limit` at most.
    Due {
        library: String,
        now: i64,
        after: Option<(i64, String)>,
        limit: usize,
    },
    /// The device photos of these ids, in a library or in every one.
    Photos {
        library: Option<String>,
        ids: Vec<String>,
    },
    /// Those done of a library whose media is one of these.
    Medias { library: String, ids: Vec<String> },
    /// Those of a state, the oldest first, in a library or in every one.
    State {
        library: Option<String>,
        state: PhotoState,
    },
    /// Those whose media the server deleted, not answered by the user yet, in every
    /// library.
    ToDelete,
}

/// A media of the copy with some origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaOrigin {
    pub media: String,
    pub platform: Option<String>,
    pub file: Option<String>,
}

impl MediaOrigin {
    pub(crate) fn of(media: String, origin: &RsLink) -> MediaOrigin {
        MediaOrigin {
            media,
            platform: Some(origin.platform.clone()),
            file: origin.file.clone(),
        }
    }
}

/// The media sent from `photo`, among those whose origin has its id: of the same
/// platform and file name; else, an old one without a file name when it is the only one
/// of the platform. Ids are not unique across devices: any other is another photo's.
#[cfg(all(feature = "app", not(target_arch = "wasm32")))]
pub(crate) fn media_of<'a>(
    candidates: &'a [MediaOrigin],
    platform: &str,
    photo: &DevicePhoto,
) -> Option<&'a str> {
    let ours: Vec<&MediaOrigin> = (candidates.iter())
        .filter(|origin| origin.platform.as_deref() == Some(platform))
        .collect();
    let named = (ours.iter()).find(|origin| origin.file.as_deref() == Some(&photo.filename));
    match (named, &ours[..]) {
        (Some(found), _) => Some(&found.media),
        (None, [only]) if only.file.is_none() => Some(&only.media),
        _ => None,
    }
}

#[cfg(all(feature = "app", not(target_arch = "wasm32")))]
impl Queue {
    /// The medias of `library` whose deletion waits, alone or with their title: not in
    /// the copy, but still on the server, and back if the deletion is discarded.
    fn deletions_waiting(&self, library: &str) -> Vec<MediaItem> {
        (self.actions_of(library).into_iter())
            .filter(|action| {
                matches!(action.action, Action::MediaDelete { .. })
                    || action.action.deleted_title().is_some()
            })
            .flat_map(
                |action| match action.undo.as_ref().and_then(Undo::from_json) {
                    Some(Undo::Media { media }) => vec![*media],
                    Some(Undo::Title(undo)) => undo.gone.medias,
                    _ => Vec::new(),
                },
            )
            .collect()
    }
}

impl Inner {
    /// Notes that the server deleted `medias` of `library`: their photos of this device
    /// are never sent again, and are listed for the user to delete
    /// ([`PhotoFilter::ToDelete`]). Only for what the server itself said it deleted
    /// (its deletions list, its events), never for what merely left the copy.
    pub(super) async fn photos_deleted(&self, library: &str, medias: Vec<String>) -> Result<()> {
        if !medias.is_empty() && self.store.photo_medias_deleted(library, medias).await? {
            self.emit(MirrorEvent::Photos {
                library: library.to_owned(),
            });
        }
        Ok(())
    }
}

#[cfg(all(feature = "app", not(target_arch = "wasm32")))]
impl Mirror {
    /// The media of `library` sent from `photo` of this device or of one with the same
    /// ids ([`media_of`]), read from the copy; one whose deletion waits counts too. In an
    /// encrypted library the file names are: [`crate::Error::PassphraseRequired`] when it
    /// is locked, even meanwhile, never an answer that there is none.
    pub(crate) async fn media_of_photo(
        &self,
        library: &str,
        platform: &str,
        photo: &DevicePhoto,
    ) -> Result<Option<String>> {
        let keys = match self.is_encrypted(library) {
            true => Some(self.keys(library).ok_or(crate::Error::PassphraseRequired)?),
            false => None,
        };
        // An origin out of a record proves nothing, once no media is without one.
        let in_clear = keys.is_none_or(|keys| keys.v1().is_some());
        let mut found = match in_clear {
            true => {
                (self.inner.store)
                    .medias_of_origin(library, &photo.id)
                    .await?
            }
            false => Vec::new(),
        };
        if let Some(hidden) = self.inner.hidden(library).await? {
            found.extend(hidden.medias_of_origin(&photo.id));
        }
        for mut media in self.inner.queue.deletions_waiting(library) {
            if media.item.record.is_none() && !in_clear {
                continue;
            }
            if let Some(keys) = (self.keys(library)).filter(|_| media.item.record.is_some()) {
                media.item.reveal(&keys);
            }
            if let Some(origin) = (media.item.origin.as_ref()).filter(|o| o.id == photo.id) {
                found.push(MediaOrigin::of(media.item.id.clone(), origin));
            }
        }
        if self.is_encrypted(library) {
            let keys = (self.keys(library)).ok_or(crate::Error::PassphraseRequired)?;
            for file in found.iter_mut().filter_map(|origin| origin.file.as_mut()) {
                // One sent by an older app is in clear, and one read in a record too.
                if let Some(clear) = keys.read_first_text(file) {
                    *file = clear;
                }
            }
        }
        Ok(media_of(&found, platform, photo).map(str::to_owned))
    }

    /// Whether a library of the copy is encrypted.
    pub(crate) fn is_encrypted(&self, library: &str) -> bool {
        (self.inner.library(library)).is_some_and(|library| library.is_crypted())
    }

    /// The store, for the rows the photo backup keeps in it.
    pub(crate) fn store(&self) -> &dyn super::MirrorStore {
        self.inner.store.as_ref()
    }
}

#[cfg(all(test, feature = "app", not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    fn origin(media: &str, platform: &str, file: Option<&str>) -> MediaOrigin {
        MediaOrigin {
            media: media.into(),
            platform: Some(platform.into()),
            file: file.map(str::to_owned),
        }
    }

    #[test]
    fn a_media_is_of_a_photo_by_platform_and_name() {
        let photo = DevicePhoto {
            id: "7".into(),
            filename: "a.jpg".into(),
            created: 1,
        };
        let found = |list: &[MediaOrigin]| media_of(list, "ios", &photo).map(str::to_owned);
        assert_eq!(found(&[]), None);
        // Another device's photo with the same id: another name, or another platform.
        assert_eq!(found(&[origin("m1", "ios", Some("b.jpg"))]), None);
        assert_eq!(found(&[origin("m1", "android", Some("a.jpg"))]), None);
        let named = origin("m2", "ios", Some("a.jpg"));
        assert_eq!(
            found(&[origin("m1", "ios", None), named.clone()]).as_deref(),
            Some("m2")
        );
        // An old one without a name, when nothing else could be meant.
        assert_eq!(
            found(&[origin("m1", "ios", None), origin("m3", "android", None)]).as_deref(),
            Some("m1")
        );
        assert_eq!(
            found(&[origin("m1", "ios", None), origin("m3", "ios", None)]),
            None
        );
        assert_eq!(
            found(&[
                origin("m1", "ios", None),
                origin("m3", "ios", Some("b.jpg"))
            ]),
            None
        );
    }
}
