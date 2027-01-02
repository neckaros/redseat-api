//! Managing a model's tags in a library (the server's `docs/TAGGING.md`, "Managing a
//! model's tags"): the tags of the library holding a model's ids, by tab
//! ([`Tab`], with their counts), each row's state and action ([`ModelTagRow`],
//! [`RowAction`], with the confirmation that tells what happens), and giving the
//! model the choices people made on another model's tags ([`copy_sources`],
//! [`CopyPreview`]).
//!
//! The calls are [`crate::LibraryApi::model_tags`], [`crate::LibraryApi::move_model_tag`]
//! (Merge into, Move to and Attach to: the server merges the model's own tag, else
//! moves the id), [`crate::LibraryApi::update_tag`] with
//! [`crate::app::details::validate_tag`] (Validate) and
//! [`crate::LibraryApi::copy_model_tags`]. All of them need the library's admin role;
//! their failures are worded by [`failure`].

use std::time::Duration;

use super::Tone;
use crate::Error;
use crate::app::text;
use crate::types::plugin::Plugin;
use crate::types::tagging::{
    MediaTaggingStatus, ModelTag, ModelTagCopyItem, ModelTagCounts, ModelTagHolder, ModelTagState,
    ModelTagsCopyResult, ModelTagsQuery,
};

#[cfg(test)]
mod tests;

/// The button on a model's card that opens the dialog.
pub const MANAGE: &str = "Manage tags…";

/// The dialog's title: "Tags of “WD v3”".
pub fn title(model: &str) -> String {
    format!("Tags of “{model}”")
}

/// Under the title.
pub const DESCRIPTION: &str = "The tags of this library holding the model's ids. Merge a model's tag into one of yours, or move an id to another tag: the model's next predictions go there.";

/// The search field's placeholder.
pub const SEARCH: &str = "Search tags";

/// How long the search waits after the last key before asking the server.
pub const SEARCH_DELAY: Duration = Duration::from_millis(300);

/// The rows asked for at a time.
pub const PAGE: u32 = 100;

/// The switch adding the model's ids no tag holds.
pub const SHOW_ALL: &str = "Show all of the model's tags";

/// Under [`SHOW_ALL`].
pub const SHOW_ALL_DESCRIPTION: &str =
    "Also lists the tags of the model's list that no tag of the library holds yet.";

/// When the server can't read the model's tag list ([`crate::types::tagging::ModelTagsPage::list_available`]).
pub const LIST_UNAVAILABLE: &str = "The server can’t read this model’s tag list: the tags show by the name they have in the library, and the model’s other tags can’t be listed.";

// --- Tabs

/// A tab of the list: every row, or the rows of one state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tab {
    All,
    Generated,
    Validated,
    Merged,
    /// Only with [`SHOW_ALL`] on.
    Absent,
}

impl Tab {
    /// The tabs shown: Absent only when the model's whole list is asked for.
    pub fn tabs(show_all: bool) -> Vec<Tab> {
        let mut tabs = vec![Tab::All, Tab::Generated, Tab::Validated, Tab::Merged];
        if show_all {
            tabs.push(Tab::Absent);
        }
        tabs
    }

    /// The tab to show once [`SHOW_ALL`] changes: Absent goes away with it.
    pub fn keep(self, show_all: bool) -> Tab {
        if self == Tab::Absent && !show_all {
            Tab::All
        } else {
            self
        }
    }

    /// The state its rows have; `None` for All.
    pub fn state(self) -> Option<ModelTagState> {
        match self {
            Tab::All => None,
            Tab::Generated => Some(ModelTagState::Generated),
            Tab::Validated => Some(ModelTagState::Validated),
            Tab::Merged => Some(ModelTagState::Merged),
            Tab::Absent => Some(ModelTagState::Absent),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Tab::All => "All",
            Tab::Generated => "Generated",
            Tab::Validated => "Validated",
            Tab::Merged => "Merged",
            Tab::Absent => "Absent",
        }
    }

    /// Its rows, by the server's counts (the search applied, not the tab).
    pub fn count(self, counts: &ModelTagCounts, show_all: bool) -> u64 {
        let absent = if show_all { counts.absent } else { 0 };
        match self {
            Tab::All => counts.generated + counts.validated + counts.merged + absent,
            Tab::Generated => counts.generated,
            Tab::Validated => counts.validated,
            Tab::Merged => counts.merged,
            Tab::Absent => absent,
        }
    }

    /// "Generated 1,200"; the name alone before the counts are read.
    pub fn label(self, counts: Option<&ModelTagCounts>, show_all: bool) -> String {
        match counts {
            Some(counts) => format!(
                "{} {}",
                self.name(),
                text::thousands(self.count(counts, show_all))
            ),
            None => self.name().to_owned(),
        }
    }

    /// What the list says without rows.
    pub fn empty(self, search: &str) -> String {
        let search = search.trim();
        if !search.is_empty() {
            return format!("No tag matches “{search}”.");
        }
        match self {
            Tab::All => "No tag of this library holds the model’s ids.",
            Tab::Generated => "No tag the model made is left untouched.",
            Tab::Validated => "No tag the model made was validated yet.",
            Tab::Merged => "None of the model’s ids is in one of your tags yet.",
            Tab::Absent => "Every tag of the model’s list is in the library.",
        }
        .to_owned()
    }
}

/// The query of a page: the search, the tab, the switch and where the page starts.
pub fn query(search: &str, tab: Tab, show_all: bool, offset: u32) -> ModelTagsQuery {
    let search = search.trim();
    ModelTagsQuery {
        q: (!search.is_empty()).then(|| search.to_owned()),
        state: tab.state(),
        all: show_all,
        offset: (offset > 0).then_some(offset),
        limit: Some(PAGE),
    }
}

/// Where the next page starts, when there is one: `loaded` rows of `total`.
pub fn next_offset(loaded: usize, total: u64) -> Option<u32> {
    let loaded = u32::try_from(loaded).ok()?;
    (u64::from(loaded) < total).then_some(loaded)
}

// --- Rows

/// One row of the list.
#[derive(Debug, Clone, Copy)]
pub struct ModelTagRow<'a> {
    pub tag: &'a ModelTag,
}

impl ModelTagRow<'_> {
    /// Its name in the model's tag list, else the holding tag's name, else the id.
    pub fn name(&self) -> &str {
        (self.tag.name.as_deref())
            .or(self.tag.tag.as_ref().map(|holder| holder.name.as_str()))
            .unwrap_or(&self.tag.id)
    }

    /// The model's id ("wd-v3:444"), shown small.
    pub fn id(&self) -> &str {
        &self.tag.id
    }

    /// The medias of the holding tag: "12 medias"; `None` when absent.
    pub fn medias(&self) -> Option<String> {
        self.tag.tag.as_ref()?;
        Some(medias(self.tag.medias))
    }

    /// The state badge: "Generated", "Validated", "In /people/Hair", "Not in the
    /// library".
    pub fn state(&self) -> (String, Tone) {
        match self.tag.state {
            ModelTagState::Generated => ("Generated".to_owned(), Tone::Info),
            ModelTagState::Validated => ("Validated".to_owned(), Tone::Success),
            ModelTagState::Merged => match &self.tag.tag {
                Some(holder) => (format!("In {}", holder_path(holder)), Tone::Muted),
                None => ("Merged".to_owned(), Tone::Muted),
            },
            ModelTagState::Absent => ("Not in the library".to_owned(), Tone::Muted),
        }
    }

    /// The row's buttons: Validate for a tag the model made; Merge into for one it made
    /// (validated or not) when moving the id merges that tag, its medias following
    /// (`ModelTag::merges`), else Move to (only the id moves); Move to for an id in one
    /// of the user's tags; Attach to for an id no tag holds.
    pub fn actions(&self) -> Vec<RowAction> {
        let onward = if self.tag.merges {
            RowAction::Merge
        } else {
            RowAction::Move
        };
        match self.tag.state {
            ModelTagState::Generated => vec![RowAction::Validate, onward],
            ModelTagState::Validated => vec![onward],
            ModelTagState::Merged => vec![RowAction::Move],
            ModelTagState::Absent => vec![RowAction::Attach],
        }
    }

    /// The tags a picker leaves out: the one holding the id already.
    pub fn skip(&self) -> Vec<&str> {
        self.tag
            .tag
            .iter()
            .map(|holder| holder.id.as_str())
            .collect()
    }
}

/// "1 media", "12 medias", "No medias".
fn medias(count: u64) -> String {
    match count {
        0 => "No medias".to_owned(),
        1 => "1 media".to_owned(),
        n => format!("{} medias", text::thousands(n)),
    }
}

/// A tag's whole path: "/people/Hair"; a tag at the root by its name alone.
pub fn holder_path(holder: &ModelTagHolder) -> String {
    let folder = holder.path.trim_end_matches('/');
    if folder.is_empty() {
        holder.name.clone()
    } else {
        format!("{folder}/{}", holder.name)
    }
}

/// What a row's button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowAction {
    /// The model's tag becomes the user's, where it is (a tag update, `generated:
    /// false`, [`crate::app::details::validate_tag`]). No confirmation.
    Validate,
    /// The model's own tag merged into a tag the user picks: its medias follow.
    Merge,
    /// The id moved from one of the user's tags to another: the medias stay.
    Move,
    /// An id no tag holds given to a tag the user picks.
    Attach,
}

impl RowAction {
    pub fn label(self) -> &'static str {
        match self {
            RowAction::Validate => "Validate",
            RowAction::Merge => "Merge into…",
            RowAction::Move => "Move to…",
            RowAction::Attach => "Attach to…",
        }
    }

    /// Whether the user picks a tag first (with the details' tag picker,
    /// [`crate::app::details::tag_choices`]).
    pub fn picks(self) -> bool {
        self != RowAction::Validate
    }

    /// The picker's title: "Merge “long hair” into…", "Move “cat” to…", "Attach
    /// “dog” to…" (its placeholder: [`crate::app::details::TAG_PICKER_PLACEHOLDER`]).
    pub fn pick_title(self, row: &ModelTagRow) -> String {
        let name = row.name();
        match self {
            RowAction::Validate => format!("Validate “{name}”"),
            RowAction::Merge => format!("Merge “{name}” into…"),
            RowAction::Move => format!("Move “{name}” to…"),
            RowAction::Attach => format!("Attach “{name}” to…"),
        }
    }

    /// For [`failure`].
    pub fn action(self) -> &'static str {
        match self {
            RowAction::Validate => "validate the tag",
            RowAction::Merge => "merge the tag",
            RowAction::Move => "move the tag",
            RowAction::Attach => "attach the tag",
        }
    }

    /// The confirmation once a tag is picked (`into`, its name), telling what
    /// happens; `None` for Validate, which asks nothing.
    pub fn confirm(self, row: &ModelTagRow, into: &str) -> Option<Confirm> {
        let name = row.name();
        let next = format!("The model’s next predictions of “{name}” go to “{into}”.");
        let (title, description, button) = match self {
            RowAction::Validate => return None,
            RowAction::Merge => (
                format!("Merge “{name}” into “{into}”?"),
                format!(
                    "Its medias, other names and ids go to “{into}”, then “{name}” is deleted. {next}"
                ),
                "Merge",
            ),
            RowAction::Move => {
                let holder = (row.tag.tag.as_ref())
                    .map(|holder| holder.name.as_str())
                    .unwrap_or(name);
                (
                    format!("Move “{name}” to “{into}”?"),
                    format!("The medias already tagged “{holder}” stay as they are. {next}"),
                    "Move",
                )
            }
            RowAction::Attach => (
                format!("Attach “{name}” to “{into}”?"),
                format!("The medias already tagged “{into}” stay as they are. {next}"),
                "Attach",
            ),
        };
        Some(Confirm {
            title,
            description,
            button,
        })
    }

    /// What shows once done.
    pub fn done(self, row: &ModelTagRow, into: &str) -> String {
        let name = row.name();
        match self {
            RowAction::Validate => format!("“{name}” is validated."),
            RowAction::Merge => format!("“{name}” was merged into “{into}”."),
            RowAction::Move => format!("“{name}” was moved to “{into}”."),
            RowAction::Attach => format!("“{name}” was attached to “{into}”."),
        }
    }
}

/// A confirmation dialog's wording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirm {
    pub title: String,
    pub description: String,
    pub button: &'static str,
}

/// Why a change of a model's tags (or of a tag: a validation, a merge) failed, after
/// "Couldn’t {action}: ". A 400 or a 409 says what the server refused (a target it
/// won't take, the model's tag list it can't read), in its words; without words of the
/// server's, the usual wording.
pub fn failure(action: &str, error: &Error) -> String {
    let reason = match (error.kind(), error.status()) {
        (crate::ErrorKind::NotFound, _) => {
            Some("the tag or the model no longer exists.".to_owned())
        }
        (crate::ErrorKind::Transport, Some(400 | 409)) => {
            Some(server_words(error).unwrap_or_else(|| "the server refused it.".to_owned()))
        }
        _ => None,
    };
    match reason {
        Some(reason) => format!("Couldn’t {action}: {reason}"),
        None => super::failure(action, error),
    }
}

/// What the server says of a call it refused, to follow a colon: `None` when it says
/// nothing but the status.
pub(crate) fn server_words(error: &Error) -> Option<String> {
    let message = error.to_string();
    let message = message.trim();
    let status = error.status().map(|status| format!("HTTP {status}"));
    if message.is_empty() || Some(message) == status.as_deref() {
        return None;
    }
    let message = lowercase_first_word(message);
    Some(if message.ends_with('.') {
        message
    } else {
        format!("{message}.")
    })
}

/// `message` to follow a colon: its first word in lowercase when it is an ordinary
/// word ("The tag list…" → "the tag list…"); a name or an acronym stays as it is ("WD
/// v3…", "ONNX…", "I…").
fn lowercase_first_word(message: &str) -> String {
    let word = message.split_whitespace().next().unwrap_or_default();
    let mut letters = word.chars().filter(|c| c.is_alphabetic());
    let ordinary = match (letters.next(), letters.clone().next()) {
        (Some(first), Some(_)) => first.is_uppercase() && letters.all(char::is_lowercase),
        (Some(first), None) => first.is_uppercase() && first != 'I',
        (None, _) => false,
    };
    if !ordinary {
        return message.to_owned();
    }
    let mut chars = message.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

// --- Another model's choices

/// The button that gives the model another model's choices.
pub const COPY: &str = "Use another model’s choices…";

/// Under the copy dialog's title.
pub const COPY_DESCRIPTION: &str = "Your tags holding an id of the other model get this model’s id of the same name, so its predictions land on them too. Tags are matched by name only.";

/// The source picker's placeholder.
pub const COPY_PICK: &str = "Choose a model";

/// When no other model of the library has tags of a person's.
pub const COPY_NONE: &str = "No other model has tags you validated or merged in this library.";

/// A model whose choices can be copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopySource {
    /// Its plugin id, the copy's `from`.
    pub plugin: String,
    pub name: String,
    pub path: String,
}

impl CopySource {
    /// What the picker says of it, by its counts (`model_tags` with a limit of 1):
    /// "12 of your tags"; `None` when it has none of a person's (validated or merged),
    /// so nothing to copy.
    pub fn choices(counts: &ModelTagCounts) -> Option<String> {
        match counts.validated + counts.merged {
            0 => None,
            1 => Some("1 of your tags".to_owned()),
            n => Some(format!("{} of your tags", text::thousands(n))),
        }
    }
}

/// The models whose choices can be copied to the model `target` (its plugin id): the
/// models assigned to the library and, when the server's plugins were read (its
/// admins), the installed image classification models, each path once (the server
/// keys a model by its path), the target's path left out, by name. Ask each one's
/// counts to keep those with choices ([`CopySource::choices`]).
pub fn copy_sources(
    target: &str,
    status: Option<&MediaTaggingStatus>,
    plugins: Option<&[Plugin]>,
) -> Vec<CopySource> {
    let assigned = (status.iter()).flat_map(|status| status.models.iter());
    let installed = (plugins.unwrap_or_default().iter())
        .filter(|plugin| plugin.installed && super::tagging::is_model(plugin));
    let target_path = (assigned.clone())
        .find(|model| model.plugin == target)
        .map(|model| model.path.clone())
        .or_else(|| {
            (installed.clone())
                .find(|plugin| plugin.id == target)
                .map(|plugin| plugin.path.clone())
        });
    let mut sources: Vec<CopySource> = Vec::new();
    let candidates = (assigned.map(|model| CopySource {
        plugin: model.plugin.clone(),
        name: model.name.clone(),
        path: model.path.clone(),
    }))
    .chain(installed.map(|plugin| CopySource {
        plugin: plugin.id.clone(),
        name: plugin.name.clone(),
        path: plugin.path.clone(),
    }));
    for source in candidates {
        let target = source.plugin == target || Some(&source.path) == target_path.as_ref();
        if !target && !sources.iter().any(|known| known.path == source.path) {
            sources.push(source);
        }
    }
    sources.sort_by_cached_key(|source| source.name.to_lowercase());
    sources
}

/// A copy's answer, a dry run's before it is applied or the applied one's.
#[derive(Debug, Clone, Copy)]
pub struct CopyPreview<'a> {
    pub result: &'a ModelTagsCopyResult,
    /// The model the choices go to.
    pub target: &'a str,
    /// The model they come from.
    pub source: &'a str,
}

/// A list of a copy's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopySection {
    pub title: String,
    pub rows: Vec<CopyRow>,
}

/// One of the user's tags in a copy's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyRow {
    /// The tag's path ([`holder_path`]).
    pub tag: String,
    /// What happens to it.
    pub detail: String,
}

impl CopyPreview<'_> {
    pub const CONFIRM: &str = "Copy choices";
    pub const ACTION: &str = "copy the choices";

    pub fn title(source: &str, target: &str) -> String {
        format!("Use the choices made on “{source}” for “{target}”?")
    }

    /// The tags that get the target's id: copied, or with the target's own tag merged
    /// into them.
    fn gets(&self) -> usize {
        self.result.copied.len() + self.result.merged.len()
    }

    /// Whether there is nothing to apply.
    pub fn nothing(&self) -> bool {
        self.gets() == 0
    }

    /// "3 of your tags get WD v3’s id, 2 have no tag of that name in WD v3, 1
    /// conflict." (a dry run), "3 of your tags got WD v3’s id." (applied).
    pub fn summary(&self) -> String {
        let gets = self.gets();
        let target = self.target;
        if self.result.applied {
            return match gets {
                0 => "Nothing was copied.".to_owned(),
                1 => format!("1 of your tags got {target}’s id."),
                n => format!("{n} of your tags got {target}’s id."),
            };
        }
        let mut parts = vec![match gets {
            1 => format!("1 of your tags gets {target}’s id"),
            n => format!("{n} of your tags get {target}’s id"),
        }];
        match self.result.unmatched.len() {
            0 => {}
            1 => parts.push(format!("1 has no tag of that name in {target}")),
            n => parts.push(format!("{n} have no tag of that name in {target}")),
        }
        match self.result.conflicts.len() {
            0 => {}
            1 => parts.push("1 conflict".to_owned()),
            n => parts.push(format!("{n} conflicts")),
        }
        format!("{}.", parts.join(", "))
    }

    /// While the source model still tags the library: take it off first.
    pub fn warning(&self) -> Option<String> {
        self.result.source_assigned.then(|| {
            format!(
                "“{}” still tags this library. Take it off first: otherwise neither model replaces the other’s scores on the tags they share.",
                self.source
            )
        })
    }

    /// The lists, those with rows: tags that get the id, those whose model's tag is
    /// merged into them, the conflicts, those without a match.
    pub fn sections(&self) -> Vec<CopySection> {
        let name = |item: &ModelTagCopyItem| item.name.clone().unwrap_or_default();
        let target = self.target;
        let applied = self.result.applied;
        let section = |title: String,
                       items: &[ModelTagCopyItem],
                       detail: &dyn Fn(&ModelTagCopyItem) -> String| {
            CopySection {
                title,
                rows: (items.iter())
                    .map(|item| CopyRow {
                        tag: holder_path(&item.tag),
                        detail: detail(item),
                    })
                    .collect(),
            }
        };
        let (gets, merged) = if applied {
            ("Got the id", "Merged")
        } else {
            ("Get the id", "Merge")
        };
        let sections = [
            section(
                format!("{gets} ({})", self.result.copied.len()),
                &self.result.copied,
                &|item| format!("{target}’s “{}”", name(item)),
            ),
            section(
                format!("{merged} ({})", self.result.merged.len()),
                &self.result.merged,
                &|item| format!("{target}’s tag “{}” merged into it", name(item)),
            ),
            section(
                format!("Conflicts ({})", self.result.conflicts.len()),
                &self.result.conflicts,
                &|item| match &item.conflict_with {
                    Some(other) => {
                        format!("“{}” goes to {} instead", name(item), holder_path(other))
                    }
                    None => format!("“{}” goes to another tag instead", name(item)),
                },
            ),
            section(
                format!("No match ({})", self.result.unmatched.len()),
                &self.result.unmatched,
                &|item| match &item.name {
                    Some(tried) => format!("No tag named “{tried}” in {target}"),
                    None => format!("No name to look for in {target}"),
                },
            ),
        ];
        sections
            .into_iter()
            .filter(|s| !s.rows.is_empty())
            .collect()
    }
}
