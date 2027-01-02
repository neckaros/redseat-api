//! Restoring a backup (the server's `docs/BACKUPS.md` "Restore"): the form that gives the
//! place of a backup and its password ([`RestoreForm`]), a library to restore from its
//! own backups, and how each restore goes ([`Restores`], [`RestoreView`]).

use super::{Destination, Field};
use crate::app::library_settings::{Tone, model_tags::server_words};
use crate::app::text;
use crate::types::backup::{BackupRestoreRequest, RestoreFailure, RestorePhase, RestoreStatus};
use crate::{Error, ErrorKind};

/// The button of the Backups page.
pub const RESTORE: &str = "Restore a backup…";

/// What the form says.
pub const RESTORE_DESCRIPTION: &str = "Give the place of an encrypted backup and its password. The backup of a server brings the whole server back, on one that has no library yet: it starts again with its settings, accounts and sign-ins, then each library is restored from its own backup. The backup of a library adds that library.";

/// The switch of [`RestoreForm::copy`], and what it does.
pub const COPY: &str = "The saved server still runs";
pub const COPY_DESCRIPTION: &str = "For the backup of a server. This one stays registered as it is, and its backups don't run by themselves, so the two servers don't write over each other.";

/// The badge of a library that isn't whole yet (`to_restore`), and what its page says.
pub const TO_RESTORE: &str = "To restore";
pub const TO_RESTORE_DESCRIPTION: &str = "This library comes from a backup and isn't whole yet. Check its folder first, then restore it: its database and the files that are missing come back from its backup. The files still there are left alone.";

/// The restore of a library in use, in its maintenance.
pub const RESTORE_LIBRARY: &str = "Restore missing files…";
pub const RESTORE_LIBRARY_DESCRIPTION: &str = "Brings back from the library's backups the files that are no longer there. The others are left alone.";

/// Taking a library as it is, without the files left to restore: only once it has its
/// database, so after a restore stopped or failed. The server refuses it before.
pub const KEEP_AS_IS: &str = "Use it as it is…";
pub const KEEP_AS_IS_DESCRIPTION: &str =
    "The files that are still missing are not brought back. They can be later, from its backups.";

/// The place of a backup to restore, as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreForm {
    pub destination: Destination,
    /// The installed plugin of the storage, already signed in.
    pub plugin: Option<String>,
    pub credentials: Option<String>,
    pub path: String,
    pub password: String,
    pub copy: bool,
}

impl Default for RestoreForm {
    fn default() -> Self {
        RestoreForm {
            destination: Destination::Folder,
            plugin: None,
            credentials: None,
            path: "/Backups".to_owned(),
            password: String::new(),
            copy: false,
        }
    }
}

impl RestoreForm {
    /// Why a field is refused: only [`Field::Path`] and [`Field::Password`] apply.
    pub fn error(&self, field: Field) -> Option<&'static str> {
        match field {
            Field::Path if self.path.trim().is_empty() => Some("Type where the backup is."),
            Field::Password if self.password.is_empty() => Some("Type the backup's password."),
            _ => None,
        }
    }

    pub fn choice_error(&self) -> Option<&'static str> {
        (self.destination == Destination::Plugin && self.plugin.is_none())
            .then_some("Choose a storage plugin.")
    }

    pub fn is_valid(&self) -> bool {
        self.choice_error().is_none()
            && [Field::Path, Field::Password]
                .iter()
                .all(|field| self.error(*field).is_none())
    }

    /// What to send, once [`Self::is_valid`].
    pub fn request(&self) -> BackupRestoreRequest {
        let plugin = self.destination == Destination::Plugin;
        BackupRestoreRequest {
            source: self.destination.source().to_owned(),
            plugin: self.plugin.clone().filter(|_| plugin),
            credentials: self.credentials.clone().filter(|_| plugin),
            path: self.path.trim().to_owned(),
            password: self.password.clone(),
            copy: self.copy,
        }
    }
}

/// The restores, as last read and as the server's `restores` events change them.
#[derive(Debug, Clone, Default)]
pub struct Restores {
    list: Vec<RestoreStatus>,
}

impl Restores {
    pub fn new(list: Vec<RestoreStatus>) -> Self {
        Restores { list }
    }

    /// A `restores` event, or the answer of a restore asked.
    pub fn apply(&mut self, status: RestoreStatus) {
        match (self.list.iter_mut()).find(|known| known.library == status.library) {
            Some(known) => *known = status,
            None => self.list.push(status),
        }
    }

    /// The restore of a library.
    pub fn library(&self, library: &str) -> Option<&RestoreStatus> {
        (self.list.iter()).find(|status| status.library.as_deref() == Some(library))
    }

    /// The restore of a backup given by its place.
    pub fn place(&self) -> Option<&RestoreStatus> {
        self.list.iter().find(|status| status.library.is_none())
    }
}

/// What a restore says.
#[derive(Debug, Clone, Copy)]
pub struct RestoreView<'a>(pub &'a RestoreStatus);

impl RestoreView<'_> {
    pub fn running(&self) -> bool {
        self.0.phase.is_running()
    }

    pub fn badge(&self) -> (&'static str, Tone) {
        match self.0.phase {
            RestorePhase::Done => ("Restored", Tone::Success),
            RestorePhase::Stopped => ("Stopped", Tone::Muted),
            RestorePhase::Failed => ("Failed", Tone::Danger),
            _ => ("Restoring", Tone::Info),
        }
    }

    /// Whether it can be stopped: only a library's, which goes on later where it was.
    pub fn can_stop(&self) -> bool {
        self.running() && self.0.library.is_some()
    }

    /// The share done of this phase, from 0 to 1.
    pub fn progress(&self) -> Option<f64> {
        (self.running() && self.0.total > 0)
            .then(|| (self.0.current as f64 / self.0.total as f64).min(1.))
    }

    /// Where it is, or how it ended.
    pub fn detail(&self) -> String {
        let status = self.0;
        let of = |what: &str| {
            format!(
                "{} of {} {what}",
                text::thousands(status.current),
                text::thousands(status.total)
            )
        };
        match status.phase {
            RestorePhase::Listing if status.total == 0 => "Looking for the backup…".to_owned(),
            RestorePhase::Listing => format!("Reading the backup: {}.", of("files")),
            RestorePhase::Database => "Getting the database…".to_owned(),
            RestorePhase::Files => {
                format!("{} checked. {}", of("medias"), self.brought_back())
            }
            RestorePhase::Restarting => {
                "The server starts again with its backup. Then restore each of its libraries."
                    .to_owned()
            }
            RestorePhase::Done if status.library.is_none() => {
                "The library was added. Check its folder in its settings, then restore it."
                    .to_owned()
            }
            RestorePhase::Done => self.brought_back(),
            RestorePhase::Stopped => "Stopped. Restoring again goes on where it was.".to_owned(),
            RestorePhase::Failed => self.failure(),
        }
    }

    /// "30 files brought back. 2 files are in no backup."
    fn brought_back(&self) -> String {
        let files = |count: u64| match count {
            1 => "1 file".to_owned(),
            _ => format!("{} files", text::thousands(count)),
        };
        let mut said = match self.0.restored {
            0 => "No file brought back.".to_owned(),
            count => format!("{} brought back.", files(count)),
        };
        match self.0.missing {
            0 => {}
            1 => said.push_str(" 1 file is in no backup."),
            count => said.push_str(&format!(" {} are in no backup.", files(count))),
        }
        said
    }

    fn failure(&self) -> String {
        let library = self.0.library.is_some();
        let said = match self.0.failure {
            Some(RestoreFailure::WrongPassword) => "This password doesn’t open the backup.",
            Some(RestoreFailure::NothingFound) if library => {
                "The backups of this library have no database to restore."
            }
            Some(RestoreFailure::NothingFound) => {
                "No backup to restore was found there. Only encrypted backups can be restored from their place."
            }
            Some(RestoreFailure::NewerServer) => {
                "The backup comes from a newer version of the server. Update this one first."
            }
            Some(RestoreFailure::AlreadyThere) => {
                "This server already has libraries, or the one of this backup."
            }
            Some(RestoreFailure::Files) => {
                return format!(
                    "{} Some files couldn’t be read or written ({}). Restoring again tries them only.",
                    self.brought_back(),
                    text::thousands(self.0.failed)
                );
            }
            Some(RestoreFailure::Other) | None => {
                return match &self.0.error {
                    Some(error) => format!("The restore failed: {error}"),
                    None => "The restore failed. The server's logs say why.".to_owned(),
                };
            }
        };
        said.to_owned()
    }
}

/// Why a restore couldn't be asked or stopped: "Couldn’t restore the library: …", in the
/// server's words when it refused it.
pub fn restore_failure(action: &str, error: &Error) -> String {
    let reason = match (error.kind(), error.status()) {
        (ErrorKind::Network | ErrorKind::Timeout, _) => "the server can’t be reached.".to_owned(),
        (ErrorKind::Forbidden | ErrorKind::Unauthorized, _) => {
            "only the server's admins restore backups.".to_owned()
        }
        (_, Some(404)) => "the library no longer exists, or the server needs an update.".to_owned(),
        (_, Some(405)) => "update the server first.".to_owned(),
        // Also a library being deleted, or whose files are being converted.
        (_, Some(409)) => {
            server_words(error).unwrap_or_else(|| "it is being restored already.".to_owned())
        }
        _ => error.to_string(),
    };
    format!("Couldn’t {action}: {reason}")
}
