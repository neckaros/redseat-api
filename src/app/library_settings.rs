//! A library's page in a server's settings: the web app's `settings/libraries` page
//! with `DialogLibraryEdit.svelte`, `DialogLibraryDelete.svelte` and
//! `DialogLibraryAdd.svelte`, and its `settings/ai` page (`EmbeddingsLibraryCard.svelte`),
//! folded into one page per library. Its wording, the fields as typed and the changes
//! they make ([`LibraryForm`], [`NewLibrary`]), the media embeddings
//! ([`EmbeddingsView`]), the protection of its files ([`EncryptionView`],
//! [`ProtectionChange`]), the stats ([`stat_rows`]), the server's `library-status`
//! messages ([`status_text`]) and deleting a library ([`LibraryRemoval`]). Its AI
//! tags (the image classification models and the tagging pass) are in [`tagging`],
//! managing a model's tags in [`model_tags`].

use std::time::Duration;

use crate::Error;
use crate::app::text;
use crate::types::embedding::{
    EmbeddingModelState, EmbeddingPassState, EmbeddingProgressMessage, MediaEmbeddingProcessResult,
    MediaEmbeddingProcessStatus, MediaEmbeddingStatus,
};
use crate::types::library::{
    LibraryEncryptionStatus, LibraryRole, LibraryType, ServerLibraryForAdd, ServerLibraryForRead,
    ServerLibraryForUpdate, ServerLibrarySettings, ServerLibrarySettingsPatch,
};
use crate::types::library_stats::LibraryStats;

pub mod model_tags;
pub mod tagging;

#[cfg(test)]
mod tests;

/// The color of a badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Muted,
    Info,
    Success,
    Warning,
    Danger,
}

/// What a library holds: "Photos", "TV Shows".
pub fn kind_label(kind: &LibraryType) -> &'static str {
    match kind {
        LibraryType::Photos => "Photos",
        LibraryType::Shows => "TV Shows",
        LibraryType::Movies => "Movies",
        LibraryType::Iptv => "Live TV",
        LibraryType::Books => "Books",
        LibraryType::Other => "Other",
    }
}

/// Whether the user administers the library: its settings, maintenance, embeddings
/// and protection. A library without roles is the server admin's view.
pub fn manages(library: &ServerLibraryForRead) -> bool {
    library
        .roles
        .as_ref()
        .is_none_or(|roles| roles.contains(&LibraryRole::Admin))
}

/// Where a library keeps its files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    /// A folder on the server.
    Folder,
    /// Nothing stored: medias stay at their source URL (an IPTV library's channels).
    Virtual,
    /// A plugin's storage.
    Plugin,
}

impl Storage {
    /// What a new library can use. A plugin's comes with the plugins' settings.
    pub const CHOICES: [Storage; 2] = [Storage::Folder, Storage::Virtual];

    pub fn of(library: &ServerLibraryForRead) -> Self {
        if library.kind == LibraryType::Iptv {
            return Storage::Virtual;
        }
        match library.source.as_deref() {
            Some("PluginProvider") => Storage::Plugin,
            Some("VirtualProvider" | "virtual") => Storage::Virtual,
            _ => Storage::Folder,
        }
    }

    /// The server's name for it.
    pub fn source(self) -> &'static str {
        match self {
            Storage::Folder => "PathProvider",
            Storage::Virtual => "VirtualProvider",
            Storage::Plugin => "PluginProvider",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Storage::Folder => "Folder on the server",
            Storage::Virtual => "Virtual",
            Storage::Plugin => "Plugin",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Storage::Folder => "Files are stored in a folder on the server.",
            Storage::Virtual => "Media stay at their source URL: no files are stored.",
            Storage::Plugin => "Files are stored by a plugin.",
        }
    }
}

/// The field of a library's root: "Playlist URL" for IPTV, else "Folder".
pub fn root_label(kind: &LibraryType) -> &'static str {
    if *kind == LibraryType::Iptv {
        "Playlist URL"
    } else {
        "Folder"
    }
}

/// What the root field shows while empty.
pub fn root_placeholder(kind: &LibraryType) -> &'static str {
    if *kind == LibraryType::Iptv {
        "https://…"
    } else {
        "/path/to/folder"
    }
}

/// Whether the library has a root to show: a folder, or an IPTV playlist.
pub fn has_root(kind: &LibraryType, storage: Storage) -> bool {
    *kind == LibraryType::Iptv || storage == Storage::Folder
}

/// Whether the face settings apply: not to IPTV channels.
pub fn has_faces(kind: &LibraryType) -> bool {
    *kind != LibraryType::Iptv
}

/// A typed field of [`LibraryForm`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    Root,
    FaceThreshold,
    PredictionModel,
    DataPath,
    EpgUrl,
    MaxStreams,
}

impl Field {
    pub fn label(self, kind: &LibraryType) -> &'static str {
        match self {
            Field::Name => "Name",
            Field::Root => root_label(kind),
            Field::FaceThreshold => "Face match threshold",
            Field::PredictionModel => "Tag prediction model",
            Field::DataPath => "Data folder",
            Field::EpgUrl => "Program guide URL",
            Field::MaxStreams => "Simultaneous streams",
        }
    }

    pub fn description(self, kind: &LibraryType) -> &'static str {
        match self {
            Field::Name => "How the library is called in every app.",
            Field::Root if *kind == LibraryType::Iptv => "The M3U playlist of the channels.",
            Field::Root => "Where the server keeps the library's files.",
            Field::FaceThreshold => {
                "How alike two faces must be to be the same person, above 0 and at most 1. Higher means fewer, surer matches. Empty for the server's default."
            }
            Field::PredictionModel => "The model that suggests tags. Empty for the default.",
            Field::DataPath => {
                "Where thumbnails, portraits, faces and caches go. Empty for the server's data folder."
            }
            Field::EpgUrl => "The XMLTV guide of the channels.",
            Field::MaxStreams => {
                "How many channels can play at once, the limit of the provider. Empty for no limit."
            }
        }
    }

    pub fn placeholder(self, kind: &LibraryType) -> &'static str {
        match self {
            Field::Name => "Library name",
            Field::Root => root_placeholder(kind),
            Field::FaceThreshold => "0.8",
            Field::PredictionModel => "default",
            Field::DataPath => "/path/to/data",
            Field::EpgUrl => "https://…",
            Field::MaxStreams => "No limit",
        }
    }
}

/// A library's fields as typed. The page keeps the one it was opened with (or last
/// saved) and the one being typed: [`LibraryForm::update`] is what changed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LibraryForm {
    pub name: String,
    pub root: String,
    pub face_threshold: String,
    pub prediction_model: String,
    pub data_path: String,
    pub epg_url: String,
    pub max_streams: String,
}

impl LibraryForm {
    pub fn new(library: &ServerLibraryForRead) -> Self {
        let default = ServerLibrarySettings::default();
        let settings = library.settings.as_ref().unwrap_or(&default);
        LibraryForm {
            name: library.name.clone(),
            root: library.root.clone().unwrap_or_default(),
            face_threshold: (settings.face_threshold)
                .map(|t| t.to_string())
                .unwrap_or_default(),
            prediction_model: settings.preduction_model.clone().unwrap_or_default(),
            data_path: settings.data_path.clone().unwrap_or_default(),
            epg_url: settings.epg_url.clone().unwrap_or_default(),
            max_streams: (settings.max_streams)
                .map(|m| m.to_string())
                .unwrap_or_default(),
        }
    }

    pub fn value(&self, field: Field) -> &str {
        match field {
            Field::Name => &self.name,
            Field::Root => &self.root,
            Field::FaceThreshold => &self.face_threshold,
            Field::PredictionModel => &self.prediction_model,
            Field::DataPath => &self.data_path,
            Field::EpgUrl => &self.epg_url,
            Field::MaxStreams => &self.max_streams,
        }
    }

    pub fn set(&mut self, field: Field, value: impl Into<String>) {
        let value = value.into();
        match field {
            Field::Name => self.name = value,
            Field::Root => self.root = value,
            Field::FaceThreshold => self.face_threshold = value,
            Field::PredictionModel => self.prediction_model = value,
            Field::DataPath => self.data_path = value,
            Field::EpgUrl => self.epg_url = value,
            Field::MaxStreams => self.max_streams = value,
        }
    }

    /// What is wrong with a field, in words to show under it.
    pub fn error(&self, field: Field) -> Option<&'static str> {
        let value = self.value(field).trim();
        match field {
            Field::Name if value.is_empty() => Some("Enter a name."),
            Field::FaceThreshold if !value.is_empty() => match value.parse::<f32>() {
                Ok(threshold) if threshold > 0. && threshold <= 1. => None,
                _ => Some("A number above 0 and at most 1, like 0.8."),
            },
            Field::MaxStreams if !value.is_empty() => match value.parse::<u32>() {
                Ok(streams) if streams >= 1 => None,
                _ => Some("A whole number, at least 1."),
            },
            _ => None,
        }
    }

    /// Whether every field can be saved.
    pub fn is_valid(&self) -> bool {
        [Field::Name, Field::FaceThreshold, Field::MaxStreams]
            .into_iter()
            .all(|field| self.error(field).is_none())
    }

    /// The change from `saved` to this form, `None` when nothing changed. A setting
    /// emptied is cleared (the server's default); the root is never cleared, only
    /// changed. Check [`Self::is_valid`] first: a field that does not read is left out.
    pub fn update(&self, saved: &LibraryForm) -> Option<ServerLibraryForUpdate> {
        fn text(value: &str) -> Option<String> {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        }
        fn changed<T>(
            form: &LibraryForm,
            saved: &LibraryForm,
            field: Field,
            read: impl Fn(&str) -> Option<T>,
        ) -> Option<Option<T>> {
            let (value, before) = (form.value(field).trim(), saved.value(field).trim());
            (value != before).then(|| read(value))
        }
        let settings = ServerLibrarySettingsPatch {
            face_threshold: changed(self, saved, Field::FaceThreshold, |v| v.parse().ok()),
            preduction_model: changed(self, saved, Field::PredictionModel, text),
            data_path: changed(self, saved, Field::DataPath, text),
            epg_url: changed(self, saved, Field::EpgUrl, text),
            max_streams: changed(self, saved, Field::MaxStreams, |v| v.parse().ok()),
            ..Default::default()
        };
        let name = (self.name.trim() != saved.name.trim()).then(|| self.name.trim().to_owned());
        let root = (self.root.trim() != saved.root.trim())
            .then(|| text(&self.root))
            .flatten();
        let settings_changed = settings.face_threshold.is_some()
            || settings.preduction_model.is_some()
            || settings.data_path.is_some()
            || settings.epg_url.is_some()
            || settings.max_streams.is_some();
        if name.is_none() && root.is_none() && !settings_changed {
            return None;
        }
        Some(ServerLibraryForUpdate {
            name,
            root,
            settings: settings_changed.then_some(settings),
            ..Default::default()
        })
    }
}

/// The "Ignore groups" switch: applied at once.
pub fn ignore_groups(on: bool) -> ServerLibraryForUpdate {
    settings_update(ServerLibrarySettingsPatch {
        ignore_groups: Some(Some(on)),
        ..Default::default()
    })
}

/// The media embeddings switch: applied at once. Once on, the app starts a pass
/// ([`EmbeddingsView::starts_when_turned_on`]).
pub fn embeddings(on: bool) -> ServerLibraryForUpdate {
    settings_update(ServerLibrarySettingsPatch {
        embeddings: Some(Some(on)),
        ..Default::default()
    })
}

fn settings_update(settings: ServerLibrarySettingsPatch) -> ServerLibraryForUpdate {
    ServerLibraryForUpdate {
        settings: Some(settings),
        ..Default::default()
    }
}

/// Why a call on a library failed, after "Couldn’t {action}: ".
pub fn failure(action: &str, error: &Error) -> String {
    let reason = match (error.kind(), error.status()) {
        (crate::ErrorKind::Network | crate::ErrorKind::Timeout, _) => {
            "the server can’t be reached.".to_owned()
        }
        (crate::ErrorKind::Forbidden, _) => "you need to be an admin of this library.".to_owned(),
        (crate::ErrorKind::NotFound, _) => "this library no longer exists.".to_owned(),
        // Another change under way, or a restore that someone has to ask.
        (_, Some(409)) => model_tags::server_words(error).unwrap_or_else(|| {
            "another change to this library is under way. Try again once it ends.".to_owned()
        }),
        _ => error.to_string(),
    };
    format!("Couldn’t {action}: {reason}")
}

/// Why the recovery key couldn't be shown.
pub fn recovery_key_failure(error: &Error) -> String {
    match error.kind() {
        crate::ErrorKind::NotFound => {
            "Couldn’t show the recovery key: this library isn’t protected, or its server needs an update.".to_owned()
        }
        _ => failure("show the recovery key", error),
    }
}

// --- Media embeddings

/// What the AI group says about embeddings.
pub const EMBEDDINGS_DESCRIPTION: &str = "Lets you find photos and videos by describing them, and find media that look alike. The server analyses each media in the background, about 3 seconds per photo, so a large library can take days. The model (about 316 MB) is downloaded the first time.";

/// How often the counts are read again while a pass runs (the events say how the
/// pass goes, not the library's counts).
pub const EMBEDDINGS_REFRESH: Duration = Duration::from_secs(10);

/// The media embeddings of a library: its status as last read, and the last
/// `embedding_progress` event of the library.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddingsView<'a> {
    pub status: Option<&'a MediaEmbeddingStatus>,
    pub pass: Option<&'a EmbeddingProgressMessage>,
    /// Encrypted on the user's devices (`crypt`): the server cannot read its files.
    pub crypt: bool,
}

/// The embeddings' buttons that apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EmbeddingActions {
    pub pause: bool,
    pub resume: bool,
    /// "Start now": medias wait and no pass runs.
    pub start: bool,
    pub retry_failed: bool,
}

impl EmbeddingsView<'_> {
    /// Why embeddings cannot be turned on, when they cannot.
    pub fn unavailable(&self) -> Option<&'static str> {
        self.crypt.then_some(
            "Not available: this library is encrypted on your devices, so the server cannot read its files.",
        )
    }

    fn pass_active(&self) -> bool {
        matches!(
            self.pass.map(|pass| pass.state),
            Some(EmbeddingPassState::Started | EmbeddingPassState::Running)
        )
    }

    /// Whether the switch is on.
    pub fn enabled(&self) -> bool {
        self.status.is_some_and(|status| status.enabled)
    }

    /// The badge beside the switch.
    pub fn badge(&self) -> (&'static str, Tone) {
        let Some(status) = self.status else {
            return ("Loading", Tone::Muted);
        };
        if !status.enabled {
            return ("Off", Tone::Muted);
        }
        if status.paused {
            return ("Paused", Tone::Warning);
        }
        if status.model == EmbeddingModelState::Downloading {
            return ("Downloading model", Tone::Info);
        }
        match self.pass.map(|pass| pass.state) {
            Some(EmbeddingPassState::Started) => ("Starting", Tone::Info),
            Some(EmbeddingPassState::Running) => ("Running", Tone::Info),
            Some(EmbeddingPassState::Failed) => ("Failed", Tone::Danger),
            _ if status.counts.pending == 0 => ("Up to date", Tone::Success),
            _ => ("Waiting", Tone::Muted),
        }
    }

    /// "1,234 of 5,000 embedded · 12 pending · 3 failed".
    pub fn counts(&self) -> Option<String> {
        let counts = &self.status.filter(|status| status.enabled)?.counts;
        let mut parts = vec![format!(
            "{} of {} embedded",
            text::thousands(counts.embedded),
            text::thousands(counts.total)
        )];
        if counts.pending > 0 {
            parts.push(format!("{} pending", text::thousands(counts.pending)));
        }
        if counts.failed > 0 {
            parts.push(format!("{} failed", text::thousands(counts.failed)));
        }
        Some(parts.join(" · "))
    }

    /// The share embedded, from 0 to 1.
    pub fn progress(&self) -> Option<f64> {
        let counts = &self.status.filter(|status| status.enabled)?.counts;
        (counts.total > 0).then(|| (counts.embedded as f64 / counts.total as f64).min(1.))
    }

    /// What goes on, under the counts.
    pub fn detail(&self) -> Option<String> {
        let status = self.status.filter(|status| status.enabled)?;
        if let Some(pass) = self.pass.filter(|_| self.pass_active()) {
            return Some(if pass.state == EmbeddingPassState::Started {
                "Loading the model…".to_owned()
            } else {
                format!(
                    "This pass: {} of {} processed",
                    text::thousands(pass.processed),
                    text::thousands(pass.total)
                )
            });
        }
        if status.paused {
            return Some("Nothing is embedded until you resume. Search keeps working.".to_owned());
        }
        match self.pass.map(|pass| pass.state) {
            Some(EmbeddingPassState::Failed) => {
                return Some(
                    "The last pass could not run. The reason is in the server log.".to_owned(),
                );
            }
            Some(EmbeddingPassState::Interrupted) => {
                return Some(
                    "The last pass stopped after repeated failures. A later pass carries on."
                        .to_owned(),
                );
            }
            _ => {}
        }
        (status.counts.pending > 0).then(|| {
            if status.running {
                "Another library is being processed. This one is next.".to_owned()
            } else {
                "The next pass starts within 10 minutes.".to_owned()
            }
        })
    }

    pub fn actions(&self) -> EmbeddingActions {
        let Some(status) = self.status.filter(|status| status.enabled && !self.crypt) else {
            return EmbeddingActions::default();
        };
        EmbeddingActions {
            pause: !status.paused,
            resume: status.paused,
            start: !status.paused && status.counts.pending > 0 && !self.pass_active(),
            retry_failed: !status.paused && status.counts.failed > 0,
        }
    }

    /// Whether turning the switch on also starts a pass: the web app's, unless paused.
    pub fn starts_when_turned_on(&self) -> bool {
        !self.status.is_some_and(|status| status.paused)
    }

    /// Whether an `embedding_progress` event calls for the counts again: a pass that
    /// ended, or `last_read` long enough ago ([`EMBEDDINGS_REFRESH`]).
    pub fn reads_again(pass: &EmbeddingProgressMessage, last_read: Duration) -> bool {
        let active = matches!(
            pass.state,
            EmbeddingPassState::Started | EmbeddingPassState::Running
        );
        !active || last_read >= EMBEDDINGS_REFRESH
    }
}

/// What to say after "Start now": a pass already running takes this library next.
pub fn process_notice(result: &MediaEmbeddingProcessResult) -> Option<&'static str> {
    (result.status == MediaEmbeddingProcessStatus::AlreadyRunning)
        .then_some("A pass is already running on the server. This library is next.")
}

// --- Protection of the files

/// What the Protection group says.
pub const ENCRYPTION_DESCRIPTION: &str = "Hides the files from the storage they are on: the server encrypts them with a key it keeps, and nobody is asked for a password. Turned on or off, the files are converted in the background and the library stays usable.";

/// How often the status is read again while the files are converted.
pub const ENCRYPTION_REFRESH: Duration = Duration::from_secs(2);

/// Whether a `library-status` message is about the protection: the status is read again.
pub fn is_encryption_message(message: &str) -> bool {
    message.starts_with("encryption-")
}

/// The protection of a library's files, as last read.
#[derive(Debug, Clone, Copy)]
pub struct EncryptionView<'a>(pub &'a LibraryEncryptionStatus);

impl EncryptionView<'_> {
    pub fn running(&self) -> bool {
        self.0.phase == "running"
    }

    fn failed(&self) -> bool {
        self.0.phase == "failed"
    }

    /// Whether the protection is on, or being turned on: the switch.
    pub fn is_on(&self) -> bool {
        (self.0.target_password_protected).unwrap_or(self.0.password_protected)
    }

    /// Whether it can be turned on or off now, also back while the files are converted.
    pub fn can_change(&self) -> bool {
        matches!(
            self.0.phase.as_str(),
            "idle" | "completed" | "running" | "failed"
        )
    }

    /// The badge: what is under way, or whether it is protected.
    pub fn badge(&self) -> (&'static str, Tone) {
        match (self.running(), self.failed(), self.is_on()) {
            (true, _, true) => ("Encrypting", Tone::Info),
            (true, _, false) => ("Decrypting", Tone::Info),
            (_, true, _) => ("Not finished", Tone::Warning),
            (_, _, true) => ("On", Tone::Success),
            (_, _, false) => ("Off", Tone::Muted),
        }
    }

    /// What goes on, while the files are converted or after a failure.
    pub fn detail(&self) -> Option<String> {
        let on = self.is_on();
        if self.running() {
            let doing = if on { "Encrypting" } else { "Decrypting" };
            let progress = if self.0.total_items > 0 {
                format!(
                    "{} of {}",
                    text::thousands(self.0.processed_items),
                    text::thousands(self.0.total_items)
                )
            } else {
                "counting them".to_owned()
            };
            return Some(format!(
                "{doing} the files: {progress}. The library stays usable."
            ));
        }
        if self.failed() {
            let done = if on { "encrypted" } else { "decrypted" };
            let mut detail =
                format!("Some files couldn’t be {done} yet; they can still be opened.");
            if let Some(error) = &self.0.last_error {
                detail.push_str(&format!(" {}", error.trim()));
            }
            detail.push_str(" The server tries again in a day.");
            return Some(detail);
        }
        (!self.can_change())
            .then(|| format!("The protection is in an unknown state ({}).", self.0.phase))
    }

    /// The share done, from 0 to 1, while running.
    pub fn progress(&self) -> Option<f64> {
        (self.running() && self.0.total_items > 0)
            .then(|| (self.0.processed_items as f64 / self.0.total_items as f64).min(1.))
    }

    /// The change the switch makes.
    pub fn change(&self) -> ProtectionChange {
        if self.is_on() {
            ProtectionChange::Off
        } else {
            ProtectionChange::On
        }
    }

    /// The change to ask again at once, after a failure.
    pub fn retry(&self) -> Option<ProtectionChange> {
        self.failed().then(|| {
            if self.is_on() {
                ProtectionChange::On
            } else {
                ProtectionChange::Off
            }
        })
    }
}

/// Turning a library's protection on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectionChange {
    On,
    Off,
}

impl ProtectionChange {
    /// The dialog's title, naming the library.
    pub fn title(self, name: &str) -> String {
        match self {
            ProtectionChange::On => format!("Protect the files of “{name}”?"),
            ProtectionChange::Off => format!("Stop protecting the files of “{name}”?"),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            ProtectionChange::On => {
                "The server encrypts all the files of the library in the background, with a key it makes and keeps. They can be opened all along. The next backup sends them all again."
            }
            ProtectionChange::Off => {
                "The server decrypts all the files of the library in the background: their storage can then read them. They can be opened all along. The next backup sends them all again."
            }
        }
    }

    /// The dialog's button.
    pub fn confirm(self) -> &'static str {
        match self {
            ProtectionChange::On => "Protect",
            ProtectionChange::Off => "Stop protecting",
        }
    }

    /// Once the server took it.
    pub fn started(self) -> &'static str {
        match self {
            ProtectionChange::On => "The files are being encrypted.",
            ProtectionChange::Off => "The files are being decrypted.",
        }
    }

    /// For [`failure`]: "protect the files".
    pub fn action(self) -> &'static str {
        match self {
            ProtectionChange::On => "protect the files",
            ProtectionChange::Off => "stop protecting the files",
        }
    }
}

/// The key of a protected library ([`LibraryApi::recovery_key`]), shown when asked.
///
/// [`LibraryApi::recovery_key`]: crate::LibraryApi::recovery_key
pub const RECOVERY_KEY: &str = "Recovery key";
pub const RECOVERY_KEY_DESCRIPTION: &str = "Opens the files without this server, should it be lost. The library's backups have it too. Keep it where the files are not.";

// --- The server's messages

/// A `library-status` message in words: the server's own codes (`delete-*`,
/// `encryption-*`) are worded, the others (a refresh, an IPTV import) shown as sent.
pub fn status_text(message: &str) -> String {
    if let Some(progress) = message.strip_prefix("delete-media-progress:") {
        let (done, total) = progress.split_once('/').unwrap_or((progress, "?"));
        return format!("Deleting the files: {done} of {total}…");
    }
    if let Some(reason) = message.strip_prefix("delete-failed:") {
        return format!("The deletion failed: {}", reason.trim());
    }
    if let Some(reason) = message.strip_prefix("encryption-retry:") {
        return format!("Some files couldn’t be converted yet: {}", reason.trim());
    }
    match message {
        "delete-started" => "Deleting the library…",
        "delete-removing-tracked-media" => "Deleting the medias…",
        "delete-cleaning-local-cache" => "Clearing the caches…",
        "delete-cleaning-database-files" => "Deleting the database…",
        "delete-completed" => "The library was deleted.",
        "encryption-running" => "Converting the files…",
        "encryption-completed" => "The files were converted.",
        other => return other.to_owned(),
    }
    .to_owned()
}

/// Whether a `library-status` message ends the library's deletion.
pub fn deletion_ended(message: &str) -> bool {
    message == "delete-completed" || message.starts_with("delete-failed")
}

// --- Maintenance

/// One of the maintenance buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Maintenance {
    Refresh,
    Clean,
    ScanFaces,
}

impl Maintenance {
    pub fn button(self) -> &'static str {
        match self {
            Maintenance::Refresh => "Refresh",
            Maintenance::Clean => "Clean…",
            Maintenance::ScanFaces => "Scan faces",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Maintenance::Refresh => "Refresh the library",
            Maintenance::Clean => "Clean the folder",
            Maintenance::ScanFaces => "Scan for faces",
        }
    }

    pub fn description(self, kind: &LibraryType) -> &'static str {
        match self {
            Maintenance::Refresh if *kind == LibraryType::Iptv => {
                "Reads the playlist again: new channels are added."
            }
            Maintenance::Refresh => {
                "Reads the library's files again: new files are added and their details updated."
            }
            Maintenance::Clean => {
                "Moves the files of the library's folder that no media uses to the server's trash, and clears its temporary files."
            }
            Maintenance::ScanFaces => {
                "Looks for faces in the medias not scanned yet, and matches them to people."
            }
        }
    }

    /// Whether it applies to a library: cleaning needs a folder, faces are not looked
    /// for in channels.
    pub fn applies(self, kind: &LibraryType, storage: Storage) -> bool {
        match self {
            Maintenance::Refresh => true,
            Maintenance::Clean => storage == Storage::Folder && *kind != LibraryType::Iptv,
            Maintenance::ScanFaces => has_faces(kind),
        }
    }

    /// Cleaning asks first: it moves files.
    pub fn asks(self) -> bool {
        self == Maintenance::Clean
    }

    /// Once the server took it (cleaning says what it moved: [`cleaned`]).
    pub fn started(self) -> &'static str {
        match self {
            Maintenance::Refresh => "The library is being refreshed.",
            Maintenance::Clean => "The folder was cleaned.",
            Maintenance::ScanFaces => "The face scan has started.",
        }
    }

    /// For [`failure`].
    pub fn action(self) -> &'static str {
        match self {
            Maintenance::Refresh => "refresh the library",
            Maintenance::Clean => "clean the folder",
            Maintenance::ScanFaces => "start the face scan",
        }
    }
}

/// What cleaning moved: "Moved 3 files (1.2 GB) to the trash.".
pub fn cleaned(files: &[(String, u64)]) -> String {
    if files.is_empty() {
        return "Nothing to clean: every file belongs to a media.".to_owned();
    }
    let size: u64 = files.iter().map(|(_, size)| size).sum();
    let count = match files.len() {
        1 => "1 file".to_owned(),
        n => format!("{} files", text::thousands(n as u64)),
    };
    format!("Moved {count} ({}) to the trash.", text::bytes(size))
}

// --- Stats

/// A line of the Stats group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatRow {
    pub label: &'static str,
    pub value: String,
}

/// The Stats group: medias, storage, what is left to process, the last backup and
/// what Redseat stores. `now` in Unix ms, for "3 days ago".
pub fn stat_rows(stats: &LibraryStats, now: i64) -> Vec<StatRow> {
    let mut rows = Vec::new();
    let mut row = |label, value: String| rows.push(StatRow { label, value });
    let medias = &stats.medias;
    let mut by_type: Vec<String> = medias
        .by_type
        .iter()
        .map(|(kind, count)| {
            format!(
                "{} {}",
                text::thousands(count.count),
                plural(kind, count.count)
            )
        })
        .collect();
    if by_type.len() < 2 {
        by_type.clear();
    }
    let mut value = format!(
        "{} {} · {}",
        text::thousands(medias.count),
        plural("media", medias.count),
        text::bytes(medias.size)
    );
    if !by_type.is_empty() {
        value.push_str(&format!(" ({})", by_type.join(", ")));
    }
    row("Medias", value);
    if let Some(storage) = &stats.storage {
        let value = match (storage.used, storage.free, storage.total) {
            (used, Some(free), Some(total)) => {
                let used = used.map(|u| format!("{} used · ", text::bytes(u)));
                format!(
                    "{}{} free of {}",
                    used.unwrap_or_default(),
                    text::bytes(free),
                    text::bytes(total)
                )
            }
            (Some(used), _, _) => format!("{} used", text::bytes(used)),
            _ => String::new(),
        };
        if !value.is_empty() {
            row("Storage", value);
        }
    }
    let entities = &stats.entities;
    let titles: Vec<String> = [
        (entities.movies, "movie"),
        (entities.series, "series"),
        (entities.episodes, "episode"),
        (entities.books, "book"),
        (entities.channels, "channel"),
        (entities.people, "person"),
        (entities.tags, "tag"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, name)| format!("{} {}", text::thousands(count), plural(name, count)))
    .collect();
    if !titles.is_empty() {
        row("Content", titles.join(" · "));
    }
    let faces = &stats.processing.faces;
    if faces.pending + faces.failed + faces.unassigned > 0 {
        let mut parts = Vec::new();
        if faces.pending > 0 {
            parts.push(format!("{} to scan", text::thousands(faces.pending)));
        }
        if faces.failed > 0 {
            parts.push(format!("{} failed", text::thousands(faces.failed)));
        }
        if faces.unassigned > 0 {
            parts.push(format!(
                "{} {} without a person",
                text::thousands(faces.unassigned),
                plural("face", faces.unassigned)
            ));
        }
        row("Faces", parts.join(" · "));
    }
    let duplicates = &stats.duplicates;
    if duplicates.extra_medias > 0 {
        row(
            "Duplicates",
            format!(
                "{} extra {} · {}",
                text::thousands(duplicates.extra_medias),
                plural("copy", duplicates.extra_medias),
                text::bytes(duplicates.extra_size)
            ),
        );
    }
    row(
        "Last backup",
        match &stats.last_backup {
            Some(backup) => format!(
                "{} · {} · {}",
                backup.name,
                text::ago(backup.date, now),
                text::bytes(backup.size)
            ),
            None => "Never".to_owned(),
        },
    );
    row(
        "Stored by Redseat",
        format!(
            "{} database · {} thumbnails and caches",
            text::bytes(stats.server.database_size),
            text::bytes(stats.server.data_size)
        ),
    );
    rows
}

fn plural(word: &str, count: u64) -> String {
    if count == 1 {
        return word.to_owned();
    }
    match word {
        "series" => "series".to_owned(),
        "person" => "people".to_owned(),
        "media" => "medias".to_owned(),
        "copy" => "copies".to_owned(),
        _ => format!("{word}s"),
    }
}

// --- Deleting a library

/// Deleting a library: asks its name typed, like deleting a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibraryRemoval;

impl LibraryRemoval {
    pub const BUTTON: &str = "Delete library…";
    pub const CONFIRM: &str = "Delete";
    pub const WORKING: &str = "Deleting…";
    pub const FILES: &str = "Also delete the files";

    pub fn title(name: &str) -> String {
        format!("Delete “{}”?", name.trim())
    }

    pub fn description() -> &'static str {
        "Everything Redseat knows about it is deleted from the server: its medias, people, tags and faces. This can’t be undone."
    }

    /// Under the files switch.
    pub fn files_description(delete_files: bool) -> &'static str {
        if delete_files {
            "The files in its folder are deleted for good."
        } else {
            "The files stay in its folder."
        }
    }

    /// Whether the files switch applies: only a folder holds files.
    pub fn has_files(storage: Storage) -> bool {
        storage == Storage::Folder
    }

    pub fn name_prompt(name: &str) -> String {
        format!("Type “{}” to confirm", name.trim())
    }

    pub fn confirmed(name: &str, typed: &str) -> bool {
        typed.trim() == name.trim()
    }

    /// Once the server took it: the rest comes by `library-status` messages.
    pub fn started(name: &str) -> String {
        format!("“{}” is being deleted.", name.trim())
    }

    /// Why it could not be deleted: only a server admin can.
    pub fn failure(error: &Error) -> String {
        if error.kind() == crate::ErrorKind::Forbidden {
            return "Couldn’t delete the library: only the server's admins can delete a library."
                .to_owned();
        }
        failure("delete the library", error)
    }
}

// --- A new library

/// The "New Library" page, as typed.
#[derive(Debug, Clone, PartialEq)]
pub struct NewLibrary {
    pub name: String,
    pub kind: LibraryType,
    pub storage: Storage,
    /// The folder, or an IPTV library's playlist URL.
    pub root: String,
    /// The server hides its files from their storage ([`ENCRYPTION_DESCRIPTION`]).
    pub protect: bool,
}

impl Default for NewLibrary {
    fn default() -> Self {
        NewLibrary {
            name: String::new(),
            kind: LibraryType::Photos,
            storage: Storage::Folder,
            root: String::new(),
            protect: false,
        }
    }
}

/// What a new library can hold, in the menu's order.
pub const NEW_KINDS: [LibraryType; 5] = [
    LibraryType::Photos,
    LibraryType::Movies,
    LibraryType::Shows,
    LibraryType::Books,
    LibraryType::Iptv,
];

impl NewLibrary {
    /// The storage it gets: an IPTV library is always virtual.
    pub fn storage(&self) -> Storage {
        if self.kind == LibraryType::Iptv {
            Storage::Virtual
        } else {
            self.storage
        }
    }

    /// Whether it asks a folder or a playlist URL.
    pub fn has_root(&self) -> bool {
        has_root(&self.kind, self.storage())
    }

    pub fn name_error(&self) -> Option<&'static str> {
        self.name.trim().is_empty().then_some("Enter a name.")
    }

    pub fn root_error(&self) -> Option<&'static str> {
        if !self.has_root() || !self.root.trim().is_empty() {
            return None;
        }
        Some(if self.kind == LibraryType::Iptv {
            "Enter the playlist URL."
        } else {
            "Enter the folder on the server."
        })
    }

    /// Whether its files can be protected: a virtual library has none.
    pub fn can_protect(&self) -> bool {
        self.storage() != Storage::Virtual
    }

    pub fn is_valid(&self) -> bool {
        self.name_error().is_none() && self.root_error().is_none()
    }

    /// The library to create. An error only when this device gives no random numbers.
    pub fn request(&self) -> crate::Result<ServerLibraryForAdd> {
        // The server makes its own key: a password only says that it is to.
        let password = match self.protect && self.can_protect() {
            true => Some(crate::app::backups::new_password().ok_or_else(|| {
                Error::transport("this device gives no random numbers to protect the library")
            })?),
            false => None,
        };
        Ok(ServerLibraryForAdd {
            name: self.name.trim().to_owned(),
            source: self.storage().source().to_owned(),
            root: self.has_root().then(|| self.root.trim().to_owned()),
            settings: ServerLibrarySettings::default(),
            kind: self.kind.clone(),
            password,
            ..Default::default()
        })
    }

    /// Why it could not be created.
    pub fn failure(error: &Error) -> String {
        let reason = match (error.kind(), error.status()) {
            (crate::ErrorKind::Network | crate::ErrorKind::Timeout, _) => {
                "the server can’t be reached.".to_owned()
            }
            (crate::ErrorKind::Forbidden | crate::ErrorKind::Unauthorized, _) => {
                "only the server's admins can create a library.".to_owned()
            }
            _ => error.to_string(),
        };
        format!("Couldn’t create the library: {reason}")
    }

    pub fn created(name: &str) -> String {
        format!("“{}” was created.", name.trim())
    }
}
