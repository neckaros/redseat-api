//! Files of a movie, an episode or a book found online by the library's sources (the
//! server's plugins), as the gallery apps show them: "Find more sources". Also a
//! person's media: the photos and videos they posted, found from their links.
//!
//! [`Sources`] runs a search ([`Sources::new`]) and holds what it found, grouped by
//! source in the order they answer, each result with its name, size and quality
//! (`"4K Dolby Vision · Dolby Atmos"`, badges), the best one to try first
//! ([`SourcesView::best`], the gallery's ranking: video quality, then audio, in the
//! viewer's order with the classes turned off left out ([`Sources::set_quality`]),
//! then cached sources, channels, size), and more results of a source on demand
//! ([`Sources::more`]). A result plays at once without being kept
//! ([`Sources::play`]), or is added to the library: the server downloads it, or
//! prepares it in the background first ([`Sources::add`]). A source holding several
//! files has one picked: the episode's, or a movie's main video; else the user
//! chooses ([`SourceAction::ChooseFile`]).
//! A source only the server can read, or whose link a player cannot open (a magnet
//! link), is added instead of played ([`SourceAction::AddToWatch`]).
//!
//! "Play Best" and "Add Best" ([`Sources::play_best`], [`Sources::add_best`]) wait
//! for every source to answer, then try the results from best to worst
//! ([`SourcesView::ranked`]) until one streams or is added; [`SourcesView::best_run`]
//! says how it goes.
//!
//! A book's files are added, not played ([`SourceTarget::plays`]): Play asks to add
//! them, and a source of several files picks the book's file (an EPUB, a PDF, a
//! comic archive...), the largest first.
//!
//! A whole season's files ([`SourceTarget::Season`]) are added, not played: its
//! sources are packs of episodes, whose files are listed to choose from, each with the
//! episode it is ([`SourceFile::episode`]), and added each to its episode
//! ([`Sources::add_episodes`]). Add Best adds every episode of the best source that
//! holds several.
//!
//! A person's media are added tagged with them, not played either: each result is a
//! post (its picture, [`Sources::thumb`], its day and caption), and a post of several
//! files (a carousel) adds them all, or the one chosen. One the library already has is
//! found [`SourceAction::Added`].
//!
//! A result added as one file follows the server's download of it
//! ([`SourceResult::upload`], from the server's `upload_progress` events), and once
//! added names the library's media it became ([`SourceResult::media`]): Play Now.
//!
//! The app reads [`Sources::view`] and reads it again when the listener is called.
//! The rules, wording and tiers are the gallery's (`packages/core/src/utils/
//! source-ranking.ts` and `source-selection.ts`).
//!
//! The view holds what apps show, never the requests the server found: those stay
//! in [`Sources`], by the result's key or the preview's id. So, with feature
//! `uniffi`, the view crosses UniFFI as it is, and an app built with UniFFI drives a
//! search through [`SourcesHandle`] (native targets).

#[cfg(all(feature = "uniffi", not(target_arch = "wasm32")))]
mod handle;
mod previews;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use futures_util::StreamExt as _;
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;

#[cfg(all(feature = "uniffi", not(target_arch = "wasm32")))]
pub use handle::{SourcesError, SourcesHandle, SourcesListener};
pub use previews::Previews;

use super::ServerCopy;
use super::catalog::Playable;
use super::readiness::{self, PrepareProgress, SourceChoice};
use super::text;
use super::uploads::{Upload, UploadStatus};
use crate::error::{Error, Result};
use crate::library::{LibraryApi, ProcessedRequest};
use crate::mirror::MirrorEvent;
use crate::mirror::runtime::{Task, spawn};
use crate::types::ElementAction;
use crate::types::library::{LibraryType, ServerLibraryForRead};
use crate::types::media::{FileEpisode, MediaForUpdate, MediaItemReference, UploadProgressMessage};
use crate::types::progress::RsProgressType;
use crate::types::request_processing::{RequestProcessingMessage, RsRequestProcessing};
use rs_plugin_common_interfaces::RsFileType;
use rs_plugin_common_interfaces::lookup::{RsLookupMatchType, SseLookupSearchEvent};
use rs_plugin_common_interfaces::request::{
    RsGroupDownload, RsProcessingStatus, RsRequest, RsRequestFiles, RsRequestStatus,
};

/// What a search of sources finds files for.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum SourceTarget {
    Movie(String),
    Episode {
        serie: String,
        season: u32,
        number: u32,
    },
    Book(String),
    /// A person's media (saved in the library): what they posted.
    Person(String),
    /// A whole season of a series: packs of its episodes, each file added to its
    /// episode ([`Sources::add_episodes`]).
    Season {
        serie: String,
        season: u32,
    },
}

impl From<Playable> for SourceTarget {
    fn from(playable: Playable) -> Self {
        match playable {
            Playable::Movie(movie) => SourceTarget::Movie(movie),
            Playable::Episode {
                serie,
                season,
                number,
            } => SourceTarget::Episode {
                serie,
                season,
                number,
            },
        }
    }
}

impl SourceTarget {
    /// Whether its files play from a source (a movie's, an episode's): a book's are
    /// added to the library to be read, a person's to be kept, a season's each to its
    /// episode.
    pub fn plays(&self) -> bool {
        !matches!(
            self,
            SourceTarget::Book(_) | SourceTarget::Person(_) | SourceTarget::Season { .. }
        )
    }
}

/// Whether a library's user may add a person's media found online
/// ([`SourceTarget::Person`]): a library of photos, with the rule of every title
/// found online ([`super::books::BookAccess::lookup`]: the write role, not an
/// encrypted library).
pub fn person_media(library: &ServerLibraryForRead) -> bool {
    library.kind == LibraryType::Photos && super::books::book_access(library).lookup
}

/// A video's quality class, best first in the default order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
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
}

/// An audio format class, best first in the default order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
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
    /// The default order: Dolby Atmos first.
    pub const DEFAULT_ORDER: [AudioTier; 9] = [
        AudioTier::Atmos,
        AudioTier::DtsX,
        AudioTier::TrueHd,
        AudioTier::DtsHd,
        AudioTier::Dts,
        AudioTier::DolbyDigitalPlus,
        AudioTier::DolbyDigital,
        AudioTier::Aac,
        AudioTier::Other,
    ];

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

/// A video class in the viewer's order, turned on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct VideoChoice {
    pub tier: VideoTier,
    pub enabled: bool,
}

/// An audio class in the viewer's order, turned on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct AudioChoice {
    pub tier: AudioTier,
    pub enabled: bool,
}

/// The viewer's order of quality classes, each turned on or off (the TV app's
/// Settings › Source quality): what [`SourcesView::best`], [`SourcesView::ranked`],
/// Play Best and Add Best follow ([`Sources::set_quality`]).
///
/// The best results come first by their video class, then by the audio class they
/// have that comes first. A result whose video class is off, or whose every audio
/// class is off, is left out of the ranking (Play Best and Add Best skip it); the
/// search's groups still show it. A class listed twice counts where it comes first;
/// a class not listed comes after those listed, in the default order, turned on.
/// The default ([`VideoTier::DEFAULT_ORDER`], [`AudioTier::DEFAULT_ORDER`], every
/// class on) is the gallery's default.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct QualityOrder {
    /// The video classes, best first.
    pub video: Vec<VideoChoice>,
    /// The audio classes, best first.
    pub audio: Vec<AudioChoice>,
}

impl Default for QualityOrder {
    fn default() -> Self {
        QualityOrder {
            video: (VideoTier::DEFAULT_ORDER.iter())
                .map(|&tier| VideoChoice {
                    tier,
                    enabled: true,
                })
                .collect(),
            audio: (AudioTier::DEFAULT_ORDER.iter())
                .map(|&tier| AudioChoice {
                    tier,
                    enabled: true,
                })
                .collect(),
        }
    }
}

impl QualityOrder {
    /// A video class's place, from 0: `None` when it is turned off.
    pub fn video_rank(&self, tier: VideoTier) -> Option<usize> {
        let listed = self.video.iter().map(|c| (c.tier, c.enabled));
        place(listed, &VideoTier::DEFAULT_ORDER, tier)
    }

    /// An audio class's place, from 0: `None` when it is turned off.
    pub fn audio_rank(&self, tier: AudioTier) -> Option<usize> {
        let listed = self.audio.iter().map(|c| (c.tier, c.enabled));
        place(listed, &AudioTier::DEFAULT_ORDER, tier)
    }

    /// Whether a result is ranked: not a pack, and its video class and one of its
    /// audio classes are on.
    pub fn ranks(&self, result: &SourceResult) -> bool {
        !result.pack && rank_key(result, self).is_some()
    }
}

/// `tier`'s place among the `listed` classes (each with whether it is on), or after
/// them in the `defaults`' order when not listed: `None` when turned off.
fn place<T: Copy + PartialEq>(
    listed: impl Iterator<Item = (T, bool)>,
    defaults: &[T],
    tier: T,
) -> Option<usize> {
    let mut count = 0;
    for (listed, enabled) in listed {
        if listed == tier {
            return enabled.then_some(count);
        }
        count += 1;
    }
    let default = defaults.iter().position(|t| *t == tier);
    Some(count + default.unwrap_or(defaults.len()))
}

/// What a result offers now.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum SourceAction {
    /// Play and Add to Library.
    Idle,
    /// Working on it: "Opening…", "Checking the source…", "Adding to your library…".
    Working(String),
    /// Several files: pick one, then Play or Add again with it.
    ChooseFile(Vec<SourceFile>),
    /// Only the server can read it: add it to the library to watch it.
    AddToWatch,
    /// It waits for the user (a service must fetch it, a person must act): the choice
    /// to show ([`Sources::prepare`] for Prepare, [`Sources::play_best_stream`] for
    /// Play Another Source, [`Sources::reset`] for the others).
    Choice(SourceChoice),
    /// Added: the server downloads it and the file joins the title. Also a person's post
    /// the library already had when it was found (every file of it).
    Added,
    /// The server prepares it in the background ([`SourceResult::preparing`]); it
    /// joins the library when ready.
    Preparing,
    Failed(String),
}

/// A file of a source holding several.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SourceFile {
    pub name: String,
    /// "1.4 GB · 1080p"
    pub details: String,
    /// It is the episode's video, the book's file, or for a season one of its
    /// episodes.
    pub matches: bool,
    /// For a season: the episode of the season this video is, from its name or the
    /// server's listing. A file without one cannot be added to the season.
    pub episode: Option<u32>,
}

/// A result of a source: one file, or a pack of several added at once. What it was
/// found as (its request) stays in [`Sources`], by `key`.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SourceResult {
    /// Unique in the search: its URL and chosen file.
    pub key: String,
    pub name: String,
    /// "1.4 GB · 3 files · French".
    pub details: String,
    /// "4K Dolby Vision · Dolby Atmos", without the unknown parts.
    pub quality: String,
    /// Its heading: the quality with its channels, "1080p · Dolby Digital Plus · 5.1";
    /// "Unknown quality" when nothing is known.
    pub label: String,
    /// "4K", "Dolby Vision", "Remux", "Atmos", "7.1"...
    pub badges: Vec<String>,
    /// Its video class (the ranking's first rule).
    pub video: VideoTier,
    /// Its best audio class (in the default order).
    pub audio: AudioTier,
    /// Every audio class it has, best first in the default order; `[Other]` when
    /// none is known. The ranking uses the one the viewer puts first.
    pub audio_tiers: Vec<AudioTier>,
    /// Audio channels: 8 (7.1), 6 (5.1), else 0.
    pub channels: u32,
    /// Its size in bytes, when known: a pack's files together.
    pub size: Option<u64>,
    /// A pack's files, by name: what Add adds. Empty for one file.
    pub pack_files: Vec<String>,
    /// What the viewer can show of it, in order: the pictures and videos of a pack
    /// (a book's pages, a gallery), or the result itself. Nothing for a book's file,
    /// an archive, or a source of several files to choose from.
    pub previews: Vec<SourcePreview>,
    /// Cached by the service: it plays or adds at once.
    pub instant: bool,
    /// Found by the title's ids, not only its name.
    pub exact: bool,
    /// A pack of several downloads: it is added as a whole, never played.
    pub pack: bool,
    /// A photo, a video, or an album of several (a post): its source's word.
    pub kind: Option<RsFileType>,
    /// When it was made (a post's day): "Dec 7, 2026".
    pub date: Option<String>,
    /// Its title, as its source gave it (a post's link text, a video's name), when it
    /// has one: [`Self::name`] is a file's name first.
    pub title: Option<String>,
    /// Its caption, as its source gave it.
    pub description: Option<String>,
    /// Its page on its site (a post's), to open in a browser: [`web_link`].
    pub link: Option<String>,
    /// Where its file is, "bunkr.example": [`link_host`]. Shown even when it has no title.
    pub host: Option<String>,
    /// It has a small picture: [`Sources::thumb`].
    pub thumb: bool,
    pub action: SourceAction,
    /// The server's download of it, once added as one file: its progress, from the
    /// server's events.
    pub upload: Option<Upload>,
    /// The server's preparation of it (Prepare): its progress, from the server's
    /// events; `None` once done (the download follows).
    pub preparing: Option<PrepareProgress>,
    /// The library's media it became, once the server added it (or found it there
    /// already), as its `upload_progress` events tell: Play Now.
    pub media: Option<String>,
}

/// What the viewer can show of a source found online ([`SourceResult::previews`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum PreviewKind {
    Image,
    Video,
}

/// A file of a source the viewer can show before it is added: a picture (its bytes
/// through the server, [`Sources::preview_image`]), or a video (streamed,
/// [`Sources::preview_url`]). What it loads stays in [`Sources`], by `id`.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SourcePreview {
    /// Unique in the search: its result's key and its address.
    pub id: String,
    pub name: String,
    pub kind: PreviewKind,
}

impl SourceResult {
    /// [`Self::previews`], as a function.
    pub fn previews(&self) -> Vec<SourcePreview> {
        self.previews.clone()
    }

    /// An album: a post of several files, which its source lists once it is opened.
    /// [`Sources::album_previews`] gives them.
    pub fn album(&self) -> bool {
        !self.pack && self.kind == Some(RsFileType::Album)
    }
}

/// A preview and the request it loads.
type Preview = (SourcePreview, RsRequest);

/// The previews of an album ([`SourceResult::album`]) of the result `key`: one per
/// picture or video among its files, in order. Its files are the ones its source
/// listed, else the server resolves it once (`NeedFileSelection` and `files`, as any
/// plugin answers a source of several files). Each file then loads through the
/// server, chosen by `selected_file`.
async fn album_previews(api: &LibraryApi, key: &str, request: RsRequest) -> Result<Vec<Preview>> {
    let files = match request.files.clone().filter(|files| !files.is_empty()) {
        Some(files) => files,
        None => (api.process_request(&request).await?.files).unwrap_or_default(),
    };
    Ok(files
        .into_iter()
        .filter_map(|file| album_file(key, &request, file))
        .collect())
}

fn album_file(key: &str, album: &RsRequest, file: RsRequestFiles) -> Option<Preview> {
    let one = RsRequest {
        selected_file: Some(file.name.clone()),
        filename: Some(file.name.clone()),
        mime: file.mime,
        kind: None,
        files: None,
        thumbnail: None,
        ..album.clone()
    };
    let kind = preview_kind(&one)?;
    // A video's stand-in is the album's picture; a picture is its own.
    let thumbnail = match kind {
        PreviewKind::Video => album.thumbnail.clone(),
        PreviewKind::Image => None,
    };
    let preview = SourcePreview {
        id: format!("{key}\n{}#{}", album.url, file.name),
        name: file.name,
        kind,
    };
    Some((preview, RsRequest { thumbnail, ..one }))
}

/// What the viewer can show of a result found as `download` ([`SourceResult::previews`]).
fn result_previews(key: &str, download: &RsGroupDownload, pack: bool) -> Vec<Preview> {
    let count = if pack { download.requests.len() } else { 1 };
    (download.requests.iter().take(count))
        .filter_map(|request| source_preview(key, request))
        .collect()
}

fn source_preview(key: &str, request: &RsRequest) -> Option<Preview> {
    if request.files.as_ref().is_some_and(|files| files.len() > 1) {
        return None;
    }
    let preview = SourcePreview {
        id: format!("{key}\n{}", request.url),
        name: display_name(request),
        kind: preview_kind(request)?,
    };
    Some((preview, request.clone()))
}

/// Whether the viewer may show something of a request found elsewhere than a search (a
/// queued post): a picture or a video, an album (its files asked for then), or a link
/// that says nothing of what it is (no type, MIME type or extension: a file host's
/// page), which the server reads when it is opened ([`unknown_previews`]).
pub fn previewable(request: &RsRequest) -> bool {
    request.kind == Some(RsFileType::Album) || preview_kind(request).is_some() || unknown(request)
}

/// A request that says nothing of what it is: no type (or `Other`), no MIME type, no
/// name with an extension.
fn unknown(request: &RsRequest) -> bool {
    matches!(request.kind, None | Some(RsFileType::Other))
        && request.mime.is_none()
        && (request.filename_or_extract_from_url())
            .is_none_or(|name| name.rsplit_once('.').is_none())
}

/// The previews of a request that says nothing of what it is ([`unknown`]): the server
/// reads it once. Files (a folder) are previewed as an album's; one file by the type,
/// MIME type or name the server found (its name, else the name in the URL it resolved
/// to), still loaded through the link as it was.
async fn unknown_previews(
    api: &LibraryApi,
    key: &str,
    request: &RsRequest,
) -> Result<Vec<Preview>> {
    let read = api.process_request(request).await?;
    if read.files.as_ref().is_some_and(|files| !files.is_empty()) {
        let album = RsRequest {
            files: read.files,
            ..request.clone()
        };
        return album_previews(api, key, album).await;
    }
    let known = RsRequest {
        filename: read.filename_or_extract_from_url(),
        kind: read.kind,
        mime: read.mime,
        ..request.clone()
    };
    Ok(source_preview(key, &known).into_iter().collect())
}

/// Whether a source is a picture or a video: its type, else its MIME type, else its
/// name's extension.
pub fn preview_kind(request: &RsRequest) -> Option<PreviewKind> {
    match request.kind {
        Some(RsFileType::Photo) => return Some(PreviewKind::Image),
        Some(RsFileType::Video) => return Some(PreviewKind::Video),
        Some(RsFileType::Other) | None => {}
        Some(_) => return None,
    }
    if let Some(mime) = &request.mime {
        if mime.starts_with("image/") {
            return Some(PreviewKind::Image);
        }
        if mime.starts_with("video/") {
            return Some(PreviewKind::Video);
        }
    }
    let name = request.filename_or_extract_from_url()?.to_lowercase();
    let extension = name.rsplit_once('.')?.1;
    match extension {
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "avif" | "heic" | "bmp" => {
            Some(PreviewKind::Image)
        }
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" => Some(PreviewKind::Video),
        _ => None,
    }
}

/// The results of one source.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SourceGroup {
    pub source_id: String,
    /// "Jackett Lookup".
    pub name: String,
    pub results: Vec<SourceResult>,
    /// It has more results: [`Sources::more`].
    pub has_more: bool,
    pub loading_more: bool,
    /// When the server read the source (ms), for results it keeps for a while (a
    /// person's medias): [`Sources::refresh`] reads it again.
    pub checked: Option<i64>,
}

/// What a search shows.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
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
    /// Play Best or Add Best: what it does now, or how it ended.
    pub best_run: BestRun,
    /// What Play Best or Add Best says now ([`BestRun::message`]), as
    /// [`Sources::view`] reads it.
    pub best_message: Option<String>,
    /// The viewer's order of quality classes that `best`, [`Self::ranked`], Play
    /// Best and Add Best follow ([`Sources::set_quality`]).
    pub quality: QualityOrder,
}

impl SourcesView {
    /// For an app without a browser: each choice's Verify shown, not usable
    /// ([`SourceChoice::without_browser`](readiness::SourceChoice::without_browser)).
    pub fn without_browser(mut self) -> Self {
        for result in (self.groups.iter_mut()).flat_map(|g| g.results.iter_mut()) {
            if let SourceAction::Choice(choice) = &mut result.action {
                *choice = choice.clone().without_browser();
            }
        }
        self
    }

    /// A result by key.
    pub fn result(&self, key: &str) -> Option<&SourceResult> {
        (self.groups.iter())
            .flat_map(|group| group.results.iter())
            .find(|result| result.key == key)
    }

    /// The results, best first by [`Self::quality`] (video class, then audio class),
    /// then cached, channels and size. Packs and results in a class turned off are
    /// left out.
    pub fn ranked(&self) -> Vec<&SourceResult> {
        let mut seen = std::collections::HashSet::new();
        let mut ranked: Vec<(&SourceResult, RankKey)> = (self.groups.iter())
            .flat_map(|group| group.results.iter())
            .filter(|result| !result.pack && seen.insert(result.key.clone()))
            .filter_map(|result| Some((result, rank_key(result, &self.quality)?)))
            .collect();
        ranked.sort_by_key(|(_, key)| *key);
        ranked.into_iter().map(|(result, _)| result).collect()
    }
}

/// What Play found: a URL a player opens (public, or through the server: no token
/// needed), with the file's name and type.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SourceStream {
    pub url: String,
    /// The file's name: the one chosen, else the source's.
    pub name: String,
    /// Its MIME type, when the source says.
    pub mime: Option<String>,
}

/// What a best run does with the result it picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum BestAction {
    /// Play Best: the first result that streams ([`Sources::play_best`]).
    Play,
    /// Add Best: the first result the server adds ([`Sources::add_best`]).
    Add,
}

/// Where Play Best or Add Best is. The app shows [`BestRun::message`], a Cancel
/// button while it runs ([`BestRun::is_running`]), and highlights the result tried by
/// its key.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum BestRun {
    /// Not running: Play Best and Add Best.
    #[default]
    Idle,
    /// Waiting for every source to answer before choosing.
    Searching(BestAction),
    /// Trying a result of [`SourcesView::ranked`].
    Trying {
        action: BestAction,
        /// The result tried, by [`SourceResult::key`].
        key: String,
        /// Its place in the ranked results, from 0.
        index: u32,
        /// How many results the run may try.
        total: u32,
        /// "Trying source 2 of 7", "Checking source 2 of 7", "Adding it to your
        /// library…".
        status: String,
    },
    /// Add Best added a result: the server downloads it, or prepares it first
    /// (`queued`).
    Added {
        key: String,
        queued: bool,
        /// "Added 4K Dolby Vision · Dolby Atmos to your library."
        message: String,
    },
    /// Nothing could be played or added: why.
    Nothing { action: BestAction, message: String },
}

impl BestRun {
    /// What to show: `None` when idle.
    pub fn message(&self) -> Option<&str> {
        match self {
            BestRun::Idle => None,
            BestRun::Searching(_) => Some("Waiting for every source to answer…"),
            BestRun::Trying { status, .. } => Some(status),
            BestRun::Added { message, .. } | BestRun::Nothing { message, .. } => Some(message),
        }
    }

    /// It waits or tries results: Cancel stops it.
    pub fn is_running(&self) -> bool {
        matches!(self, BestRun::Searching(_) | BestRun::Trying { .. })
    }

    fn trying(action: BestAction, result: &SourceResult, index: usize, total: usize) -> BestRun {
        let verb = match action {
            BestAction::Play => "Trying",
            BestAction::Add => "Checking",
        };
        BestRun::Trying {
            action,
            key: result.key.clone(),
            index: count(index),
            total: count(total),
            status: format!("{verb} source {} of {total}", index + 1),
        }
    }

    /// Add Best's result handed to the server to download.
    fn saving(result: &SourceResult, index: usize, total: usize) -> BestRun {
        BestRun::Trying {
            action: BestAction::Add,
            key: result.key.clone(),
            index: count(index),
            total: count(total),
            status: "Adding it to your library…".to_owned(),
        }
    }

    /// Add Best of a season: what [`add_season_files`] did with `result`: the
    /// episodes handed to the server, those that could not be, and the one it stopped
    /// at, waiting for a choice (shown on the result), with the episodes left after it.
    fn added_episodes(result: &SourceResult, outcome: &SeasonAdded) -> BestRun {
        let label = if result.quality.is_empty() {
            &result.name
        } else {
            &result.quality
        };
        let added = episodes(outcome.added);
        let mut message = format!("Adding {added} in {label} to your library.");
        match outcome.failed {
            0 => {}
            1 => message.push_str(" 1 other could not be added."),
            n => message.push_str(&format!(" {n} others could not be added.")),
        }
        if let Some(waiting) = &outcome.wait {
            let episode = waiting.episode;
            message.push_str(&format!(
                " Episode {episode} needs a choice, shown on its source"
            ));
            match waiting.left {
                0 => message.push('.'),
                left => message.push_str(&format!(": {} after it not added yet.", episodes(left))),
            }
        }
        BestRun::Added {
            key: result.key.clone(),
            queued: false,
            message,
        }
    }

    fn added(result: &SourceResult, queued: bool) -> BestRun {
        let label = if result.quality.is_empty() {
            &result.name
        } else {
            &result.quality
        };
        let message = if queued {
            format!("The server is preparing {label}. It appears in your library when it is ready.")
        } else {
            format!("Adding {label} to your library.")
        };
        BestRun::Added {
            key: result.key.clone(),
            queued,
            message,
        }
    }
}

/// A count as UniFFI passes it.
fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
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
/// Dropping it stops the search ([`Sources::stop`] stops it at once).
pub struct Sources {
    shared: Arc<Shared>,
}

struct Shared {
    copy: ServerCopy,
    library: String,
    target: SourceTarget,
    listener: Arc<dyn Fn() + Send + Sync>,
    state: Mutex<State>,
    /// What the results' previews load, by id.
    previews: Previews,
    /// Told when the search ends and when a best run is cancelled or replaced: a run
    /// waiting for the search looks again.
    best_signal: Arc<Notify>,
}

#[derive(Default)]
struct State {
    view: SourcesView,
    /// What the results were found as, which the view does not hold.
    found: Found,
    /// The search, the "more" searches, Add and Add Best under way, and the follow of
    /// the server's downloads.
    tasks: Vec<Task>,
    /// Bumped by each new search: an older one's results do not land.
    generation: u64,
    /// Bumped by each best run, its cancel and each new search: an older run stops
    /// trying and sets nothing.
    best_generation: u64,
}

/// What a search found that its view does not show: what the actions send to the
/// server.
#[derive(Default)]
struct Found {
    /// Each result's download, by key: its first request is the result's.
    downloads: HashMap<String, RsGroupDownload>,
    /// Each source's next page, by source id.
    pages: HashMap<String, String>,
    /// The result each download the server makes is for, by upload id.
    uploads: HashMap<String, String>,
    /// What Prepare sends for a result waiting for the user's choice, by key.
    waiting: HashMap<String, RsRequest>,
    /// The result each preparation is for, by processing id.
    processings: HashMap<String, String>,
    /// Preparations asked whose answer has not come yet.
    preparing: usize,
    /// Meanwhile, the last event of each preparation not known yet, by processing id: a
    /// fast one may tell its progress, or its end, before the answer.
    early: HashMap<String, (ElementAction, RsRequestProcessing)>,
    /// The season's episodes being added, by key: the run's number. Gone once the
    /// result is put back or asked something else: the run stops and sets nothing.
    episode_runs: HashMap<String, u64>,
    /// The last run's number.
    last_episode_run: u64,
}

/// At most this many early preparation events are kept.
const EARLY_EVENTS: usize = 32;

/// What a preparation's event makes of its result: its progress (`None` once done), or
/// why it failed.
fn prepare_change(
    action: &ElementAction,
    processing: &RsRequestProcessing,
) -> (Option<PrepareProgress>, Option<String>) {
    match (action, &processing.status) {
        (ElementAction::Deleted, _) => (None, None),
        (_, RsProcessingStatus::Error) => (None, Some(PrepareProgress::of(processing).status)),
        _ => (Some(PrepareProgress::of(processing)), None),
    }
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

    fn api(&self) -> Result<LibraryApi> {
        (self.copy.mirror())
            .library_api(&self.library)
            .ok_or_else(not_connected)
    }

    /// What the search shows now.
    fn view(&self) -> SourcesView {
        let mut view = lock(&self.state).view.clone();
        view.best_message = view.best_run.message().map(str::to_owned);
        view
    }

    /// What result `key` was found as.
    fn request(&self, key: &str) -> Option<RsRequest> {
        let state = lock(&self.state);
        state.found.downloads.get(key)?.requests.first().cloned()
    }

    /// A new upload id for result `key`: the server's events about the download that
    /// carries it move the result's [`SourceResult::upload`].
    fn upload_id(&self, key: &str) -> String {
        let id = super::convert::new_id();
        let mut state = lock(&self.state);
        state.found.uploads.insert(id.clone(), key.to_owned());
        id
    }

    /// Starts adding a season's episodes of result `key`, replacing a run under way:
    /// its number.
    fn start_episodes(&self, key: &str) -> u64 {
        let mut state = lock(&self.state);
        let found = &mut state.found;
        found.last_episode_run += 1;
        let run = found.last_episode_run;
        found.episode_runs.insert(key.to_owned(), run);
        run
    }

    /// Run `run` still adds the episodes of result `key`.
    fn episodes_current(&self, key: &str, run: u64) -> bool {
        lock(&self.state).found.episode_runs.get(key) == Some(&run)
    }

    /// Result `key` is put back or asked something else: its episodes stop.
    fn stop_episodes(&self, key: &str) {
        lock(&self.state).found.episode_runs.remove(key);
    }

    /// Changes result `key`, then tells.
    fn update(&self, key: &str, change: impl Fn(&mut SourceResult)) {
        {
            let mut state = lock(&self.state);
            for result in (state.view.groups.iter_mut()).flat_map(|g| g.results.iter_mut()) {
                if result.key == key {
                    change(result);
                }
            }
        }
        self.tell();
    }

    /// Result `key` waits for the user: keeps what Prepare sends and shows the choice.
    fn wait(&self, key: &str, request: RsRequest) {
        let choice = readiness::choice(&request, self.target.plays());
        lock(&self.state)
            .found
            .waiting
            .insert(key.to_owned(), request);
        let action = choice.map_or(SourceAction::Idle, SourceAction::Choice);
        self.update(key, |result| result.action = action.clone());
    }

    /// Moves the preparations of the results an event tells.
    fn processed(&self, message: &RequestProcessingMessage) {
        if message.library != self.library {
            return;
        }
        let changes: Vec<(String, Option<PrepareProgress>, Option<String>)> = {
            let mut state = lock(&self.state);
            let found = &mut state.found;
            let mut changes = Vec::new();
            for item in &message.processings {
                let id = &item.processing.id;
                if let Some(key) = found.processings.get(id) {
                    let (progress, failed) = prepare_change(&item.action, &item.processing);
                    changes.push((key.clone(), progress, failed));
                } else if found.preparing > 0
                    && (found.early.len() < EARLY_EVENTS || found.early.contains_key(id))
                {
                    let event = (item.action.clone(), item.processing.clone());
                    found.early.insert(id.clone(), event);
                }
            }
            changes
        };
        for (key, progress, failed) in changes {
            self.update(&key, |result| {
                result.preparing = progress.clone();
                if let Some(failed) = &failed {
                    result.action = SourceAction::Failed(failed.clone());
                }
            });
        }
    }

    /// Moves the download of the result an upload event is for. Its end moves the
    /// result too: added (or there already), the media it became; failed; or a file to
    /// choose, the files its event lists.
    fn uploaded(&self, message: UploadProgressMessage) {
        let files = match &message.progress.kind {
            RsProgressType::NeedFileSelection(asked) => Some(sort_files(
                asked.files.as_deref().unwrap_or_default(),
                &self.target,
            )),
            _ => None,
        };
        {
            let mut state = lock(&self.state);
            let state = &mut *state;
            let Some(key) = state.found.uploads.get(&message.progress.id) else {
                return;
            };
            let mut results = (state.view.groups.iter_mut())
                .flat_map(|g| g.results.iter_mut())
                .filter(|result| &result.key == key)
                .peekable();
            let Some(first) = results.peek() else {
                return;
            };
            let known = (first.upload.as_ref()).map_or(&first.name, |upload| &upload.filename);
            let upload = Upload::from_message(message, Some(known.clone()));
            for result in results {
                match &upload.status {
                    UploadStatus::Added => result.media = upload.media.clone(),
                    UploadStatus::Duplicate(there) => {
                        result.media = upload.media.clone().or(Some(there.clone()));
                    }
                    UploadStatus::Failed(error) => {
                        result.action = SourceAction::Failed(error.clone());
                        result.preparing = None;
                    }
                    UploadStatus::ChooseFile => {
                        result.action = SourceAction::ChooseFile(files.clone().unwrap_or_default());
                        result.preparing = None;
                    }
                    _ => {}
                }
                result.upload = Some(upload.clone());
            }
        }
        self.tell();
    }

    /// Sets the best run's state when `run` is still the current one; else it was
    /// cancelled or replaced: `false`, and nothing is set.
    fn set_best(&self, run: u64, best: BestRun) -> bool {
        {
            let mut state = lock(&self.state);
            if state.best_generation != run {
                return false;
            }
            state.view.best_run = best;
        }
        self.tell();
        true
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
    /// Searches the sources of `target`, a movie, an episode, a book or a person of
    /// `library`, at once. `listener` is called on each change, on the copy's runtime.
    pub fn new(
        copy: ServerCopy,
        library: &str,
        target: impl Into<SourceTarget>,
        listener: impl Fn() + Send + Sync + 'static,
    ) -> Sources {
        let previews = Previews::new(copy.clone(), library);
        let sources = Sources {
            shared: Arc::new(Shared {
                copy,
                library: library.to_owned(),
                previews,
                target: target.into(),
                listener: Arc::new(listener),
                state: Mutex::default(),
                best_signal: Arc::new(Notify::new()),
            }),
        };
        sources.search_again();
        sources
    }

    /// What the search found so far.
    pub fn view(&self) -> SourcesView {
        self.shared.view()
    }

    /// Sets the viewer's order of quality classes ([`QualityOrder::default`] until
    /// set): `best`, `ranked`, and Play Best and Add Best follow it from now on (a
    /// run already trying keeps the order it started with). The search goes on.
    pub fn set_quality(&self, quality: QualityOrder) {
        {
            let mut state = lock(&self.shared.state);
            let view = &mut state.view;
            view.quality = quality;
            view.best = view.ranked().first().map(|result| result.key.clone());
        }
        self.shared.tell();
    }

    /// Searches again from scratch. A best run under way stops.
    pub fn search_again(&self) {
        self.search(false);
    }

    /// [`Self::search_again`], the server reading the sources again instead of answering
    /// what it keeps of them (a person's medias, see [`SourceGroup::checked`]).
    pub fn refresh(&self) {
        self.search(true);
    }

    fn search(&self, refresh: bool) {
        let generation = {
            let mut state = lock(&self.shared.state);
            for task in state.tasks.drain(..) {
                task.abort();
            }
            state.generation += 1;
            state.best_generation += 1;
            state.found = Found::default();
            self.shared.previews.clear();
            state.view = SourcesView {
                searching: true,
                quality: std::mem::take(&mut state.view.quality),
                ..Default::default()
            };
            state.view.summary = summary(&state.view);
            state.generation
        };
        self.shared.best_signal.notify_waiters();
        self.follow_uploads();
        self.run(generation, None, None, refresh);
        self.shared.tell();
    }

    /// Stops the search and everything under way: more results, Add, Play Best and
    /// Add Best, the follow of the server's downloads. What was found stays; a
    /// download the server started goes on. [`Self::search_again`] starts again.
    pub fn stop(&self) {
        {
            let mut state = lock(&self.shared.state);
            for task in state.tasks.drain(..) {
                task.abort();
            }
            state.generation += 1;
            state.best_generation += 1;
            let view = &mut state.view;
            view.searching = false;
            view.best_run = BestRun::Idle;
            for group in &mut view.groups {
                group.loading_more = false;
            }
            view.summary = summary(view);
        }
        self.shared.best_signal.notify_waiters();
        self.shared.tell();
    }

    /// The next results of a source.
    pub fn more(&self, source_id: &str) {
        let (generation, page_key) = {
            let mut state = lock(&self.shared.state);
            let state = &mut *state;
            let generation = state.generation;
            let Some(group) = (state.view.groups.iter_mut()).find(|g| g.source_id == source_id)
            else {
                return;
            };
            let Some(page_key) =
                (state.found.pages.get(source_id).cloned()).filter(|_| !group.loading_more)
            else {
                return;
            };
            group.loading_more = true;
            (generation, page_key)
        };
        self.run(
            generation,
            Some(source_id.to_owned()),
            Some(page_key),
            false,
        );
        self.shared.tell();
    }

    /// Follows the server's downloads of the results added, by their upload ids, and
    /// their preparations, by their processing ids.
    fn follow_uploads(&self) {
        let mut events = self.shared.copy.mirror().subscribe();
        let weak = Arc::downgrade(&self.shared);
        let future = async move {
            loop {
                let event = events.recv().await;
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                match event {
                    Ok(MirrorEvent::Upload(message)) => shared.uploaded(*message),
                    Ok(MirrorEvent::RequestProcessing(message)) => shared.processed(&message),
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                }
            }
        };
        let task = spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
        lock(&self.shared.state).tasks.push(task);
    }

    /// `refresh`: see [`Self::refresh`].
    fn run(
        &self,
        generation: u64,
        source: Option<String>,
        page_key: Option<String>,
        refresh: bool,
    ) {
        let weak = Arc::downgrade(&self.shared);
        let shared = &self.shared;
        let api = shared.copy.mirror().library_api(&shared.library);
        let target = shared.target.clone();
        let future = async move {
            let result = async {
                let api = api.ok_or_else(not_connected)?;
                let sources: Vec<String> = source.iter().cloned().collect();
                let mut stream = match &target {
                    SourceTarget::Movie(movie) => {
                        api.search_movie_medias_stream(movie, None, &sources, page_key.as_deref())
                            .await?
                    }
                    SourceTarget::Book(book) => {
                        api.search_book_medias_stream(book, None, &sources, page_key.as_deref())
                            .await?
                    }
                    SourceTarget::Person(person) => {
                        api.search_person_medias_stream(
                            person,
                            None,
                            &sources,
                            page_key.as_deref(),
                            refresh,
                        )
                        .await?
                    }
                    SourceTarget::Episode {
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
                    SourceTarget::Season { serie, season } => {
                        api.search_season_medias_stream(
                            serie,
                            *season,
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
                        let state = &mut *state;
                        let previews = apply(&mut state.view, &mut state.found, event);
                        shared.previews.insert(previews, &shared.target);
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
                let state = &mut *state;
                let view = &mut state.view;
                match &source {
                    Some(source) => {
                        if let Some(group) = view.groups.iter_mut().find(|g| &g.source_id == source)
                        {
                            group.loading_more = false;
                            if result.is_err() {
                                state.found.pages.remove(source);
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
            if source.is_none() {
                shared.best_signal.notify_waiters();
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
        Ok(match self.play_stream(key, file).await? {
            Some(stream) => SourcePlay::Url(stream.url),
            None => SourcePlay::NotYet,
        })
    }

    /// [`Self::play`], with the file's name and type: `None` when not played yet.
    pub async fn play_stream(&self, key: &str, file: Option<&str>) -> Result<Option<SourceStream>> {
        self.shared.stop_episodes(key);
        let Some(mut request) = self.shared.request(key) else {
            return Ok(None);
        };
        if let Some(file) = file {
            request.selected_file = Some(file.to_owned());
        }
        let opening = SourceAction::Working("Opening…".into());
        self.set_action(key, opening.clone());
        // Stopped before its answer (the app gave up): not left at "Opening…".
        let _opening = Opening(&self.shared, key, opening);
        let api = self.api();
        let outcome = async { resolve_playable(request, &api?, &self.shared.target).await }.await;
        match outcome {
            Ok(Playable_::Play(stream)) => {
                self.set_action(key, SourceAction::Idle);
                Ok(Some(stream))
            }
            Ok(Playable_::PickFile(files)) => {
                self.set_action(key, SourceAction::ChooseFile(files));
                Ok(None)
            }
            Ok(Playable_::Add) => {
                self.set_action(key, SourceAction::AddToWatch);
                Ok(None)
            }
            Ok(Playable_::Wait(request)) => {
                self.shared.wait(key, *request);
                Ok(None)
            }
            Err(error) => {
                self.set_action(key, SourceAction::Failed(error.to_string()));
                Err(error)
            }
        }
    }

    /// Adds a result to the library: the server downloads it in the background (the
    /// file joins the title once there; its progress is [`SourceResult::upload`], the
    /// media it becomes [`SourceResult::media`]), or prepares it first. A pack is added
    /// whole. The result's action follows it, its download's end included. A person's
    /// post that holds several files asks which: its action lists them
    /// ([`SourceAction::ChooseFile`]), [`Self::add_files`] adds the ones chosen;
    /// [`Self::add_all`] adds every one without asking.
    pub fn add(&self, key: &str, file: Option<&str>) {
        self.start_add(key, AddHow::Ask(file.map(str::to_owned)));
    }

    /// [`Self::add`], every file of a person's post that holds several without asking,
    /// each its own download.
    pub fn add_all(&self, key: &str) {
        self.start_add(key, AddHow::All);
    }

    /// Adds `files` of result `key`, the names its [`SourceAction::ChooseFile`] lists,
    /// in their order, each its own download (the first followed as the result's).
    /// Nothing happens without a file.
    pub fn add_files(&self, key: &str, files: &[String]) {
        if !files.is_empty() {
            self.start_add(key, AddHow::Files(files.to_vec()));
        }
    }

    fn start_add(&self, key: &str, how: AddHow) {
        self.shared.stop_episodes(key);
        let found = {
            let state = lock(&self.shared.state);
            let pack = state.view.result(key).map(|result| result.pack);
            (state.found.downloads.get(key).cloned()).zip(pack)
        };
        let Some((download, pack)) = found else {
            return;
        };
        let Some(mut request) = download.requests.first().cloned() else {
            return;
        };
        if let AddHow::Ask(Some(file)) = &how {
            request.selected_file = Some(file.clone());
        }
        if !pack {
            request.upload_id = Some(self.shared.upload_id(key));
        }
        self.set_action(key, SourceAction::Working("Adding to your library…".into()));
        let weak = Arc::downgrade(&self.shared);
        let api = self.api();
        let (key, target) = (key.to_owned(), self.shared.target.clone());
        let future = async move {
            let outcome = async {
                let api = api?;
                if pack {
                    let group = pack_for(&download, &target);
                    api.download_medias_in_background(&group).await?;
                    return Ok(Added::Done(SourceAction::Added));
                }
                match how {
                    AddHow::Ask(_) => add_request(&api, request, &target, Several::Ask).await,
                    AddHow::All => add_request(&api, request, &target, Several::All).await,
                    AddHow::Files(names) => add_chosen(&api, request, &names, &target).await,
                }
            }
            .await;
            let action = match outcome {
                Ok(Added::Done(action)) => action,
                Ok(Added::Wait(request)) => {
                    if let Some(shared) = weak.upgrade() {
                        shared.wait(&key, *request);
                    }
                    return;
                }
                Err(error) => SourceAction::Failed(error.to_string()),
            };
            if let Some(shared) = weak.upgrade() {
                shared.update(&key, |result| {
                    // Its download may have ended already (failed, a file to choose).
                    if matches!(result.action, SourceAction::Working(_)) {
                        result.action = action.clone();
                    }
                });
            }
        };
        let task = spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
        lock(&self.shared.state).tasks.push(task);
    }

    /// A season's search ([`SourceTarget::Season`]): adds `files` of result `key`, the
    /// names its [`SourceAction::ChooseFile`] lists, each to its episode
    /// ([`SourceFile::episode`]), one after the other in the background. The result
    /// says how far it is ("Adding episode 3 of 10…"), then [`SourceAction::Added`], or
    /// what failed. A file that waits for the user's choice stops there: its choice
    /// shows. A file without an episode is left out; nothing happens for another target.
    pub fn add_episodes(&self, key: &str, files: &[String]) {
        let SourceTarget::Season { serie, season } = self.shared.target.clone() else {
            return;
        };
        let chosen = {
            let state = lock(&self.shared.state);
            let listed = match state.view.result(key).map(|result| &result.action) {
                Some(SourceAction::ChooseFile(listed)) => listed.clone(),
                _ => Vec::new(),
            };
            (files.iter())
                .filter_map(|name| {
                    let file = listed.iter().find(|file| &file.name == name)?;
                    Some((name.clone(), file.episode?))
                })
                .collect::<Vec<_>>()
        };
        // Each file once, episode by episode.
        let mut seen = std::collections::HashSet::new();
        let mut chosen: Vec<(String, u32)> = (chosen.into_iter())
            .filter(|(name, _)| seen.insert(name.clone()))
            .collect();
        chosen.sort_by_key(|(_, episode)| *episode);
        let Some(request) = self.shared.request(key).filter(|_| !chosen.is_empty()) else {
            return;
        };
        let total = chosen.len();
        let run = self.shared.start_episodes(key);
        self.set_action(key, SourceAction::Working(adding_episode(0, total)));
        let weak = Arc::downgrade(&self.shared);
        let api = self.api();
        let key = key.to_owned();
        let future = async move {
            let shown = std::sync::atomic::AtomicUsize::new(0);
            // Goes on while the search is kept and the result not asked anything else.
            let progress = |index: usize| {
                let Some(shared) = weak.upgrade() else {
                    return false;
                };
                if !shared.episodes_current(&key, run) {
                    return false;
                }
                if shown.swap(index, std::sync::atomic::Ordering::Relaxed) != index {
                    shared.update(&key, |result| {
                        result.action = SourceAction::Working(adding_episode(index, total));
                    });
                }
                true
            };
            let outcome = match api {
                Ok(api) => {
                    add_season_files(&api, &request, &serie, season, &chosen, progress).await
                }
                Err(error) => SeasonAdded {
                    failed: total,
                    error: Some((None, error.to_string())),
                    ..Default::default()
                },
            };
            let Some(shared) = weak.upgrade() else {
                return;
            };
            // Put back or asked something else meanwhile: that stays.
            if outcome.stopped || !shared.episodes_current(&key, run) {
                return;
            }
            shared.stop_episodes(&key);
            if let Some(waiting) = outcome.wait {
                shared.wait(&key, waiting.request);
                return;
            }
            let action = match outcome.error {
                None => SourceAction::Added,
                Some((episode, error)) => {
                    SourceAction::Failed(season_failure(outcome.added, total, episode, &error))
                }
            };
            shared.update(&key, |result| result.action = action.clone());
        };
        let task = spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
        lock(&self.shared.state).tasks.push(task);
    }

    /// A result's small picture ([`SourceResult::thumb`]), through the server and its
    /// plugins: a post's, even of several files.
    pub async fn thumb(&self, key: &str) -> Result<Vec<u8>> {
        let request = (self.shared.request(key))
            .ok_or_else(|| Error::malformed("this result is gone", None))?;
        let thumb = (request.thumbnail)
            .ok_or_else(|| Error::malformed("this result has no picture", None))?;
        self.api()?.process_request_bytes(&thumb).await
    }

    /// What the results' previews load ([`SourceResult::previews`],
    /// [`Self::album_previews`]), for a viewer: the same as [`Self::preview_image`],
    /// [`Self::preview_thumb`] and [`Self::preview_url`].
    pub fn previews(&self) -> Previews {
        self.shared.previews.clone()
    }

    /// A picture of a source, whole ([`PreviewKind::Image`]), through the server and
    /// its plugins ([`Previews::image`]).
    pub async fn preview_image(&self, preview: &SourcePreview) -> Result<Vec<u8>> {
        self.shared.previews.image(preview).await
    }

    /// A picture of a source, small: the source's thumbnail when it has one, else the
    /// picture ([`Previews::thumb`]).
    pub async fn preview_thumb(&self, preview: &SourcePreview) -> Result<Vec<u8>> {
        self.shared.previews.thumb(preview).await
    }

    /// The URL a player opens for a video of a source ([`PreviewKind::Video`]), even
    /// for a title whose files are never played here (a book) ([`Previews::url`]).
    pub async fn preview_url(&self, preview: &SourcePreview) -> Result<String> {
        self.shared.previews.url(preview).await
    }

    /// The pictures and videos of an album ([`SourceResult::album`]), in order: asks
    /// the server for its files when its source did not list them.
    pub async fn album_previews(&self, key: &str) -> Result<Vec<SourcePreview>> {
        let Some(request) = self.shared.request(key) else {
            return Ok(vec![]);
        };
        let previews = album_previews(&self.api()?, key, request).await?;
        let shown = previews
            .iter()
            .map(|(preview, _)| preview.clone())
            .collect();
        self.shared.previews.insert(previews, &self.shared.target);
        Ok(shown)
    }

    /// Verify's end on result `key`: stores the session the browser gave
    /// ([`SiteCheck::session`](crate::app::blockers::SiteCheck::session)), then puts
    /// the result back to Play and Add to Library ([`Self::reset`]): the app plays it
    /// again when the target plays ([`SourceTarget::plays`]). A failure leaves the
    /// result as it is; its text is
    /// [`session_failure`](crate::app::blockers::session_failure).
    pub async fn store_session(
        &self,
        key: &str,
        session: &crate::types::blocker::SiteSession,
    ) -> std::result::Result<(), String> {
        let api = (self.shared.copy.api()).ok_or_else(|| {
            crate::app::blockers::session_failure("save the check", &not_connected())
        })?;
        api.set_site_session(session)
            .await
            .map_err(|error| crate::app::blockers::session_failure("save the check", &error))?;
        self.reset(key);
        Ok(())
    }

    /// Puts a result back to Play and Add to Library (after a failure, to leave the
    /// file choice, or the user's choice: Cancel, Open in Browser).
    pub fn reset(&self, key: &str) {
        self.shared.stop_episodes(key);
        lock(&self.shared.state).found.waiting.remove(key);
        self.set_action(key, SourceAction::Idle);
    }

    /// Prepare, the user's choice on a result a service must fetch first
    /// ([`SourceAction::Choice`]): the server's add flow, in the background. Once
    /// ready, the server downloads it into the library, joined to the title; its
    /// progress is [`SourceResult::preparing`], then [`SourceResult::upload`]. Does
    /// nothing for a result that does not wait.
    pub fn prepare(&self, key: &str) {
        self.shared.stop_episodes(key);
        let Some(mut request) = lock(&self.shared.state).found.waiting.remove(key) else {
            return;
        };
        request.upload_id = Some(self.shared.upload_id(key));
        lock(&self.shared.state).found.preparing += 1;
        self.set_action(key, SourceAction::Working("Preparing…".into()));
        let weak = Arc::downgrade(&self.shared);
        let api = self.api();
        let (key, target) = (key.to_owned(), self.shared.target.clone());
        let future = async move {
            let outcome = async { prepare(&api?, request, &target).await }.await;
            let Some(shared) = weak.upgrade() else {
                return;
            };
            let early = {
                let mut state = lock(&shared.state);
                let found = &mut state.found;
                found.preparing = found.preparing.saturating_sub(1);
                let early = (outcome.as_ref().ok()).and_then(|p| found.early.remove(&p.id));
                if found.preparing == 0 {
                    found.early.clear();
                }
                early
            };
            match outcome {
                Ok(processing) => {
                    lock(&shared.state)
                        .found
                        .processings
                        .insert(processing.id.clone(), key.clone());
                    // An event that came before the answer is newer than it.
                    let (progress, failed) = match &early {
                        Some((action, latest)) => prepare_change(action, latest),
                        None => (Some(PrepareProgress::of(&processing)), None),
                    };
                    shared.update(&key, |result| {
                        // Its download may have ended already (failed, a file to choose).
                        if !matches!(result.action, SourceAction::Working(_)) {
                            return;
                        }
                        result.action = match &failed {
                            Some(failed) => SourceAction::Failed(failed.clone()),
                            None => SourceAction::Preparing,
                        };
                        result.preparing = progress.clone();
                    });
                }
                Err(error) => shared.update(&key, |result| {
                    if matches!(result.action, SourceAction::Working(_)) {
                        result.action = SourceAction::Failed(error.to_string());
                    }
                }),
            }
        };
        let task = spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
        lock(&self.shared.state).tasks.push(task);
    }

    /// Play Best: once every source answered, tries the results from best to worst
    /// until one streams, and gives its URL. A source of several files plays the
    /// episode's file or a movie's main video, or is passed over, like one only the
    /// server can read. `None` when nothing streams ([`BestRun::Nothing`]) or the run
    /// was cancelled. [`SourcesView::best_run`] follows it; the results' actions stay.
    pub async fn play_best(&self) -> Option<String> {
        self.play_best_stream().await.map(|stream| stream.url)
    }

    /// [`Self::play_best`], with the file's name and type.
    pub async fn play_best_stream(&self) -> Option<SourceStream> {
        let run = self.start_best(BestAction::Play);
        // The future dropped before the end (the app left): the run stops showing.
        let _unfinished = Unfinished(&self.shared, run);
        let weak = Arc::downgrade(&self.shared);
        let Tries {
            ranked,
            count,
            left_out,
        } = search_over(&weak, &self.shared.best_signal, run).await?;
        if ranked.is_empty() {
            let nothing = nothing(BestAction::Play, count, left_out, 0, None);
            self.shared.set_best(run, nothing);
            return None;
        }
        let total = ranked.len();
        for (index, (result, request)) in ranked.iter().enumerate() {
            let trying = BestRun::trying(BestAction::Play, result, index, total);
            if !self.shared.set_best(run, trying) {
                return None;
            }
            let api = self.api();
            let outcome =
                async { resolve_playable(request.clone(), &api?, &self.shared.target).await }.await;
            // No file fits, only the server can read it, or it failed: the next one.
            if let Ok(Playable_::Play(stream)) = outcome {
                // Cancelled meanwhile: a late stream opens no player.
                return self.shared.set_best(run, BestRun::Idle).then_some(stream);
            }
        }
        let nothing = nothing(BestAction::Play, count, left_out, total, None);
        self.shared.set_best(run, nothing);
        None
    }

    /// Add Best: once every source answered, tries the results from best to worst
    /// until the server adds one (it downloads it, or prepares it first). A source of
    /// several files adds the episode's file or a movie's main video, or is passed
    /// over. Runs in the background; [`SourcesView::best_run`] follows it, the
    /// results' actions stay (the one added gets its download and media, as Add).
    pub fn add_best(&self) {
        let run = self.start_best(BestAction::Add);
        let weak = Arc::downgrade(&self.shared);
        let signal = Arc::clone(&self.shared.best_signal);
        let target = self.shared.target.clone();
        let future = async move { add_best(weak, signal, run, target).await };
        let task = spawn(self.shared.copy.runtime().as_ref(), Box::pin(future));
        lock(&self.shared.state).tasks.push(task);
    }

    /// Stops Play Best or Add Best, back to [`BestRun::Idle`]. A download the server
    /// already started goes on.
    pub fn cancel_best(&self) {
        {
            let mut state = lock(&self.shared.state);
            state.best_generation += 1;
            state.view.best_run = BestRun::Idle;
        }
        self.shared.best_signal.notify_waiters();
        self.shared.tell();
    }

    /// Starts a best run, replacing one under way: its number.
    fn start_best(&self, action: BestAction) -> u64 {
        let run = {
            let mut state = lock(&self.shared.state);
            state.best_generation += 1;
            state.view.best_run = if state.view.searching {
                BestRun::Searching(action)
            } else {
                BestRun::Idle
            };
            state.best_generation
        };
        self.shared.best_signal.notify_waiters();
        self.shared.tell();
        run
    }

    fn api(&self) -> Result<LibraryApi> {
        self.shared.api()
    }

    fn set_action(&self, key: &str, action: SourceAction) {
        self.shared
            .update(key, |result| result.action = action.clone());
    }
}

fn not_connected() -> Error {
    Error::Network {
        message: "Connect to the server to search for sources.".to_owned(),
        path: None,
    }
}

/// Puts result `.1` back to [`SourceAction::Idle`] when dropped while its action is
/// still `.2`, the one a play set: a play stopped before its answer.
struct Opening<'a>(&'a Shared, &'a str, SourceAction);

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        let mut changed = false;
        {
            let mut state = lock(&self.0.state);
            // Every group showing the result (two sources may find the same).
            for result in (state.view.groups.iter_mut()).flat_map(|g| g.results.iter_mut()) {
                if result.key == self.1 && result.action == self.2 {
                    result.action = SourceAction::Idle;
                    changed = true;
                }
            }
        }
        if changed {
            self.0.tell();
        }
    }
}

// --- Play Best and Add Best

/// Puts run `.1` back to [`BestRun::Idle`] when dropped while it still waits or
/// tries.
struct Unfinished<'a>(&'a Shared, u64);

impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.0.state);
            if state.best_generation != self.1 || !state.view.best_run.is_running() {
                return;
            }
            state.view.best_run = BestRun::Idle;
        }
        self.0.tell();
    }
}

/// What a best run may try, once the search is over.
struct Tries {
    /// The results to try, ranked, each with what it was found as.
    ranked: Vec<(SourceResult, RsRequest)>,
    /// How many results the search found.
    count: usize,
    /// Results were left out because their class is turned off.
    left_out: bool,
}

/// Waits until the search is over, then gives what a best run may try. `None` once
/// run `run` is cancelled or replaced.
async fn search_over(shared: &Weak<Shared>, signal: &Notify, run: u64) -> Option<Tries> {
    loop {
        // Made before looking: it hears the search end even if it ends meanwhile.
        let told = signal.notified();
        {
            let shared = shared.upgrade()?;
            let state = lock(&shared.state);
            if state.best_generation != run {
                return None;
            }
            if !state.view.searching {
                let view = &state.view;
                let results = view.groups.iter().flat_map(|g| g.results.iter());
                let count = results.clone().count();
                let left_out = results
                    .filter(|result| !result.pack)
                    .any(|result| !view.quality.ranks(result));
                let ranked = (view.ranked().into_iter())
                    .filter_map(|result| {
                        let download = state.found.downloads.get(&result.key)?;
                        Some((result.clone(), download.requests.first()?.clone()))
                    })
                    .collect();
                return Some(Tries {
                    ranked,
                    count,
                    left_out,
                });
            }
        }
        told.await;
    }
}

/// Why a best run found nothing: no result, none to try (in a class turned off when
/// results were `left_out`, else packs only), or none of the `tried` that streamed
/// or was added.
fn nothing(
    action: BestAction,
    count: usize,
    left_out: bool,
    tried: usize,
    last_error: Option<String>,
) -> BestRun {
    let message = if count == 0 {
        "No sources found.".to_owned()
    } else if tried == 0 && left_out {
        format!("None of the {count} sources match your quality settings.")
    } else if tried == 0 {
        format!("None of the {count} sources can be tried.")
    } else {
        match action {
            BestAction::Play => format!(
                "None of the {tried} sources could be streamed. Add one to your library instead."
            ),
            BestAction::Add => match last_error {
                Some(error) => {
                    format!("None of the {tried} sources could be added. Last error: {error}")
                }
                None => format!("None of the {tried} sources could be added."),
            },
        }
    };
    BestRun::Nothing { action, message }
}

/// Sets the best run's state when `run` is still the current one.
fn set_best(shared: &Weak<Shared>, run: u64, best: BestRun) -> bool {
    shared.upgrade().is_some_and(|s| s.set_best(run, best))
}

fn is_current(shared: &Weak<Shared>, run: u64) -> bool {
    (shared.upgrade()).is_some_and(|s| lock(&s.state).best_generation == run)
}

/// Add Best's run (see [`Sources::add_best`]).
async fn add_best(shared: Weak<Shared>, signal: Arc<Notify>, run: u64, target: SourceTarget) {
    let Some(Tries {
        ranked,
        count,
        left_out,
    }) = search_over(&shared, &signal, run).await
    else {
        return;
    };
    let total = ranked.len();
    let mut last_error = None;
    for (index, (result, request)) in ranked.iter().enumerate() {
        if !set_best(
            &shared,
            run,
            BestRun::trying(BestAction::Add, result, index, total),
        ) {
            return;
        }
        // Not kept while it waits on the server: a dropped `Sources` stops the run.
        let api = (shared.upgrade()).map_or_else(
            || Err(not_connected()),
            |s| {
                let upload_id = s.upload_id(&result.key);
                s.api().map(|api| (api, upload_id))
            },
        );
        let step = match api {
            Ok((api, upload_id)) => {
                let request = RsRequest {
                    upload_id: Some(upload_id),
                    ..request.clone()
                };
                (resolve_add(&api, request, &target).await).map(|step| (api, step))
            }
            Err(error) => Err(error),
        };
        let (api, step) = match step {
            Ok(step) => step,
            Err(error) => {
                last_error = Some(error.to_string());
                continue;
            }
        };
        // A season: every episode of the first source holding several.
        if let SourceTarget::Season { serie, season } = &target {
            let AddStep::ChooseFile(files) = step else {
                // One file, or one waiting for a person: not the season.
                continue;
            };
            let episodes = season_episodes(&files);
            if episodes.len() < 2 {
                continue;
            }
            if !set_best(&shared, run, BestRun::saving(result, index, total)) {
                return;
            }
            // Cancelled or replaced: no other episode is asked for.
            let current = |_| is_current(&shared, run);
            let outcome = add_season_files(&api, request, serie, *season, &episodes, current).await;
            if outcome.stopped || !is_current(&shared, run) {
                return;
            }
            if outcome.added > 0 {
                // An episode waiting for a choice shows it on its source.
                if let (Some(waiting), Some(shared)) = (&outcome.wait, shared.upgrade()) {
                    shared.wait(&result.key, waiting.request.clone());
                }
                set_best(&shared, run, BestRun::added_episodes(result, &outcome));
                return;
            }
            if let Some((_, error)) = outcome.error {
                last_error = Some(error);
            }
            continue;
        }
        let added = match step {
            // No file fits, or a person must act: the next one.
            AddStep::ChooseFile(_) => continue,
            AddStep::Wait(request) if request.status != RsRequestStatus::RequireAdd => continue,
            // Add Best is the user's choice to have the server get it: prepared.
            AddStep::Wait(request) => {
                if !is_current(&shared, run) {
                    return;
                }
                prepare(&api, request, &target).await.map(|_| true)
            }
            AddStep::Save(request) => {
                if !set_best(&shared, run, BestRun::saving(result, index, total)) {
                    return;
                }
                save(&api, &request, &target).await.map(|()| false)
            }
        };
        match added {
            Ok(queued) => {
                set_best(&shared, run, BestRun::added(result, queued));
                return;
            }
            Err(error) => last_error = Some(error.to_string()),
        }
    }
    set_best(
        &shared,
        run,
        nothing(BestAction::Add, count, left_out, total, last_error),
    );
}

/// Adds a search event to the view: a new source's group, or more of a source's; what
/// its results were found as goes to `found`. Gives what their previews load.
#[must_use]
fn apply(view: &mut SourcesView, found: &mut Found, event: SseLookupSearchEvent) -> Vec<Preview> {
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
    let mut results = Vec::new();
    let mut previews = Vec::new();
    for download in downloads {
        let Some((result, shown)) = source_result(&download) else {
            continue;
        };
        previews.extend(shown);
        found.downloads.insert(result.key.clone(), download);
        results.push(result);
    }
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
            group.has_more = has_more;
            group.loading_more = false;
        }
        None if results.is_empty() => return previews,
        None => view.groups.push(SourceGroup {
            name: source_label(&event.source_name),
            source_id: event.source_id.clone(),
            results,
            has_more,
            loading_more: false,
            checked: event.checked,
        }),
    }
    match event.next_page_key {
        Some(page) => found.pages.insert(event.source_id, page),
        None => found.pages.remove(&event.source_id),
    };
    view.best = view.ranked().first().map(|result| result.key.clone());
    view.summary = summary(view);
    previews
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

/// "jackett_lookup" → "Jackett Lookup"; a word with a hyphen is kept ("Twitter
/// (gallery-dl)").
pub fn source_label(name: &str) -> String {
    name.split(['_', ' '])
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

/// The page of a request on its site, to open in a browser: its `origin_url` (a post's
/// page, when its URL is a file), else its URL; none when neither is a web address (a
/// magnet).
pub fn web_link(request: &RsRequest) -> Option<String> {
    [request.origin_url.as_deref(), Some(request.url.as_str())]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|url| url.starts_with("https://") || url.starts_with("http://"))
        .map(str::to_owned)
}

/// Where a request's file is: the host of its URL (`www.` aside), not of its post's page;
/// none when its URL isn't a web address (a magnet).
pub fn link_host(request: &RsRequest) -> Option<String> {
    let url = url::Url::parse(request.url.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    (!host.is_empty()).then(|| host.to_owned())
}

/// A download found as a result, and its previews with what they load; `None` for a
/// download of nothing.
fn source_result(download: &RsGroupDownload) -> Option<(SourceResult, Vec<Preview>)> {
    let request = download.requests.first()?;
    let pack = download.group && download.requests.len() > 1;
    let name = if pack {
        (download.group_filename.clone()).unwrap_or_else(|| display_name(request))
    } else {
        display_name(request)
    };
    let video = video_tier(request);
    let audio_tiers = audio_tiers(request);
    let audio = audio_tiers[0];
    let channels = channels(request);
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
    let layout = match channels {
        8 => Some("7.1"),
        6 => Some("5.1"),
        _ => None,
    };
    badges.extend(layout.map(str::to_owned));
    let heading: Vec<&str> = quality.iter().copied().chain(layout).collect();
    let label = match heading.is_empty() {
        true => "Unknown quality".to_owned(),
        false => heading.join(" · "),
    };
    let mut details = Vec::new();
    let size = if pack {
        let size: u64 = download.requests.iter().filter_map(request_size).sum();
        Some(size).filter(|size| *size > 0)
    } else {
        request_size(request)
    };
    if let Some(size) = size {
        details.push(text::bytes(size));
    }
    let files = match pack {
        true => download.requests.len(),
        false => request.files.as_ref().map_or(0, Vec::len),
    };
    if files > 1 {
        details.push(format!("{files} files"));
    }
    if let Some(language) = request.language.as_deref().filter(|l| !l.is_empty()) {
        details.push(language.to_owned());
    }
    if let Some(plugin) = request.plugin_name.as_deref().filter(|p| !p.is_empty()) {
        details.push(source_label(plugin));
    }
    let key = format!(
        "{}\n{}",
        request.url,
        request.selected_file.as_deref().unwrap_or_default()
    );
    let previews = result_previews(&key, download, pack);
    let pack_files = match pack {
        true => download.requests.iter().map(display_name).collect(),
        false => Vec::new(),
    };
    let result = SourceResult {
        name,
        details: details.join(" · "),
        quality: quality.join(" · "),
        label,
        badges,
        video,
        audio,
        audio_tiers,
        channels,
        size,
        pack_files,
        previews: previews
            .iter()
            .map(|(preview, _)| preview.clone())
            .collect(),
        instant: request.instant == Some(true),
        exact: download.match_type == Some(RsLookupMatchType::ExactId),
        pack,
        kind: request.kind.clone(),
        date: request.created.map(text::day),
        title: (request.title.clone()).filter(|t| !t.trim().is_empty()),
        description: (request.description.clone()).filter(|d| !d.trim().is_empty()),
        link: web_link(request),
        host: link_host(request),
        thumb: request.thumbnail.is_some(),
        action: match download.in_library {
            true => SourceAction::Added,
            false => SourceAction::Idle,
        },
        upload: None,
        preparing: None,
        media: None,
        key,
    };
    Some((result, previews))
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

/// Ranks: video class, audio class (their places in the viewer's order), cached
/// first, more channels, larger.
type RankKey = (
    usize,
    usize,
    bool,
    std::cmp::Reverse<u32>,
    std::cmp::Reverse<u64>,
);

/// A result's rank by `quality`: `None` when its video class, or every audio class
/// it has, is turned off.
fn rank_key(result: &SourceResult, quality: &QualityOrder) -> Option<RankKey> {
    let video = quality.video_rank(result.video)?;
    let audio = (result.audio_tiers.iter())
        .filter_map(|tier| quality.audio_rank(*tier))
        .min()?;
    Some((
        video,
        audio,
        !result.instant,
        std::cmp::Reverse(result.channels),
        std::cmp::Reverse(result.size.unwrap_or(0)),
    ))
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

/// A book's file: an e-book, a PDF or a comic archive.
fn is_book_file(file: &RsRequestFiles) -> bool {
    let name = file.name.to_lowercase();
    let by_name = [
        ".epub", ".pdf", ".cbz", ".cbr", ".cb7", ".mobi", ".azw", ".azw3", ".fb2", ".djvu",
    ]
    .iter()
    .any(|ext| name.ends_with(ext));
    let by_mime = (file.mime.as_deref()).is_some_and(|mime| {
        mime == "application/epub+zip" || mime == "application/pdf" || mime.contains("comicbook")
    });
    by_name || by_mime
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

/// The files of a source, the episode's video first, then videos by size; for a book,
/// its files by size; for a season, its episodes in order, then the other videos.
pub fn sort_files(files: &[RsRequestFiles], target: &SourceTarget) -> Vec<SourceFile> {
    let (episode, season) = match target {
        SourceTarget::Episode { season, number, .. } => (Some((*season, *number)), None),
        SourceTarget::Season { season, .. } => (None, Some(*season)),
        SourceTarget::Movie(_) | SourceTarget::Book(_) | SourceTarget::Person(_) => (None, None),
    };
    let book = matches!(target, SourceTarget::Book(_));
    // A person's post: every file, in its order.
    let person = matches!(target, SourceTarget::Person(_));
    let wanted = |file: &RsRequestFiles| match book {
        true => is_book_file(file),
        false => person || is_video_file(file),
    };
    // A season's episode: a video of the season, the largest of its episode (not a
    // sample of it).
    let in_season = |file: &RsRequestFiles| {
        (season.zip(single_episode(file)))
            .filter(|(season, (found, _))| season == found && wanted(file))
            .map(|(_, (_, episode))| episode)
    };
    let mut largest: HashMap<u32, (u64, usize)> = HashMap::new();
    for (ix, file) in files.iter().enumerate() {
        if let Some(episode) = in_season(file) {
            let kept = largest.entry(episode).or_insert((file.size, ix));
            if file.size > kept.0 {
                *kept = (file.size, ix);
            }
        }
    }
    let mut files: Vec<(usize, &RsRequestFiles, bool, Option<u32>)> = (files.iter().enumerate())
        .map(|(ix, file)| {
            let of_season = in_season(file)
                .filter(|episode| largest.get(episode).is_some_and(|(_, kept)| *kept == ix));
            let matches = (episode.is_some() && file_episode(file) == episode && wanted(file))
                || (book && wanted(file))
                || of_season.is_some();
            (ix, file, matches, of_season)
        })
        .collect();
    if !person {
        files.sort_by_key(|(ix, file, matches, of_season)| {
            let (episode, size) = (of_season.unwrap_or(u32::MAX), file.size);
            (
                !matches,
                episode,
                !wanted(file),
                std::cmp::Reverse(size),
                *ix,
            )
        });
    }
    (files.into_iter())
        .map(|(_, file, matches, episode)| {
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
                episode,
            }
        })
        .collect()
}

/// The file to use without asking: the episode's video, a movie's main video, or a
/// book's largest file.
fn best_file(files: &[RsRequestFiles], target: &SourceTarget) -> Option<String> {
    let sorted = sort_files(files, target);
    let first = sorted.first()?;
    match target {
        SourceTarget::Episode { .. } | SourceTarget::Book(_) => {
            first.matches.then(|| first.name.clone())
        }
        SourceTarget::Movie(_) => {
            let file = files.iter().find(|f| f.name == first.name)?;
            is_video_file(file).then(|| first.name.clone())
        }
        // A post's files are all its: they are added together, or one chosen. A
        // season's episodes are chosen ([`Sources::add_episodes`]).
        SourceTarget::Person(_) | SourceTarget::Season { .. } => None,
    }
}

// --- Play and add

/// What a source needs before it plays.
enum Playable_ {
    Play(SourceStream),
    PickFile(Vec<SourceFile>),
    /// Only the server can read it.
    Add,
    /// It waits for the user's choice (`requireAdd`, `requireUser`).
    Wait(Box<RsRequest>),
}

/// Processes a source until it gives a URL a player opens: public URLs as they are,
/// private ones through the server (a share URL: players cannot send the token). A
/// source with several files gets one picked, or asks.
async fn resolve_playable(
    request: RsRequest,
    api: &LibraryApi,
    target: &SourceTarget,
) -> Result<Playable_> {
    // A book's file is read once in the library.
    if !target.plays() {
        return Ok(Playable_::Add);
    }
    resolve_url(request, api, target).await
}

/// [`resolve_playable`] whatever the title: a video previewed plays even for a book.
async fn resolve_url(
    request: RsRequest,
    api: &LibraryApi,
    target: &SourceTarget,
) -> Result<Playable_> {
    let mut current = request;
    for pass in 0.. {
        let files = current.files.clone().unwrap_or_default();
        if current.selected_file.is_none() && files.len() == 1 {
            current.selected_file = Some(files[0].name.clone());
        }
        if readiness::waits(&current) {
            return Ok(Playable_::Wait(Box::new(current)));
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
            // A magnet link: the server downloads it, a player cannot open it.
            if !player_opens(&current.url) {
                return Ok(Playable_::Add);
            }
            return Ok(Playable_::Play(stream(current.url.clone(), &current)));
        }
        if pass > 0 && current.status == RsRequestStatus::FinalPrivate {
            // The request itself (headers, cookies, manifest): no plugin runs again.
            let url = api.request_share_stream_url(&current).await?;
            return Ok(Playable_::Play(stream(url, &current)));
        }
        if pass == 3 {
            break;
        }
        let chosen = current.selected_file.clone();
        current = match api.process_request_answer(&current).await? {
            ProcessedRequest::Request(request) => *request,
            ProcessedRequest::ServerOnly => return Ok(Playable_::Add),
        };
        if current.selected_file.is_none() {
            current.selected_file = chosen;
        }
    }
    Err(Error::malformed("This source can’t be played.", None))
}

/// Whether a player opens a public URL: http, https or a file. Any other (a
/// `magnet:` link) needs the server to download it first.
fn player_opens(url: &str) -> bool {
    let scheme = (url.split_once(':')).map(|(scheme, _)| scheme.to_ascii_lowercase());
    matches!(scheme.as_deref(), Some("http" | "https" | "file"))
}

/// A processed source as a player opens it from `url`: its chosen file's name and
/// type, else its own.
fn stream(url: String, request: &RsRequest) -> SourceStream {
    let chosen = (request.selected_file.as_ref())
        .and_then(|name| request.files.as_ref()?.iter().find(|f| &f.name == name));
    SourceStream {
        url,
        name: (request.selected_file.clone()).unwrap_or_else(|| display_name(request)),
        mime: (chosen.and_then(|file| file.mime.clone())).or_else(|| request.mime.clone()),
    }
}

/// What [`Sources::add`], [`Sources::add_all`] and [`Sources::add_files`] add.
enum AddHow {
    /// The result, its file chosen when given; a person's post of several files asks.
    Ask(Option<String>),
    /// Every file of a person's post, without asking.
    All,
    /// These files of the result.
    Files(Vec<String>),
}

/// What adding a source came to.
#[derive(Debug, PartialEq)]
enum Added {
    /// The result's action.
    Done(SourceAction),
    /// It waits for the user's choice: what Prepare would send.
    Wait(Box<RsRequest>),
}

/// What adding a person's post that holds several files does ([`add_request`]).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Several {
    /// The user chooses: its files are listed ([`SourceAction::ChooseFile`]).
    Ask,
    /// Every one, in its order.
    All,
}

/// Processes a source when needed, then has the server download it into the library,
/// or says it waits for the user's choice. A person's post of one file adds it; of
/// several, as `several` says.
async fn add_request(
    api: &LibraryApi,
    request: RsRequest,
    target: &SourceTarget,
    several: Several,
) -> Result<Added> {
    Ok(match resolve_add(api, request.clone(), target).await? {
        AddStep::Wait(request) => Added::Wait(Box::new(request)),
        AddStep::Save(request) => {
            save(api, &request, target).await?;
            Added::Done(SourceAction::Added)
        }
        AddStep::ChooseFile(files)
            if matches!(target, SourceTarget::Person(_))
                && (several == Several::All || files.len() == 1) =>
        {
            let names: Vec<String> = files.into_iter().map(|file| file.name).collect();
            add_chosen(api, request, &names, target).await?
        }
        AddStep::ChooseFile(files) => Added::Done(SourceAction::ChooseFile(files)),
    })
}

/// Adds `names`, files of `request`, in their order, each its own download: the first
/// keeps the request's upload id (the one the result follows), the others get theirs
/// from the server. Stops at a file that is not added at once (a choice, a wait).
async fn add_chosen(
    api: &LibraryApi,
    request: RsRequest,
    names: &[String],
    target: &SourceTarget,
) -> Result<Added> {
    for (index, name) in names.iter().enumerate() {
        let mut one = request.clone();
        one.selected_file = Some(name.clone());
        if index > 0 {
            one.upload_id = None;
        }
        match Box::pin(add_request(api, one, target, Several::Ask)).await? {
            Added::Done(SourceAction::Added) => {}
            other => return Ok(other),
        }
    }
    Ok(Added::Done(SourceAction::Added))
}

/// What adding a source takes.
enum AddStep {
    /// It waits for the user's choice (`requireAdd`, `requireUser`).
    Wait(RsRequest),
    /// The server downloads it into the library: [`save`].
    Save(RsRequest),
    /// No file fits: the user chooses.
    ChooseFile(Vec<SourceFile>),
}

/// Processes a source when needed, its file picked: what adding it takes. Adding
/// never asks for a permanent link: only a virtual library stores one, and the server
/// makes it. The request keeps its upload id (the download the result follows).
async fn resolve_add(
    api: &LibraryApi,
    request: RsRequest,
    target: &SourceTarget,
) -> Result<AddStep> {
    let upload_id = request.upload_id.clone();
    let keep_upload = |request: &mut RsRequest| {
        if request.upload_id.is_none() {
            request.upload_id = upload_id.clone();
        }
    };
    let mut resolved = request;
    let needs_file = |request: &RsRequest| {
        request.selected_file.is_none()
            && (request.status == RsRequestStatus::NeedFileSelection
                || request.files.as_ref().is_some_and(|f| !f.is_empty()))
    };
    let awaits_chosen = |request: &RsRequest| {
        request.status == RsRequestStatus::NeedFileSelection && request.selected_file.is_some()
    };
    if readiness::waits(&resolved) {
        return Ok(AddStep::Wait(resolved));
    }
    // Processing may list the files only then: a file is picked, and processed again.
    for pass in 0..2 {
        if needs_file(&resolved) {
            let files = resolved.files.clone().unwrap_or_default();
            match best_file(&files, target) {
                Some(file) => resolved.selected_file = Some(file),
                None => return Ok(AddStep::ChooseFile(sort_files(&files, target))),
            }
        } else if pass > 0 {
            break;
        }
        if resolved.status != RsRequestStatus::Unprocessed && !awaits_chosen(&resolved) {
            break;
        }
        let chosen = resolved.selected_file.clone();
        resolved = match api.process_request_answer(&resolved).await? {
            ProcessedRequest::Request(request) => *request,
            // Only the server can read it: it reads the request as it is.
            ProcessedRequest::ServerOnly => return Ok(AddStep::Save(resolved)),
        };
        keep_upload(&mut resolved);
        if resolved.selected_file.is_none() {
            resolved.selected_file = chosen;
        }
        if readiness::waits(&resolved) {
            return Ok(AddStep::Wait(resolved));
        }
    }
    if needs_file(&resolved) || awaits_chosen(&resolved) {
        return Err(Error::malformed(
            "The server could not use the chosen file. Try another source.",
            None,
        ));
    }
    Ok(AddStep::Save(resolved))
}

/// Has the server download a checked source into the library, joined to `target`, in
/// the background: the request's `upload_progress` events tell the rest.
async fn save(api: &LibraryApi, request: &RsRequest, target: &SourceTarget) -> Result<()> {
    match target {
        SourceTarget::Movie(movie) => {
            api.add_searched_movie_media_in_background(movie, request)
                .await?
        }
        SourceTarget::Book(book) => {
            let mut request = request.clone();
            link_to(&mut request, target);
            let group = RsGroupDownload {
                requests: vec![request],
                infos: Some(MediaForUpdate {
                    book: Some(book.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            api.download_medias_in_background(&group).await?
        }
        SourceTarget::Episode {
            serie,
            season,
            number,
        } => {
            api.add_searched_episode_media_in_background(serie, *season, *number, request)
                .await?
        }
        SourceTarget::Person(person) => {
            api.add_searched_person_media_in_background(person, request)
                .await?
        }
        SourceTarget::Season { serie, season } => {
            let number = request_episode(request, *season).ok_or_else(|| {
                Error::malformed(
                    "This source does not say which episode it is: add it from the episode’s page.",
                    None,
                )
            })?;
            api.add_searched_episode_media_in_background(serie, *season, number, request)
                .await?
        }
    };
    Ok(())
}

/// "1 episode", "10 episodes".
fn episodes(count: usize) -> String {
    match count {
        1 => "1 episode".to_owned(),
        n => format!("{n} episodes"),
    }
}

/// What adding files of a season's source came to.
#[derive(Debug, Default)]
struct SeasonAdded {
    added: usize,
    /// How many could not be added.
    failed: usize,
    /// The first failure: its episode, and why.
    error: Option<(Option<u32>, String)>,
    /// The file it stopped at, waiting for the user's choice.
    wait: Option<SeasonWait>,
    /// It stopped before the end: the run was cancelled, or the search dropped.
    stopped: bool,
}

/// A season's file waiting for the user's choice.
#[derive(Debug)]
struct SeasonWait {
    episode: u32,
    /// What Prepare sends.
    request: RsRequest,
    /// The files after it, not added.
    left: usize,
}

/// Its progress: "Adding episode 3 of 10…", `index` from 0.
fn adding_episode(index: usize, total: usize) -> String {
    match total {
        1 => "Adding the episode…".to_owned(),
        _ => format!("Adding episode {} of {total}…", index + 1),
    }
}

/// Why adding `total` files of a season did not end well: how many were added, and the
/// first failure.
fn season_failure(added: usize, total: usize, episode: Option<u32>, error: &str) -> String {
    let which = episode.map_or_else(String::new, |episode| format!("Episode {episode}: "));
    match (added, total) {
        (_, 1) => format!("The episode could not be added. {which}{error}"),
        (0, total) => format!("None of the {total} episodes could be added. {which}{error}"),
        (added, total) => format!("Added {added} of {total} episodes. {which}{error}"),
    }
}

/// The files of a season's source that are its episodes, with their episode.
fn season_episodes(files: &[SourceFile]) -> Vec<(String, u32)> {
    let mut episodes: Vec<(String, u32)> = (files.iter())
        .filter_map(|file| Some((file.name.clone(), file.episode?)))
        .collect();
    episodes.sort_by_key(|(_, episode)| *episode);
    episodes
}

/// Adds `files` of `request`, a season's source, each to its episode of `season`, one
/// after the other: the file chosen, processed when needed, then downloaded by the
/// server. `go_on` hears each file's place before it is processed, and again before it
/// is saved: `false` stops there. Stops at a file that waits for the user's choice.
async fn add_season_files(
    api: &LibraryApi,
    request: &RsRequest,
    serie: &str,
    season: u32,
    files: &[(String, u32)],
    go_on: impl Fn(usize) -> bool,
) -> SeasonAdded {
    let mut outcome = SeasonAdded::default();
    for (index, (name, number)) in files.iter().enumerate() {
        if !go_on(index) {
            outcome.stopped = true;
            break;
        }
        let mut one = request.clone();
        one.selected_file = Some(name.clone());
        // Several downloads: none followed as the result's.
        one.upload_id = None;
        let target = SourceTarget::Episode {
            serie: serie.to_owned(),
            season,
            number: *number,
        };
        let error = match resolve_add(api, one, &target).await {
            Ok(AddStep::Save(request)) => {
                if !go_on(index) {
                    outcome.stopped = true;
                    break;
                }
                match save(api, &request, &target).await {
                    Ok(()) => {
                        outcome.added += 1;
                        continue;
                    }
                    Err(error) => error.to_string(),
                }
            }
            Ok(AddStep::Wait(mut request)) => {
                // Prepare links it to the season: its episode kept, even one only the
                // server's listing knew.
                link_to(&mut request, &target);
                outcome.wait = Some(SeasonWait {
                    episode: *number,
                    request,
                    left: files.len() - index - 1,
                });
                break;
            }
            Ok(AddStep::ChooseFile(_)) => "The server could not use this file.".to_owned(),
            Err(error) => error.to_string(),
        };
        outcome.failed += 1;
        outcome.error.get_or_insert((Some(*number), error));
    }
    outcome
}

/// The episode of `season` a request is for: its chosen file's (as the server lists
/// it, else from its name), else the one it declares, else from its name.
fn request_episode(request: &RsRequest, season: u32) -> Option<u32> {
    let in_season = |file: &RsRequestFiles| {
        single_episode(file).and_then(|(found, episode)| (found == season).then_some(episode))
    };
    let declared = request
        .episode
        .filter(|_| request.season.is_none_or(|declared| declared == season));
    if let Some(chosen) = &request.selected_file {
        let listed = (request.files.iter().flatten()).find(|file| &file.name == chosen);
        let file = listed.cloned().unwrap_or_else(|| RsRequestFiles {
            name: chosen.clone(),
            ..Default::default()
        });
        if file_episode(&file).is_some() {
            return in_season(&file);
        }
        // A file that names no episode (a sample, "Pilot.mkv"): only what is declared.
        return declared;
    }
    if declared.is_some() {
        return declared;
    }
    // A source of several files is no one episode, nor a name of several (S04E01-E10).
    if request
        .files
        .as_ref()
        .is_some_and(|files| !files.is_empty())
    {
        return None;
    }
    let name = (request.filename.clone())
        .filter(|name| !name.is_empty())
        .or_else(|| request.title.clone())?;
    in_season(&RsRequestFiles {
        name,
        ..Default::default()
    })
}

/// The one episode a file is: the server's, else its name's, unless the name is of
/// several episodes (`S04E01E02`, `S04E01-E10`).
fn single_episode(file: &RsRequestFiles) -> Option<(u32, u32)> {
    if let (Some(season), Some(episode)) = (file.season, file.episode) {
        return Some((season, episode));
    }
    if names_episodes(&file.name) {
        return None;
    }
    file_episode(file)
}

/// A name of several episodes: `E01-E10`, `E01E02`.
fn names_episodes(name: &str) -> bool {
    let bytes = name.to_lowercase().into_bytes();
    let digits_from = |from: usize| {
        bytes[from..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count()
    };
    (0..bytes.len()).any(|at| {
        if bytes[at] != b'e' || at == 0 || !bytes[at - 1].is_ascii_alphanumeric() {
            return false;
        }
        let digits = digits_from(at + 1);
        if digits == 0 {
            return false;
        }
        let after = at + 1 + digits;
        let next = match bytes.get(after) {
            Some(b'-') => after + 1,
            Some(b'e') => after,
            _ => return false,
        };
        bytes.get(next) == Some(&b'e') && digits_from(next + 1) > 0
    })
}

/// Has a plugin prepare a request in the background (Prepare): the preparation, whose
/// progress the server's events tell. Once ready, the server downloads it into the
/// library and links it to the title the request names (`target`).
async fn prepare(
    api: &LibraryApi,
    mut request: RsRequest,
    target: &SourceTarget,
) -> Result<RsRequestProcessing> {
    link_to(&mut request, target);
    api.add_request(&request, None).await
}

/// Names the title a request's file joins once the server downloads it: a movie, a
/// book, or an episode (its series as the album, with its season and number); or the
/// person it is tagged with.
fn link_to(request: &mut RsRequest, target: &SourceTarget) {
    match target {
        SourceTarget::Person(person) => {
            let people = request.people.get_or_insert_with(Vec::new);
            if !people.contains(person) {
                people.push(person.clone());
            }
        }
        SourceTarget::Movie(movie) => request.movie = Some(movie.clone()),
        SourceTarget::Book(book) => {
            request.book = Some(FileEpisode {
                id: book.clone(),
                season: None,
                episode: None,
                episode_to: None,
            })
        }
        SourceTarget::Episode {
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
        // The episode its file is, when known.
        SourceTarget::Season { serie, season } => {
            let linked = request.episode.filter(|_| request.season == Some(*season));
            request.episode = request_episode(request, *season).or(linked);
            request.season = Some(*season);
            let albums = request.albums.get_or_insert_with(Vec::new);
            albums.retain(|album| album != serie);
            albums.insert(0, serie.clone());
        }
    }
}

/// A pack added to a movie, an episode, a book or a person: every file linked to it.
/// A season's: each file to its episode, when known.
fn pack_for(download: &RsGroupDownload, target: &SourceTarget) -> RsGroupDownload {
    let mut group = download.clone();
    let mut infos = group.infos.take().unwrap_or_default();
    match target {
        SourceTarget::Movie(movie) => infos.movie = Some(movie.clone()),
        SourceTarget::Book(book) => infos.book = Some(book.clone()),
        SourceTarget::Person(person) => {
            let people = infos.add_people.get_or_insert_with(Vec::new);
            if !people.iter().any(|item| &item.id == person) {
                people.push(MediaItemReference {
                    id: person.clone(),
                    conf: Some(100),
                    model: None,
                });
            }
        }
        SourceTarget::Episode {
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
        SourceTarget::Season { .. } => {}
    }
    for request in &mut group.requests {
        link_to(request, target);
    }
    group.infos = Some(infos);
    group
}
