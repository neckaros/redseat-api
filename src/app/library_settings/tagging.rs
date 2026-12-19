//! The AI tags of a library's page: its image classification models and the
//! server's background tagging pass (the server's `docs/TAGGING.md`, "The tagging
//! pass"). What each assigned model says ([`ModelView`]: badge, counts, what goes
//! on, its buttons), the last `tagging_progress` event of each model
//! ([`TaggingPasses`]), the library's buttons ([`TaggingView::actions`]), the models
//! that could be assigned ([`OtherModel`], from the server's plugins, which only its
//! admins read) and the wording of the changes that ask first ([`RetagAll`],
//! [`RemoveTags`], [`Assign`]).
//!
//! A library's admin starts passes, tags older medias, tags medias again and removes
//! a model's tags: their failures are worded by [`super::failure`]. Assigning a
//! model and taking it off change its plugin (`PATCH /plugins/:id`), which only the
//! server's admins do: their failures are worded by [`crate::app::plugins::failure`]
//! ([`Assign::failure`], [`take_off_failure`]), where a 403 means a server admin and a
//! 404 the plugin.
//!
//! The server keys a model by its plugin path, not its row: a library has a model
//! once per path, and two rows of one path are the same model.

use std::time::Duration;

use rs_plugin_common_interfaces::PluginType;

use super::Tone;
use crate::Error;
use crate::app::text;
use crate::types::library::LibraryType;
use crate::types::plugin::{Plugin, PluginForUpdate};
use crate::types::tagging::{
    MediaTaggingModelStatus, MediaTaggingProcessResult, MediaTaggingProcessStatus,
    MediaTaggingStatus, TaggingModelState, TaggingPassState, TaggingProgressMessage,
};

#[cfg(test)]
mod tests;

/// The group's title.
pub const TITLE: &str = "AI tags";

/// What the group says under its title.
pub const DESCRIPTION: &str = "Image classification models tag the library's photos and videos. A model tags the medias added while it is assigned; a background pass tags the others.";

/// How often the counts are read again while a pass runs (the events say how the
/// pass goes, not the library's counts).
pub const REFRESH: Duration = Duration::from_secs(10);

/// The prefix of the built-in models' plugin paths (`tagger:wd-v3`).
const BUILTIN: &str = "tagger:";

/// Whether the library has AI tags: not IPTV channels.
pub fn applies(kind: &LibraryType) -> bool {
    *kind != LibraryType::Iptv
}

/// Why its medias can't be tagged, when they can't: the server skips a library
/// encrypted on the user's devices (`crypt`).
pub fn unavailable(crypt: bool) -> Option<&'static str> {
    crypt.then_some(
        "Not available: this library is encrypted on your devices, so the server cannot read its files.",
    )
}

/// Whether a plugin path is one of the server's built-in models.
pub fn is_builtin(path: &str) -> bool {
    path.starts_with(BUILTIN)
}

/// Whether a plugin is an image classification model.
pub fn is_model(plugin: &Plugin) -> bool {
    plugin
        .capabilities
        .contains(&PluginType::ImageClassification)
}

// --- Passes

/// The last `tagging_progress` event of each model of one library.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaggingPasses(Vec<TaggingProgressMessage>);

impl TaggingPasses {
    /// Keeps `pass` as its model's last.
    pub fn apply(&mut self, pass: TaggingProgressMessage) {
        match self.0.iter_mut().find(|known| known.model == pass.model) {
            Some(known) => *known = pass,
            None => self.0.push(pass),
        }
    }

    /// The last event of the model at `path`.
    pub fn of(&self, path: &str) -> Option<&TaggingProgressMessage> {
        self.0.iter().find(|pass| pass.model == path)
    }

    /// Whether a pass of a model of the library is under way.
    pub fn active(&self) -> bool {
        self.0.iter().any(|pass| is_active(pass.state))
    }

    /// Whether an event calls for the counts again: a pass that ended, or
    /// `last_read` long enough ago ([`REFRESH`]).
    pub fn reads_again(pass: &TaggingProgressMessage, last_read: Duration) -> bool {
        !is_active(pass.state) || last_read >= REFRESH
    }
}

fn is_active(state: TaggingPassState) -> bool {
    matches!(state, TaggingPassState::Started | TaggingPassState::Running)
}

// --- The library

/// The AI tags of a library: its status as last read, the passes' events, and the
/// server's plugins when the user is one of its admins.
#[derive(Debug, Clone, Copy)]
pub struct TaggingView<'a> {
    pub library: &'a str,
    pub status: Option<&'a MediaTaggingStatus>,
    pub passes: &'a TaggingPasses,
    /// The server's plugins; `None` when they were not read (the user is not one of
    /// its admins, who alone assign models).
    pub plugins: Option<&'a [Plugin]>,
}

/// The library's buttons that apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaggingActions {
    /// "Tag now": medias wait and no pass runs on the library.
    pub tag_now: bool,
    /// "Retry failed": medias were given up on.
    pub retry_failed: bool,
}

impl<'a> TaggingView<'a> {
    /// The models assigned to the library, as the server orders them.
    pub fn models(&self) -> Vec<ModelView<'a>> {
        let passes = self.passes;
        (self.status.iter())
            .flat_map(|status| status.models.iter())
            .map(|model| ModelView {
                status: model,
                pass: passes.of(&model.path),
                running: self.status.is_some_and(|status| status.running),
                server_admin: self.plugins.is_some(),
            })
            .collect()
    }

    /// What shows without an assigned model.
    pub fn empty(&self) -> Option<&'static str> {
        let status = self.status?;
        if !status.models.is_empty() {
            return None;
        }
        Some(match self.plugins {
            None => "No model tags this library yet. A server admin can assign one.",
            Some(_) if self.other_models().is_empty() => "No model tags this library yet.",
            Some(_) => "No model tags this library yet. Assign one below.",
        })
    }

    pub fn actions(&self) -> TaggingActions {
        let Some(status) = self.status else {
            return TaggingActions::default();
        };
        let counts = || status.models.iter().map(|model| &model.counts);
        TaggingActions {
            tag_now: !self.passes.active() && counts().any(|counts| counts.pending > 0),
            retry_failed: counts().any(|counts| counts.failed > 0),
        }
    }

    /// The image classification models of the server not assigned to the library:
    /// installed ones first, each by name. Empty when the plugins were not read.
    ///
    /// A plugin is assigned when the library's status lists its row or its path, or
    /// when any plugin of its path has the library: the server keys a model by its
    /// path (a built-in listed not installed, id = path, beside its installed row; two
    /// rows of one file installed by hand).
    pub fn other_models(&self) -> Vec<OtherModel<'a>> {
        let plugins = self.plugins.unwrap_or_default();
        let assigned_models = || (self.status.iter()).flat_map(|status| status.models.iter());
        let assigned = |plugin: &Plugin| {
            assigned_models().any(|model| model.plugin == plugin.id || model.path == plugin.path)
                || (plugins.iter())
                    .filter(|other| other.path == plugin.path)
                    .any(|other| other.libraries.iter().any(|id| id == self.library))
        };
        let mut models: Vec<_> = (plugins.iter())
            .filter(|plugin| is_model(plugin) && !assigned(plugin))
            .map(|plugin| OtherModel { plugin })
            .collect();
        models.sort_by_key(|model| (!model.plugin.installed, model.plugin.name.to_lowercase()));
        models
    }
}

/// What to say after "Tag now": a pass already running takes this library next.
pub fn process_notice(result: &MediaTaggingProcessResult) -> Option<&'static str> {
    (result.status == MediaTaggingProcessStatus::AlreadyRunning)
        .then_some("A pass is already running on the server. This library is next.")
}

// --- An assigned model

/// One model assigned to the library, with the last event of its pass.
#[derive(Debug, Clone, Copy)]
pub struct ModelView<'a> {
    pub status: &'a MediaTaggingModelStatus,
    pub pass: Option<&'a TaggingProgressMessage>,
    /// A pass runs on the server, for any library.
    pub running: bool,
    /// The user is one of the server's admins (its plugins were read), who alone
    /// take a model off.
    pub server_admin: bool,
}

/// A model's buttons that apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelActions {
    /// "Also tag older medias": the model has a start date.
    pub tag_older: bool,
    /// "Tag N medias again": medias an older version of the model tagged.
    pub retag_outdated: bool,
    /// "Tag all again…": the model tagged medias, not all of them outdated
    /// (otherwise "Tag N medias again" does the same).
    pub retag_all: bool,
    /// "Take off": the user is one of the server's admins.
    pub take_off: bool,
}

impl ModelView<'_> {
    fn builtin(&self) -> bool {
        is_builtin(&self.status.path)
    }

    fn active_pass(&self) -> Option<&TaggingProgressMessage> {
        self.pass.filter(|pass| is_active(pass.state))
    }

    /// Its version: a built-in's id of its files, or "Installed by hand".
    pub fn version(&self) -> String {
        if self.status.version == "custom" {
            "Installed by hand".to_owned()
        } else {
            format!("Version {}", self.status.version)
        }
    }

    /// The badge beside its name.
    pub fn badge(&self) -> (&'static str, Tone) {
        match self.active_pass().map(|pass| pass.state) {
            Some(TaggingPassState::Started) => return ("Starting", Tone::Info),
            Some(_) => return ("Tagging", Tone::Info),
            None => {}
        }
        match self.status.model {
            TaggingModelState::Downloading => return ("Downloading model", Tone::Info),
            TaggingModelState::Missing if self.builtin() => {
                return ("Not downloaded", Tone::Muted);
            }
            TaggingModelState::Missing => return ("Model file missing", Tone::Danger),
            TaggingModelState::Available => {}
        }
        match self.pass.map(|pass| pass.state) {
            Some(TaggingPassState::Failed) => ("Failed", Tone::Danger),
            _ if self.status.counts.pending == 0 => ("Up to date", Tone::Success),
            _ => ("Waiting", Tone::Muted),
        }
    }

    /// "9,000 of 12,000 tagged · 48 pending · 2 failed".
    pub fn counts(&self) -> String {
        let counts = &self.status.counts;
        let mut parts = vec![format!(
            "{} of {} tagged",
            text::thousands(counts.done),
            text::thousands(counts.total)
        )];
        if counts.pending > 0 {
            parts.push(format!("{} pending", text::thousands(counts.pending)));
        }
        if counts.failed > 0 {
            parts.push(format!("{} failed", text::thousands(counts.failed)));
        }
        parts.join(" · ")
    }

    /// The share tagged, from 0 to 1.
    pub fn progress(&self) -> Option<f64> {
        let counts = &self.status.counts;
        (counts.total > 0).then(|| (counts.done as f64 / counts.total as f64).min(1.))
    }

    /// What goes on, under the counts.
    pub fn detail(&self) -> Option<String> {
        if let Some(pass) = self.active_pass() {
            return Some(if pass.state == TaggingPassState::Started {
                "Loading the model…".to_owned()
            } else {
                format!(
                    "This pass: {} of {} processed",
                    text::thousands(pass.processed),
                    text::thousands(pass.total)
                )
            });
        }
        match self.status.model {
            TaggingModelState::Downloading => {
                return Some("The model is downloading. Its medias wait for it.".to_owned());
            }
            TaggingModelState::Missing if self.builtin() => {
                return Some("Downloaded the first time a media needs it.".to_owned());
            }
            TaggingModelState::Missing => {
                return Some(
                    "Its model file or tag list is gone from the server's plugins folder."
                        .to_owned(),
                );
            }
            TaggingModelState::Available => {}
        }
        match self.pass.map(|pass| pass.state) {
            Some(TaggingPassState::Failed) => {
                return Some(
                    "The last pass could not run. The reason is in the server log.".to_owned(),
                );
            }
            Some(TaggingPassState::Interrupted) if self.status.counts.pending > 0 => {
                return Some(
                    "The last pass stopped after repeated failures. A later pass carries on."
                        .to_owned(),
                );
            }
            Some(TaggingPassState::Interrupted) if self.status.counts.failed > 0 => {
                return Some(
                    "The last pass stopped after repeated failures. Retry failed tags the medias it gave up on."
                        .to_owned(),
                );
            }
            _ => {}
        }
        (self.status.counts.pending > 0).then(|| {
            if self.running {
                "A pass is running on the server. These medias come next.".to_owned()
            } else {
                "The next pass starts within 10 minutes.".to_owned()
            }
        })
    }

    /// The medias left alone, added before its start date: "Only medias added
    /// since Mar 3, 2027 are tagged: 2,950 older ones are not.". The date is the
    /// user's, `utc_offset` seconds east of UTC (with feature `local-time`,
    /// [`filter::local_utc_offset`](crate::app::filter)).
    pub fn older(&self, utc_offset: i32) -> Option<String> {
        let start = self.status.start?;
        let skipped = self.status.counts.skipped;
        let day = text::day(start.saturating_add(i64::from(utc_offset) * 1000));
        let since = format!("Only medias added since {day} are tagged");
        Some(match skipped {
            0 => format!("{since}."),
            1 => format!("{since}: 1 older one is not."),
            n => format!("{since}: {} older ones are not.", text::thousands(n)),
        })
    }

    /// The medias an older version of the model tagged: "120 medias were tagged by
    /// an older version of the model.".
    pub fn outdated(&self) -> Option<String> {
        match self.status.counts.outdated {
            0 => None,
            1 => Some("1 media was tagged by an older version of the model.".to_owned()),
            n => Some(format!(
                "{} medias were tagged by an older version of the model.",
                text::thousands(n)
            )),
        }
    }

    /// The button that tags the outdated medias again: "Tag 120 medias again".
    pub fn retag_label(&self) -> String {
        match self.status.counts.outdated {
            1 => "Tag 1 media again".to_owned(),
            n => format!("Tag {} medias again", text::thousands(n)),
        }
    }

    pub fn actions(&self) -> ModelActions {
        let counts = &self.status.counts;
        ModelActions {
            tag_older: self.status.start.is_some(),
            retag_outdated: counts.outdated > 0,
            retag_all: counts.done > counts.outdated,
            take_off: self.server_admin,
        }
    }
}

/// "Also tag older medias".
pub const TAG_OLDER: &str = "Also tag older medias";

/// "Tag all again…", which asks first ([`RetagAll`]).
pub const RETAG_ALL: &str = "Tag all again…";

/// Taking a model off the library: its tags stay.
pub const TAKE_OFF: &str = "Take off";

/// Under Take off.
pub const TAKE_OFF_DESCRIPTION: &str =
    "It stops tagging this library. The tags it gave stay, until you remove them.";

/// Why an assigned model's tags can't be removed.
pub const TAKE_OFF_FIRST: &str = "Take the model off this library first, then remove its tags.";

/// Once a model is taken off: where its tags can be removed now.
pub fn taken_off(model: &str, library: &str) -> String {
    format!("“{model}” no longer tags “{library}”. Its tags stay: remove them under Other models.")
}

/// Taking a model off the library: a change of its plugin.
pub fn take_off(library: &str) -> PluginForUpdate {
    crate::app::plugins::remove_library(library)
}

/// For [`take_off_failure`].
pub const TAKE_OFF_ACTION: &str = "take the model off";

/// Why the model could not be taken off: a change of its plugin, so a 403 means
/// only the server's admins can, and a 404 that the plugin is gone.
pub fn take_off_failure(error: &Error) -> String {
    crate::app::plugins::failure(TAKE_OFF_ACTION, error)
}

/// For [`super::failure`]: "tag the older medias".
pub const TAG_OLDER_ACTION: &str = "tag the older medias";

/// For [`super::failure`].
pub const RETAG_ACTION: &str = "tag the medias again";

/// Tagging every media a model tagged again: asks first, it can take hours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetagAll;

impl RetagAll {
    pub const CONFIRM: &str = "Tag again";

    pub fn title(model: &str) -> String {
        format!("Tag every media again with “{model}”?")
    }

    /// `done`: the medias the model tagged.
    pub fn description(done: u64) -> String {
        let medias = match done {
            1 => "the media".to_owned(),
            n => format!("the {} medias", text::thousands(n)),
        };
        format!(
            "The model tags {medias} it tagged again, in the background. On a large library this can take hours."
        )
    }
}

// --- Removing a model's tags

/// Removing the tags a model gave in a library: asks first, it deletes tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoveTags;

impl RemoveTags {
    pub const BUTTON: &str = "Remove its tags…";
    pub const CONFIRM: &str = "Remove tags";
    pub const ACTION: &str = "remove the tags";

    pub fn title(model: &str, library: &str) -> String {
        format!("Remove the tags of “{model}” from “{library}”?")
    }

    pub const DESCRIPTION: &str = "The tags this model gave to the library's medias are deleted, and the AI tags left without medias. Tags added by hand, or that someone edited, stay. This can’t be undone.";

    pub fn done(model: &str) -> String {
        format!("The tags of “{model}” were removed.")
    }

    /// Why the tags could not be removed: a 409 is the server refusing while the
    /// model is still assigned to the library.
    pub fn failure(error: &Error) -> String {
        if error.status() == Some(409) {
            return format!(
                "Couldn’t {}: {}",
                Self::ACTION,
                lowercase_first(TAKE_OFF_FIRST)
            );
        }
        super::failure(Self::ACTION, error)
    }
}

fn lowercase_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

// --- Models to assign

/// An image classification model of the server not assigned to the library.
#[derive(Debug, Clone, Copy)]
pub struct OtherModel<'a> {
    pub plugin: &'a Plugin,
}

impl OtherModel<'_> {
    /// A built-in model with no plugin row yet: installed as it is assigned.
    pub fn needs_install(&self) -> bool {
        !self.plugin.installed
    }

    /// Its tags can be removed: only an installed model has a plugin id to remove
    /// them by.
    pub fn removes_tags(&self) -> bool {
        self.plugin.installed
    }

    /// Its badge: "Built-in" or "Installed by hand", and whether installed.
    pub fn badge(&self) -> (&'static str, Tone) {
        match (is_builtin(&self.plugin.path), self.plugin.installed) {
            (true, false) => ("Built-in, not installed", Tone::Muted),
            (true, true) => ("Built-in", Tone::Muted),
            (false, true) => ("Installed by hand", Tone::Muted),
            (false, false) => ("Not installed", Tone::Muted),
        }
    }

    /// Its button, which asks the "Only new medias" choice ([`Assign`]).
    pub fn assign_button(&self) -> &'static str {
        if self.needs_install() {
            "Install and assign…"
        } else {
            "Assign…"
        }
    }
}

/// Assigning a model to the library: the "Only new medias" choice, made once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Assign;

impl Assign {
    pub const ONLY_NEW: &str = "Only new medias";
    pub const CONFIRM: &str = "Assign";
    pub const INSTALL_CONFIRM: &str = "Install and assign";
    pub const ACTION: &str = "assign the model";

    pub fn title(model: &str, library: &str) -> String {
        format!("Tag “{library}” with “{model}”?")
    }

    /// What the model does once assigned. A built-in's description already says
    /// it downloads ("Built in: downloads N MB on first use."); one without a
    /// description says it here.
    pub fn description(plugin: &Plugin) -> String {
        let description = plugin.description.trim();
        if description.is_empty() && is_builtin(&plugin.path) {
            return "The model is downloaded the first time a media needs it.".to_owned();
        }
        description.to_owned()
    }

    /// Under the "Only new medias" checkbox.
    pub fn only_new_description(only_new: bool) -> &'static str {
        if only_new {
            "Only the medias added from now on are tagged."
        } else {
            "Every media of the library gets tagged, in the background."
        }
    }

    /// The change of the model's plugin.
    pub fn update(library: &str, only_new: bool) -> PluginForUpdate {
        PluginForUpdate {
            only_new_medias: only_new,
            ..crate::app::plugins::add_library(library)
        }
    }

    pub fn done(model: &str, library: &str) -> String {
        format!("“{model}” now tags “{library}”.")
    }

    /// Why the model could not be installed or assigned: a change of the server's
    /// plugins, so a 403 means only its admins can, and a 404 that the plugin is gone.
    pub fn failure(error: &Error) -> String {
        crate::app::plugins::failure(Self::ACTION, error)
    }
}
