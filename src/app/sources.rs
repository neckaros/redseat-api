//! Files of a movie or an episode found online by the library's sources (the server's
//! plugins), as the gallery apps show them: "Find more sources".
//!
//! [`Sources`] runs a search ([`Sources::new`]) and holds what it found, grouped by
//! source in the order they answer, each result with its name, size and quality
//! (`"4K Dolby Vision · Dolby Atmos"`, badges), the best one to try first
//! ([`SourcesView::best`], the gallery's ranking: video quality, then audio, cached
//! sources, channels, size), and more results of a source on demand
//! ([`Sources::more`]). A result plays at once without being kept
//! ([`Sources::play`]), or is added to the library: the server downloads it, or
//! prepares it in the background first ([`Sources::add`]). A source holding several
//! files has one picked: the episode's, or a movie's main video; else the user
//! chooses ([`SourceAction::ChooseFile`]).
//!
//! The app reads [`Sources::view`] and reads it again when the listener is called.
//! The rules, wording and tiers are the gallery's (`packages/core/src/utils/
//! source-ranking.ts` and `source-selection.ts`).

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures_util::StreamExt as _;

use super::ServerCopy;
use super::catalog::Playable;
use super::text;
use crate::error::{Error, Result};
use crate::library::LibraryApi;
use crate::mirror::runtime::{Task, spawn};
use crate::types::media::{FileEpisode, Media};
use rs_plugin_common_interfaces::lookup::{RsLookupMatchType, SseLookupSearchEvent};
use rs_plugin_common_interfaces::request::{
    RsGroupDownload, RsRequest, RsRequestFiles, RsRequestStatus,
};

/// A video's quality class, best first in the default order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoTier {
    DolbyVision4k,
    Hdr4k,
    Uhd4k,
    Fhd1080p,
    Remux4k,
    Remux1080p,
    Hd720p,
    Sd,
    Unknown,
}

impl VideoTier {
    /// The default order: 4K Dolby Vision first, disc copies after the usual 1080p.
    pub const DEFAULT_ORDER: [VideoTier; 9] = [
        VideoTier::DolbyVision4k,
        VideoTier::Hdr4k,
        VideoTier::Uhd4k,
        VideoTier::Fhd1080p,
        VideoTier::Remux4k,
        VideoTier::Remux1080p,
        VideoTier::Hd720p,
        VideoTier::Sd,
        VideoTier::Unknown,
    ];

    pub fn label(self) -> &'static str {
        match self {
            VideoTier::DolbyVision4k => "4K Dolby Vision",
            VideoTier::Hdr4k => "4K HDR",
            VideoTier::Uhd4k => "4K",
            VideoTier::Remux4k => "4K Remux",
            VideoTier::Remux1080p => "1080p Remux",
            VideoTier::Fhd1080p => "1080p",
            VideoTier::Hd720p => "720p",
            VideoTier::Sd => "SD",
            VideoTier::Unknown => "Unknown resolution",
        }
    }

    fn rank(self) -> usize {
        (Self::DEFAULT_ORDER.iter())
            .position(|tier| *tier == self)
            .unwrap_or(usize::MAX)
    }
}

/// An audio format class, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AudioTier {
    Atmos,
    DtsX,
    TrueHd,
    DtsHd,
    Dts,
    DolbyDigitalPlus,
    DolbyDigital,
    Aac,
    Other,
}

impl AudioTier {
    pub fn label(self) -> &'static str {
        match self {
            AudioTier::Atmos => "Dolby Atmos",
            AudioTier::DtsX => "DTS:X",
            AudioTier::TrueHd => "Dolby TrueHD",
            AudioTier::DtsHd => "DTS-HD MA",
            AudioTier::Dts => "DTS",
            AudioTier::DolbyDigitalPlus => "Dolby Digital Plus",
            AudioTier::DolbyDigital => "Dolby Digital",
            AudioTier::Aac => "AAC",
            AudioTier::Other => "Other or unknown",
        }
    }

    /// A badge's short words.
    fn badge(self) -> Option<&'static str> {
        Some(match self {
            AudioTier::Atmos => "Atmos",
            AudioTier::DtsX => "DTS:X",
            AudioTier::TrueHd => "TrueHD",
            AudioTier::DtsHd => "DTS-HD MA",
            AudioTier::Dts => "DTS",
            AudioTier::DolbyDigitalPlus => "DD+",
            AudioTier::DolbyDigital => "DD",
            AudioTier::Aac => "AAC",
            AudioTier::Other => return None,
        })
    }
}

/// What a result offers now.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceAction {
    /// Play and Add to Library.
    Idle,
    /// Working on it: "Opening…", "Checking the source…", "Adding to your library…".
    Working(String),
    /// Several files: pick one, then Play or Add again with it.
    ChooseFile(Vec<SourceFile>),
    /// Only the server can read it: add it to the library to watch it.
    AddToWatch,
    /// Added: the server downloads it and the file joins the title.
    Added,
    /// The server prepares it in the background; it joins the library when ready.
    Preparing,
    Failed(String),
}

/// A file of a source holding several.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceFile {
    pub name: String,
    /// "1.4 GB · 1080p"
    pub details: String,
    /// It is the episode's video.
    pub matches: bool,
}

/// A result of a source: one file, or a pack of several added at once.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceResult {
    /// Unique in the search: its URL and chosen file.
    pub key: String,
    pub name: String,
    /// "1.4 GB · 3 files · French".
    pub details: String,
    /// "4K Dolby Vision · Dolby Atmos", without the unknown parts.
    pub quality: String,
    /// "4K", "Dolby Vision", "Remux", "Atmos", "7.1"...
    pub badges: Vec<String>,
    /// Cached by the service: it plays or adds at once.
    pub instant: bool,
    /// Found by the title's ids, not only its name.
    pub exact: bool,
    /// A pack of several downloads: it is added as a whole, never played.
    pub pack: bool,
    pub action: SourceAction,
    download: RsGroupDownload,
    request: RsRequest,
}

/// The results of one source.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceGroup {
    pub source_id: String,
    /// "Jackett Lookup".
    pub name: String,
    pub results: Vec<SourceResult>,
    /// It has more results: [`Sources::more`].
    pub has_more: bool,
    pub loading_more: bool,
    next_page_key: Option<String>,
}

/// What a search shows.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SourcesView {
    /// The sources that answered with results, in the order they did.
    pub groups: Vec<SourceGroup>,
    /// Sources still answering.
    pub searching: bool,
    /// The search failed: why.
    pub error: Option<String>,
    /// The result to try first, by [`SourceResult::key`].
    pub best: Option<String>,
    /// "12 results from 3 sources", "Searching…", "No sources found.".
    pub summary: String,
}

impl SourcesView {
    /// A result by key.
    pub fn result(&self, key: &str) -> Option<&SourceResult> {
        (self.groups.iter())
            .flat_map(|group| group.results.iter())
            .find(|result| result.key == key)
    }

    /// The results, best first ([`VideoTier::DEFAULT_ORDER`], then audio, cached,
    /// channels and size), packs left out.
    pub fn ranked(&self) -> Vec<&SourceResult> {
        let mut seen = std::collections::HashSet::new();
        let mut ranked: Vec<(&SourceResult, RankKey)> = (self.groups.iter())
            .flat_map(|group| group.results.iter())
            .filter(|result| !result.pack && seen.insert(result.key.clone()))
            .map(|result| (result, rank_key(&result.request)))
            .collect();
        ranked.sort_by_key(|(_, key)| *key);
        ranked.into_iter().map(|(result, _)| result).collect()
    }
}

/// What Play found.
#[derive(Debug, Clone, PartialEq)]
pub enum SourcePlay {
    /// A URL a player opens: public, or through the server (no token needed).
    Url(String),
    /// Not played: [`SourceAction::ChooseFile`] or [`SourceAction::AddToWatch`].
    NotYet,
}

/// A search of a movie's or an episode's sources, with the actions on its results.
/// Dropping it stops the search.
pub struct Sources {
    shared: Arc<Shared>,
}

struct Shared {
    copy: ServerCopy,
    library: String,
    target: Playable,
    listener: Arc<dyn Fn() + Send + Sync>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    view: SourcesView,
    /// The search and the "more" searches under way.
    tasks: Vec<Task>,
    /// Bumped by each new search: an older one's results do not land.
    generation: u64,
}

impl Shared {
    /// Tells the listener on the copy's runtime, as [`Sources::new`] promises: never
    /// inside the app's own call, whatever executor it makes it from.
    fn tell(&self) {
        let listener = Arc::clone(&self.listener);
        spawn(
            self.copy.runtime().as_ref(),
            Box::pin(async move { listener() }),
        );
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        for task in &self
            .state
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .tasks
        {
            task.abort();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Sources {
    /// Searches the sources of `target`, a movie or an episode of `library`, at once.
    /// `listener` is called on each change, on the copy's runtime.
    pub fn new(
        copy: ServerCopy,
        library: &str,
        target: Playable,
        listener: impl Fn() + Send + Sync + 'static,
    ) -> Sources {
        let sources = Sources {
            shared: Arc::new(Shared {
                copy,
                library: library.to_owned(),
                target,
                listener: Arc::new(listener),
                state: Mutex::default(),
            }),
        };
        sources.search_again();
        sources
    }

    /// What the search found so far.
    pub fn view(&self) -> SourcesView {
        lock(&self.shared.state).view.clone()
    }

    /// Searches again from scratch.
    pub fn search_again(&self) {
        let generation = {
            let mut state = lock(&self.shared.state);
            for task in state.tasks.drain(..) {
                task.abort();
            }
            state.generation += 1;
            state.view = SourcesView {
                searching: true,
                ..Default::default()
            };
            state.view.summary = summary(&state.view);
            state.generation
        };
        self.run(generation, None, None);
        self.shared.tell();
    }

    /// The next results of a source.
    pub fn more(&self, source_id: &str) {
        let (generation, page_key) = {
            let mut state = lock(&self.shared.state);
            let generation = state.generation;
            let Some(group) = (state.view.groups.iter_mut()).find(|g| g.source_id == source_id)
            else {
                return;
            };
            let Some(page_key) = group.next_page_key.clone().filter(|_| !group.loading_more) else {
                return;
            };
            group.loading_more = true;
            (generation, page_key)
        };
        self.run(generation, Some(source_id.to_owned()), Some(page_key));
        self.shared.tell();
    }

    fn run(&self, generation: u64, source: Option<String>, page_key: Option<String>) {
        let weak = Arc::downgrade(&self.shared);
        let shared = &self.shared;
        let api = shared.copy.mirror().library_api(&shared.library);
        let target = shared.target.clone();
        let future = async move {
            let result = async {
                let api = api.ok_or_else(not_connected)?;
                let sources: Vec<String> = source.iter().cloned().collect();
                let mut stream = match &target {
                    Playable::Movie(movie) => {
                        api.search_movie_medias_stream(movie, None, &sources, page_key.as_deref())
                            .await?
                    }
                    Playable::Episode {
                        serie,
                        season,
                        number,
                    } => {
                        api.search_episode_medias_stream(
                            serie,
                            *season,
                            *number,
                            None,
                            &sources,
                            page_key.as_deref(),
                        )
                        .await?
                    }
                };
                while let Some(event) = stream.next().await {
                    let event = event?;
                    let Some(shared) = weak.upgrade() else {
                        return Ok(());
                    };
                    {
                        let mut state = lock(&shared.state);
                        if state.generation != generation {
                            return Ok(());
                        }
                        apply(&mut state.view, event);
                    }
                    shared.tell();
                }
                Ok::<_, Error>(())
            }
            .await;
            let Some(shared) = weak.upgrade() else {
                return;
            };
            {
                let mut state = lock(&shared.state);
                if state.generation != generation {
                    return;
                }
                let view = &mut state.view;
                match &source {
                    Some(source) => {
                        if let Some(group) = view.groups.iter_mut().find(|g| &g.source_id == source)
                        {
                            group.loading_more = false;
                            if result.is_err() {
                                group.next_page_key = None;
                                group.has_more = false;
                            }
                        }
                    }
                    None => {
                        view.searching = false;
                        if let Err(error) = result {
                            view.error = Some(error.to_string());
                        }
                    }
                }
                view.summary = summary(view);
            }
            shared.tell();
        };
        let task = spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
        lock(&self.shared.state).tasks.push(task);
    }

    /// Opens a result to play it now without keeping it: the URL a player opens, or
    /// [`SourcePlay::NotYet`] with the result's action saying what it needs (a file
    /// chosen, or adding it to the library). `file` is the one chosen.
    pub async fn play(&self, key: &str, file: Option<&str>) -> Result<SourcePlay> {
        let Some(mut request) = self.request(key) else {
            return Ok(SourcePlay::NotYet);
        };
        if let Some(file) = file {
            request.selected_file = Some(file.to_owned());
        }
        self.set_action(key, SourceAction::Working("Opening…".into()));
        let api = self.api();
        let outcome = async { resolve_playable(request, &api?, &self.shared.target).await }.await;
        match outcome {
            Ok(Playable_::Play(url)) => {
                self.set_action(key, SourceAction::Idle);
                Ok(SourcePlay::Url(url))
            }
            Ok(Playable_::PickFile(files)) => {
                self.set_action(key, SourceAction::ChooseFile(files));
                Ok(SourcePlay::NotYet)
            }
            Ok(Playable_::Add) => {
                self.set_action(key, SourceAction::AddToWatch);
                Ok(SourcePlay::NotYet)
            }
            Err(error) => {
                self.set_action(key, SourceAction::Failed(error.to_string()));
                Err(error)
            }
        }
    }

    /// Adds a result to the library: the server downloads it (the file joins the
    /// title once there), or prepares it in the background first. A pack is added
    /// whole. Runs in the background; the result's action follows it.
    pub fn add(&self, key: &str, file: Option<&str>) {
        let Some(result) = self.result(key) else {
            return;
        };
        let mut request = result.request.clone();
        if let Some(file) = file {
            request.selected_file = Some(file.to_owned());
        }
        self.set_action(key, SourceAction::Working("Adding to your library…".into()));
        let weak = Arc::downgrade(&self.shared);
        let api = self.api();
        let (key, target) = (key.to_owned(), self.shared.target.clone());
        let future = async move {
            let outcome = async {
                let api = api?;
                if result.pack {
                    let group = pack_for(&result.download, &target);
                    api.download_medias_in_background(&group).await?;
                    return Ok(SourceAction::Added);
                }
                add_request(&api, request, &target).await
            }
            .await;
            let action = outcome.unwrap_or_else(|error| SourceAction::Failed(error.to_string()));
            if let Some(shared) = weak.upgrade() {
                Sources { shared }.set_action(&key, action);
            }
        };
        let task = spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
        lock(&self.shared.state).tasks.push(task);
    }

    /// Puts a result back to Play and Add to Library (after a failure, or to leave
    /// the file choice).
    pub fn reset(&self, key: &str) {
        self.set_action(key, SourceAction::Idle);
    }

    fn api(&self) -> Result<LibraryApi> {
        (self.shared.copy.mirror())
            .library_api(&self.shared.library)
            .ok_or_else(not_connected)
    }

    fn result(&self, key: &str) -> Option<SourceResult> {
        lock(&self.shared.state).view.result(key).cloned()
    }

    fn request(&self, key: &str) -> Option<RsRequest> {
        self.result(key).map(|result| result.request)
    }

    fn set_action(&self, key: &str, action: SourceAction) {
        {
            let mut state = lock(&self.shared.state);
            for result in (state.view.groups.iter_mut()).flat_map(|g| g.results.iter_mut()) {
                if result.key == key {
                    result.action = action.clone();
                }
            }
        }
        self.shared.tell();
    }
}

fn not_connected() -> Error {
    Error::Network {
        message: "Connect to the server to search for sources.".to_owned(),
        path: None,
    }
}

/// Adds a search event to the view: a new source's group, or more of a source's.
fn apply(view: &mut SourcesView, event: SseLookupSearchEvent) {
    let downloads = if event.downloads.is_empty() {
        // An older server sends each request alone.
        (event.results.into_iter())
            .map(|result| RsGroupDownload {
                requests: vec![result.request],
                match_type: result.match_type,
                ..Default::default()
            })
            .collect()
    } else {
        event.downloads
    };
    let results: Vec<SourceResult> = (downloads.into_iter())
        .filter(|download| !download.requests.is_empty())
        .map(source_result)
        .collect();
    let has_more = event.next_page_key.is_some();
    match view
        .groups
        .iter_mut()
        .find(|g| g.source_id == event.source_id)
    {
        Some(group) => {
            for result in results {
                if !group.results.iter().any(|r| r.key == result.key) {
                    group.results.push(result);
                }
            }
            group.next_page_key = event.next_page_key;
            group.has_more = has_more;
            group.loading_more = false;
        }
        None if results.is_empty() => {}
        None => view.groups.push(SourceGroup {
            name: source_label(&event.source_name),
            source_id: event.source_id,
            results,
            has_more,
            loading_more: false,
            next_page_key: event.next_page_key,
        }),
    }
    view.best = view.ranked().first().map(|result| result.key.clone());
    view.summary = summary(view);
}

fn summary(view: &SourcesView) -> String {
    let count: usize = view.groups.iter().map(|g| g.results.len()).sum();
    let sources = view.groups.len();
    match (count, view.searching) {
        (0, true) => "Searching…".to_owned(),
        (0, false) if view.error.is_some() => "The search failed.".to_owned(),
        (0, false) => "No sources found.".to_owned(),
        (count, _) => {
            let results = if count == 1 {
                "1 result".to_owned()
            } else {
                format!("{count} results")
            };
            let from = if sources == 1 {
                "1 source".to_owned()
            } else {
                format!("{sources} sources")
            };
            format!("{results} from {from}")
        }
    }
}

/// "jackett_lookup" → "Jackett Lookup".
pub fn source_label(name: &str) -> String {
    name.split(['_', '-', ' '])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn source_result(download: RsGroupDownload) -> SourceResult {
    let request = download.requests[0].clone();
    let pack = download.group && download.requests.len() > 1;
    let name = if pack {
        (download.group_filename.clone()).unwrap_or_else(|| display_name(&request))
    } else {
        display_name(&request)
    };
    let video = video_tier(&request);
    let audio = audio_tiers(&request)[0];
    let mut quality = Vec::new();
    if video != VideoTier::Unknown {
        quality.push(video.label());
    }
    if audio != AudioTier::Other {
        quality.push(audio.label());
    }
    let mut badges: Vec<String> = Vec::new();
    match video {
        VideoTier::DolbyVision4k => badges.extend(["4K".into(), "Dolby Vision".into()]),
        VideoTier::Hdr4k => badges.extend(["4K".into(), "HDR".into()]),
        VideoTier::Uhd4k => badges.push("4K".into()),
        VideoTier::Remux4k => badges.extend(["4K".into(), "Remux".into()]),
        VideoTier::Remux1080p => badges.extend(["1080p".into(), "Remux".into()]),
        VideoTier::Fhd1080p => badges.push("1080p".into()),
        VideoTier::Hd720p => badges.push("720p".into()),
        VideoTier::Sd => badges.push("SD".into()),
        VideoTier::Unknown => {}
    }
    badges.extend(audio.badge().map(str::to_owned));
    match channels(&request) {
        8 => badges.push("7.1".into()),
        6 => badges.push("5.1".into()),
        _ => {}
    }
    let mut details = Vec::new();
    if pack {
        let size: u64 = download.requests.iter().filter_map(request_size).sum();
        if size > 0 {
            details.push(text::bytes(size));
        }
        details.push(format!("{} files", download.requests.len()));
    } else {
        if let Some(size) = request_size(&request) {
            details.push(text::bytes(size));
        }
        let files = request.files.as_ref().map_or(0, Vec::len);
        if files > 1 {
            details.push(format!("{files} files"));
        }
    }
    if let Some(language) = request.language.as_deref().filter(|l| !l.is_empty()) {
        details.push(language.to_owned());
    }
    if let Some(plugin) = request.plugin_name.as_deref().filter(|p| !p.is_empty()) {
        details.push(source_label(plugin));
    }
    SourceResult {
        key: format!(
            "{}\n{}",
            request.url,
            request.selected_file.as_deref().unwrap_or_default()
        ),
        name,
        details: details.join(" · "),
        quality: quality.join(" · "),
        badges,
        instant: request.instant == Some(true),
        exact: download.match_type == Some(RsLookupMatchType::ExactId),
        pack,
        action: SourceAction::Idle,
        download,
        request,
    }
}

fn request_size(request: &RsRequest) -> Option<u64> {
    request
        .size
        .or_else(|| request.files.as_ref()?.first().map(|f| f.size))
        .filter(|size| *size > 0)
}

/// The file name to show: its name, its first file's, its title, or its URL's end.
pub fn display_name(request: &RsRequest) -> String {
    (request.filename.clone())
        .filter(|name| !name.is_empty())
        .or_else(|| Some(request.files.as_ref()?.first()?.name.clone()))
        .or_else(|| request.title.clone())
        .or_else(|| {
            (request.url.rsplit('/').next())
                .filter(|end| !end.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "Unknown".to_owned())
}

// --- Classification

/// The name in lower case with `-`, `_` and spaces as dots, as the patterns read it.
fn normalized(request: &RsRequest) -> String {
    display_name(request)
        .to_lowercase()
        .replace(['-', '_', ' '], ".")
}

/// Whether `word` starts at the start of `name` or after a dot, and `after` accepts
/// the character that follows it (`None` at the end).
fn word(name: &str, word: &str, after: impl Fn(Option<char>) -> bool) -> bool {
    name.match_indices(word).any(|(at, _)| {
        let before_ok = at == 0 || name[..at].ends_with('.');
        before_ok && after(name[at + word.len()..].chars().next())
    })
}

fn dot_or_end(c: Option<char>) -> bool {
    matches!(c, None | Some('.'))
}

fn any(_: Option<char>) -> bool {
    true
}

fn declared_audio(request: &RsRequest) -> Vec<String> {
    let first = request.files.as_ref().and_then(|files| files.first());
    (request.audio.iter().flatten())
        .chain(first.and_then(|f| f.audio.as_ref()).into_iter().flatten())
        .map(|audio| audio.to_string().to_lowercase())
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Resolution {
    Uhd,
    Fhd,
    Hd,
    Sd,
}

fn resolution(request: &RsRequest, name: &str) -> Option<Resolution> {
    let first = request.files.as_ref().and_then(|files| files.first());
    let declared = (request.resolution.as_ref())
        .or_else(|| first?.resolution.as_ref())
        .map(|r| r.to_string());
    if let Some(declared) = declared.filter(|r| r != "Unknown") {
        let lower = declared.to_lowercase();
        if lower == "4k" || lower == "uhd" || lower.contains("2160") || lower.contains("4k") {
            return Some(Resolution::Uhd);
        }
        if lower.contains("1080") || lower == "fullhd" {
            return Some(Resolution::Fhd);
        }
        if lower.contains("720") || lower == "hd" {
            return Some(Resolution::Hd);
        }
    }
    if name.contains("2160p") || word(name, "4k", dot_or_end) || word(name, "uhd", dot_or_end) {
        return Some(Resolution::Uhd);
    }
    if name.contains("1080p") || name.contains("1080i") {
        return Some(Resolution::Fhd);
    }
    if name.contains("720p") {
        return Some(Resolution::Hd);
    }
    let sd = name.contains("480p")
        || name.contains("576p")
        || word(name, "dvd", dot_or_end)
        || word(name, "dvdrip", dot_or_end)
        || word(name, "sd", dot_or_end);
    sd.then_some(Resolution::Sd)
}

fn remux(name: &str) -> bool {
    word(name, "remux", dot_or_end)
        || word(name, "bdremux", dot_or_end)
        || word(name, "bdmv", dot_or_end)
        || name.contains("complete.bluray")
        || name.contains("complete.blu.ray")
        || name.contains("complete.uhd.bluray")
        || name.contains("fulldisc")
        || name.contains("full.disc")
        || name.ends_with(".iso")
}

/// The video class of a source, from the server's metadata and its name.
pub fn video_tier(request: &RsRequest) -> VideoTier {
    let name = normalized(request);
    let remux = remux(&name);
    match resolution(request, &name) {
        Some(Resolution::Uhd) => {
            if remux {
                VideoTier::Remux4k
            } else if word(&name, "dv", dot_or_end)
                || word(&name, "dovi", dot_or_end)
                || name.contains("dolby.vision")
                || name.contains("dolbyvision")
            {
                VideoTier::DolbyVision4k
            } else if name.contains("hdr") {
                VideoTier::Hdr4k
            } else {
                VideoTier::Uhd4k
            }
        }
        Some(Resolution::Fhd) if remux => VideoTier::Remux1080p,
        Some(Resolution::Fhd) => VideoTier::Fhd1080p,
        Some(Resolution::Hd) => VideoTier::Hd720p,
        Some(Resolution::Sd) => VideoTier::Sd,
        None => VideoTier::Unknown,
    }
}

/// Every audio class of a source, best first (several tracks, or Atmos over TrueHD
/// or DD+); `[Other]` when none is known.
pub fn audio_tiers(request: &RsRequest) -> Vec<AudioTier> {
    let name = normalized(request);
    let declared = declared_audio(request);
    let says = |values: &[&str]| {
        declared
            .iter()
            .any(|a| values.iter().any(|v| a.contains(v)))
    };
    let mut tiers = Vec::new();
    if name.contains("atmos") || says(&["atmos"]) {
        tiers.push(AudioTier::Atmos);
    }
    let dtsx = word(&name, "dts.x", dot_or_end)
        || word(&name, "dtsx", dot_or_end)
        || name.contains("dts:x");
    if dtsx || says(&["dtsx", "dts:x"]) {
        tiers.push(AudioTier::DtsX);
    }
    if name.contains("truehd") || says(&["truehd"]) {
        tiers.push(AudioTier::TrueHd);
    }
    let dtshd = name.contains("dtshd")
        || name.contains("dts.hd")
        || word(&name, "dts.ma", dot_or_end)
        || word(&name, "dtsma", dot_or_end);
    if dtshd || says(&["dtshd", "dts-hd"]) {
        tiers.push(AudioTier::DtsHd);
    }
    let dts = word(&name, "dts", |c| {
        matches!(c, None | Some('.')) || c.is_some_and(|c| c.is_ascii_digit())
    });
    if dts || declared.iter().any(|a| a == "dts") {
        tiers.push(AudioTier::Dts);
    }
    let ddp = word(&name, "ddp", any)
        || word(&name, "dd+", any)
        || word(&name, "eac3", any)
        || word(&name, "e.ac3", any)
        || word(&name, "e.ac.3", any)
        || word(&name, "eac.3", any);
    if ddp || says(&["ddp", "eac3"]) {
        tiers.push(AudioTier::DolbyDigitalPlus);
    }
    let dd = word(&name, "ac3", any)
        || word(&name, "dd", |c| {
            matches!(c, None | Some('.')) || c.is_some_and(|c| c.is_ascii_digit())
        });
    if dd || says(&["ac3"]) {
        tiers.push(AudioTier::DolbyDigital);
    }
    if word(&name, "aac", any) || says(&["aac"]) {
        tiers.push(AudioTier::Aac);
    }
    if tiers.is_empty() {
        tiers.push(AudioTier::Other);
    }
    tiers
}

/// Audio channels: 8 (7.1), 6 (5.1), else 0.
fn channels(request: &RsRequest) -> u32 {
    let declared = declared_audio(request);
    let name = normalized(request);
    let layout = |layout: &str| {
        declared.iter().any(|a| a.ends_with(layout))
            || name.match_indices(layout).any(|(at, _)| {
                let before = name[..at].chars().last();
                let after = name[at + layout.len()..].chars().next();
                !before.is_some_and(|c| c.is_ascii_digit())
                    && !after.is_some_and(|c| c.is_ascii_digit())
            })
    };
    if layout("7.1") {
        8
    } else if layout("5.1") {
        6
    } else {
        0
    }
}

/// Ranks: video class, audio class, cached first, more channels, larger.
type RankKey = (
    usize,
    AudioTier,
    bool,
    std::cmp::Reverse<u32>,
    std::cmp::Reverse<u64>,
);

fn rank_key(request: &RsRequest) -> RankKey {
    (
        video_tier(request).rank(),
        audio_tiers(request)[0],
        request.instant != Some(true),
        std::cmp::Reverse(channels(request)),
        std::cmp::Reverse(request_size(request).unwrap_or(0)),
    )
}

// --- Files of a source

/// The episode a file is for: from the server, else from its name (`S01E02`, `1x02`).
fn file_episode(file: &RsRequestFiles) -> Option<(u32, u32)> {
    if let (Some(season), Some(episode)) = (file.season, file.episode) {
        return Some((season, episode));
    }
    let name = file.name.to_lowercase();
    let bytes = name.as_bytes();
    let digits = |from: usize, max: usize| -> Option<(u32, usize)> {
        let len = bytes[from..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if len == 0 || len > max {
            return None;
        }
        Some((name[from..from + len].parse().ok()?, from + len))
    };
    for at in 0..bytes.len() {
        let starts_word = at == 0 || !bytes[at - 1].is_ascii_alphanumeric();
        if !starts_word {
            continue;
        }
        // S01E02, S01.E02
        if bytes[at] == b's'
            && let Some((season, end)) = digits(at + 1, 2)
        {
            let mut e = end;
            if e < bytes.len() && matches!(bytes[e], b' ' | b'.' | b'_' | b'-') {
                e += 1;
            }
            if e < bytes.len()
                && bytes[e] == b'e'
                && let Some((episode, after)) = digits(e + 1, 3)
                && !bytes.get(after).is_some_and(u8::is_ascii_digit)
            {
                return Some((season, episode));
            }
        }
        // 1x02
        if let Some((season, end)) = digits(at, 2)
            && bytes.get(end) == Some(&b'x')
            && let Some((episode, after)) = digits(end + 1, 3)
            && after - (end + 1) >= 2
            && !bytes.get(after).is_some_and(u8::is_ascii_digit)
        {
            return Some((season, episode));
        }
    }
    None
}

fn is_video_file(file: &RsRequestFiles) -> bool {
    match &file.mime {
        Some(mime) => mime.starts_with("video/"),
        None => {
            let name = file.name.to_lowercase();
            [
                ".mkv", ".mp4", ".m4v", ".avi", ".mov", ".ts", ".webm", ".wmv",
            ]
            .iter()
            .any(|ext| name.ends_with(ext))
        }
    }
}

/// The files of a source, the episode's video first, then videos by size.
pub fn sort_files(files: &[RsRequestFiles], target: &Playable) -> Vec<SourceFile> {
    let episode = match target {
        Playable::Episode { season, number, .. } => Some((*season, *number)),
        Playable::Movie(_) => None,
    };
    let mut files: Vec<(usize, &RsRequestFiles, bool)> = (files.iter().enumerate())
        .map(|(ix, file)| {
            let matches = episode.is_some() && file_episode(file) == episode && is_video_file(file);
            (ix, file, matches)
        })
        .collect();
    files.sort_by_key(|(ix, file, matches)| {
        (
            !matches,
            !is_video_file(file),
            std::cmp::Reverse(file.size),
            *ix,
        )
    });
    (files.into_iter())
        .map(|(_, file, matches)| {
            let mut details = Vec::new();
            if file.size > 0 {
                details.push(text::bytes(file.size));
            }
            if let Some(resolution) = &file.resolution {
                let resolution = resolution.to_string();
                if resolution != "Unknown" {
                    details.push(resolution);
                }
            }
            SourceFile {
                name: file.name.clone(),
                details: details.join(" · "),
                matches,
            }
        })
        .collect()
}

/// The file to use without asking: the episode's video, or a movie's main video.
fn best_file(files: &[RsRequestFiles], target: &Playable) -> Option<String> {
    let sorted = sort_files(files, target);
    let first = sorted.first()?;
    match target {
        Playable::Episode { .. } => first.matches.then(|| first.name.clone()),
        Playable::Movie(_) => {
            let file = files.iter().find(|f| f.name == first.name)?;
            is_video_file(file).then(|| first.name.clone())
        }
    }
}

// --- Play and add

/// What a source needs before it plays.
enum Playable_ {
    Play(String),
    PickFile(Vec<SourceFile>),
    /// Only the server can read it.
    Add,
}

/// Processes a source until it gives a URL a player opens: public URLs as they are,
/// private ones through the server (a share URL: players cannot send the token). A
/// source with several files gets one picked, or asks.
async fn resolve_playable(
    request: RsRequest,
    api: &LibraryApi,
    target: &Playable,
) -> Result<Playable_> {
    let mut current = request;
    for pass in 0.. {
        let files = current.files.clone().unwrap_or_default();
        if current.selected_file.is_none() && files.len() == 1 {
            current.selected_file = Some(files[0].name.clone());
        }
        if current.status == RsRequestStatus::RequireAdd {
            return Ok(Playable_::Add);
        }
        if current.selected_file.is_none()
            && (files.len() > 1 || current.status == RsRequestStatus::NeedFileSelection)
        {
            if files.is_empty() {
                return Err(Error::malformed(
                    "the server asked for a file but listed none",
                    None,
                ));
            }
            match best_file(&files, target) {
                Some(file) => current.selected_file = Some(file),
                None => return Ok(Playable_::PickFile(sort_files(&files, target))),
            }
        }
        // Search results are processed once at least: the URL depends on the file.
        if pass > 0 && current.status == RsRequestStatus::FinalPublic {
            return Ok(Playable_::Play(current.url));
        }
        if pass > 0 && current.status == RsRequestStatus::FinalPrivate {
            return Ok(Playable_::Play(api.request_share_url(&current.url).await?));
        }
        if pass == 3 {
            break;
        }
        let chosen = current.selected_file.clone();
        current = api.process_request(&current).await?;
        if current.selected_file.is_none() {
            current.selected_file = chosen;
        }
    }
    Err(Error::malformed("This source can’t be played.", None))
}

/// Checks a source, processes it when needed, then has the server download it into
/// the library, or prepare it first.
async fn add_request(
    api: &LibraryApi,
    request: RsRequest,
    target: &Playable,
) -> Result<SourceAction> {
    let chosen = request.selected_file.clone();
    let mut resolved = if request.permanent {
        request
    } else {
        api.check_request_permanent(&request).await?
    };
    if resolved.selected_file.is_none() {
        resolved.selected_file = chosen.clone();
    }
    let needs_file = |request: &RsRequest| {
        request.selected_file.is_none()
            && (request.status == RsRequestStatus::NeedFileSelection
                || request.files.as_ref().is_some_and(|f| !f.is_empty()))
    };
    let awaits_chosen = |request: &RsRequest| {
        request.status == RsRequestStatus::NeedFileSelection && request.selected_file.is_some()
    };
    if resolved.status == RsRequestStatus::RequireAdd {
        prepare(api, resolved, target).await?;
        return Ok(SourceAction::Preparing);
    }
    // Processing may list the files only then: a file is picked, and processed again.
    for pass in 0..2 {
        if needs_file(&resolved) {
            let files = resolved.files.clone().unwrap_or_default();
            match best_file(&files, target) {
                Some(file) => resolved.selected_file = Some(file),
                None => return Ok(SourceAction::ChooseFile(sort_files(&files, target))),
            }
        } else if pass > 0 {
            break;
        }
        if resolved.status != RsRequestStatus::Unprocessed && !awaits_chosen(&resolved) {
            break;
        }
        let chosen = resolved.selected_file.clone();
        resolved = api.process_request(&resolved).await?;
        if resolved.selected_file.is_none() {
            resolved.selected_file = chosen;
        }
        if resolved.status == RsRequestStatus::RequireAdd {
            prepare(api, resolved, target).await?;
            return Ok(SourceAction::Preparing);
        }
    }
    if needs_file(&resolved) || awaits_chosen(&resolved) {
        return Err(Error::malformed(
            "The server could not use the chosen file. Try another source.",
            None,
        ));
    }
    let _: Media = match target {
        Playable::Movie(movie) => api.add_searched_movie_media(movie, &resolved).await?,
        Playable::Episode {
            serie,
            season,
            number,
        } => {
            api.add_searched_episode_media(serie, *season, *number, &resolved)
                .await?
        }
    };
    Ok(SourceAction::Added)
}

/// Has a plugin prepare a request in the background. Once ready, the server downloads
/// it into the library and links it to the title the request names (`target`).
async fn prepare(api: &LibraryApi, mut request: RsRequest, target: &Playable) -> Result<()> {
    link_to(&mut request, target);
    api.add_request(&request, None).await?;
    Ok(())
}

/// Names the title a request's file joins once the server downloads it: a movie, or
/// an episode (its series as the album, with its season and number).
fn link_to(request: &mut RsRequest, target: &Playable) {
    match target {
        Playable::Movie(movie) => request.movie = Some(movie.clone()),
        Playable::Episode {
            serie,
            season,
            number,
        } => {
            request.season = Some(*season);
            request.episode = Some(*number);
            let albums = request.albums.get_or_insert_with(Vec::new);
            albums.retain(|album| album != serie);
            // First: the series the server links it to.
            albums.insert(0, serie.clone());
        }
    }
}

/// A pack added to a movie or an episode: every file linked to it.
fn pack_for(download: &RsGroupDownload, target: &Playable) -> RsGroupDownload {
    let mut group = download.clone();
    let mut infos = group.infos.take().unwrap_or_default();
    match target {
        Playable::Movie(movie) => infos.movie = Some(movie.clone()),
        Playable::Episode {
            serie,
            season,
            number,
        } => {
            let series = infos.add_series.get_or_insert_with(Vec::new);
            let linked = series.iter().any(|item| {
                &item.id == serie && item.season == Some(*season) && item.episode == Some(*number)
            });
            if !linked {
                series.push(FileEpisode {
                    id: serie.clone(),
                    season: Some(*season),
                    episode: Some(*number),
                    episode_to: None,
                });
            }
        }
    }
    for request in &mut group.requests {
        link_to(request, target);
    }
    group.infos = Some(infos);
    group
}
