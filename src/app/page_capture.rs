//! What an app's web browser finds in a page to add to a library, as the Redseat browser
//! extension does: the files it loads ([`PageCapture::medias`]), what the page says of
//! them ([`PageInfo`]) and the albums it shows ([`PageCapture::groups`]), read by the
//! user's page parsers ([`PageParsers`]).
//!
//! The app has the web view and hands over what it tells:
//!
//! - the page opened ([`PageCapture::opened`]), or its address changed in place
//!   ([`PageCapture::moved`]);
//! - its answers, from a web view that shows them (WebView2): [`PageCapture::heard`]. From
//!   one that doesn't (WKWebView, a phone's), what [`watch_script`] posts, given to
//!   [`PageCapture::message`]: fewer files, their type known by their extension when
//!   nothing says it;
//! - once loaded, and again before an add when the page may have changed, the answer of
//!   [`PageCapture::read_script`], given to [`PageCapture::read`].
//!
//! [`PageCapture::downloads`] makes the requests the server downloads: with the referer,
//! the headers and the browser's cookies each file was loaded with. A page can post
//! anything: its messages only name files. Headers come from the web view's own answers,
//! and cookies from the app ([`BrowserState`]), each sent for its site only.

pub mod form;
#[cfg(feature = "mirror")]
pub mod panel;
mod parsers;
#[cfg(all(feature = "http", feature = "mirror", not(target_arch = "wasm32")))]
pub mod pictures;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use rs_plugin_common_interfaces::domain::plugin::PagePlugin;
use rs_plugin_common_interfaces::request::{
    RsCookie, RsGroupDownload, RsManifestKind, RsRequest, RsRequestManifest,
};
use serde::{Deserialize, Serialize};
use url::Url;

use self::parsers::Values;
pub use self::parsers::{
    PageParser, PageParsers, ParserField, ParserTried, Selector, SelectorTried, UrlReplacement,
    export_name,
};
use crate::app::blockers::covers;
use crate::app::sites::BrowserCookie;

/// How many files of a page are kept: past them, the oldest are forgotten.
pub const MEDIAS_KEPT: usize = 2000;

/// An image or a video of fewer bytes is decoration ([`FoundMedia::is_small`]).
const SMALL_IMAGE: u64 = 5_000;
const SMALL_VIDEO: u64 = 100_000;
/// An image of unknown size is decoration under this, its longer side in pixels.
const SMALL_SIDE: u32 = 200;

const VIDEOS: &[&str] = &["mp4", "m4v", "webm", "mkv", "mov", "avi", "flv"];
const IMAGES: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "gif", "avif", "heic", "heif", "bmp", "tiff",
];
/// The parts of a stream, no file by themselves; one of the first alone may be a video.
const SEGMENTS: &[&str] = &["ts", "m4s", "cmfv", "cmfa"];

/// The formats an album's image is tried in, when its own doesn't show.
const FORMATS: [&str; 3] = ["jpg", "png", "webp"];

/// Request headers of the browser's own connection or cache, or sent apart
/// (`cookie`, `referer`): the server's request has its own.
const OWN_HEADERS: &[&str] = &[
    "accept-encoding",
    "connection",
    "content-length",
    "content-type",
    "cookie",
    "host",
    "if-match",
    "if-modified-since",
    "if-none-match",
    "if-range",
    "if-unmodified-since",
    "keep-alive",
    "priority",
    "proxy-authorization",
    "proxy-connection",
    "range",
    "referer",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// The script telling the files a page loads, for a web view that doesn't show its
/// requests: add it at the start of every document, frames included. `post` is the web
/// view's function taking a text (`window.ipc.postMessage`,
/// `window.ReactNativeWebView.postMessage`); the texts go to [`PageCapture::message`].
pub fn watch_script(post: &str) -> String {
    include_str!("page_capture/watch.js").replace("__POST__", post)
}

/// What a file of a page is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum FoundKind {
    Image,
    Video,
    /// A video's playlist (HLS or DASH): the server makes its file.
    Stream,
}

/// How the files of a page are listed ([`PageCapture::medias_by`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum FoundOrder {
    /// The one playing first, then the one covering the most of the page.
    #[default]
    Shown,
    /// The biggest file first.
    Size,
}

/// A file of the page, to show and to add.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FoundMedia {
    /// As the page loaded it: what names it here, and what a preview loads.
    pub url: String,
    /// What is added: `url` as the page's parsers change it (a full picture's link).
    pub file: String,
    pub kind: FoundKind,
    /// The last part of `file`.
    pub name: String,
    pub mime: Option<String>,
    /// In bytes.
    pub size: Option<u64>,
    /// In pixels.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// What it covers of the page, in square CSS pixels, as last read: 0 when hidden,
    /// unknown when no element of the page shows it.
    pub shown: Option<u32>,
    /// A video the page was playing when last read.
    pub playing: bool,
    /// A video's image.
    pub poster: Option<String>,
    /// The id of its add, once added ([`Uploads`](crate::app::uploads::Uploads) tells
    /// where it stands).
    pub upload: Option<String>,
}

impl FoundMedia {
    /// Its place in an order, the highest first; one of unknown size is the last. A video
    /// no element shows is a frame's player's: what the page is for, most often, so the
    /// first of those shown. A stream isn't: pages load some ahead, for what comes next.
    fn rank(&self, order: FoundOrder) -> (bool, Option<u64>) {
        let shown = self.shown.map(u64::from);
        match order {
            FoundOrder::Shown if self.kind == FoundKind::Video => {
                (self.playing, shown.or(Some(u64::MAX)))
            }
            FoundOrder::Shown => (self.playing, shown),
            FoundOrder::Size => (false, self.size),
        }
    }

    /// Whether it looks like decoration (an icon, a player's empty clip), for an app to
    /// leave out. One of unknown size doesn't.
    pub fn is_small(&self) -> bool {
        let under = |limit| self.size.is_some_and(|size| size < limit);
        match self.kind {
            FoundKind::Image => match self.size {
                Some(_) => under(SMALL_IMAGE),
                None => (self.width.zip(self.height))
                    .is_some_and(|(width, height)| width.max(height) < SMALL_SIDE),
            },
            FoundKind::Video => under(SMALL_VIDEO),
            FoundKind::Stream => false,
        }
    }
}

/// What a page says of its files: what the user sees and may change before an add.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PageInfo {
    pub title: Option<String>,
    pub description: Option<String>,
    /// Names: the server finds whom they are.
    pub people: Vec<String>,
    pub tags: Vec<String>,
    pub series: Vec<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    /// The link of an image for the thumbnail.
    pub thumbnail: Option<String>,
}

/// An answer a web view got.
#[derive(Clone, Default)]
pub struct PageResponse {
    pub url: String,
    pub status: u16,
    /// As sent, names in any case.
    pub request_headers: Vec<(String, String)>,
    pub response_headers: Vec<(String, String)>,
}

impl PageResponse {
    /// Whether it is a stream's playlist, whose text goes to [`PageCapture::playlist`].
    pub fn is_playlist(&self) -> bool {
        self.is(|url, mime| matches!(kind_of(url, mime, None), Some((FoundKind::Stream, _))))
    }

    /// Whether it is a part of a stream: a player is going, maybe not the one that was
    /// when the page was last read.
    pub fn is_part(&self) -> bool {
        self.is(|url, mime| {
            matches!(mime, "video/mp2t" | "video/iso.segment")
                || SEGMENTS.contains(&extension(url).as_str())
        })
    }

    fn is(&self, what: impl Fn(&Url, &str) -> bool) -> bool {
        let mime = header(&self.response_headers, "content-type").unwrap_or_default();
        let mime = mime.split(';').next().unwrap_or_default().trim();
        (200..300).contains(&self.status)
            && web_url(&self.url, None).is_some_and(|url| what(&url, &mime.to_ascii_lowercase()))
    }
}

/// The browser's own state, read when adding.
#[derive(Clone, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct BrowserState {
    /// Every cookie it holds: each request takes those of its site.
    pub cookies: Vec<BrowserCookie>,
    /// Its user agent ([`sites::user_agent`](crate::app::sites::user_agent)): some sites
    /// refuse their cookies from another one.
    pub user_agent: Option<String>,
}

/// What to add of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Pick {
    /// The page itself: the server's plugins find what it holds.
    Page,
    /// A link of it.
    Link { url: String },
    /// Files, by their [`FoundMedia::url`]: together as one album, or each its own media.
    Medias { urls: Vec<String>, album: bool },
}

#[derive(Default)]
struct Page {
    url: String,
    title: Option<String>,
}

/// A file as it was loaded.
#[derive(Clone, Default)]
struct Loaded {
    url: String,
    kind: Option<FoundKind>,
    /// A part of a stream, listed only while no playlist is known.
    segment: bool,
    mime: Option<String>,
    size: Option<u64>,
    width: Option<u32>,
    height: Option<u32>,
    shown: Option<u32>,
    playing: bool,
    poster: Option<String>,
    referer: Option<String>,
    headers: Vec<(String, String)>,
    /// Told by the web view, not by the page: its headers and referer are the true ones.
    answered: bool,
}

/// An image of an album, and the formats it was tried in.
#[derive(Clone)]
struct GroupFile {
    url: String,
    /// `url` before another format was tried.
    first: String,
    /// The link found in the page, before the parser changed it.
    found: String,
    tried: Vec<&'static str>,
}

/// What an element or an answer says of a file, from any of the ways to hear of it.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Told {
    url: String,
    status: Option<u16>,
    #[serde(rename = "type")]
    mime: Option<String>,
    size: Option<u64>,
    /// `image` or `video`: the element showing it.
    tag: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    shown: Option<u32>,
    playing: bool,
    poster: Option<String>,
    /// The text of a playlist.
    playlist: Option<String>,
    /// The address of the page or frame that loaded it, as a page says: only its site is
    /// kept, so a page never writes a referer.
    document: Option<String>,
}

/// A text [`watch_script`] posted.
#[derive(Deserialize)]
struct Posted {
    redseat: String,
    #[serde(flatten)]
    told: Told,
}

/// Why a link is not listed again by an element naming it.
#[derive(Clone, Copy, PartialEq)]
enum Refused {
    /// Answered by an error.
    Failed,
    /// Answered by something else than an image or a video.
    Other,
}

/// The files of the page a browser shows, and what the page says of them.
#[derive(Default)]
pub struct PageCapture {
    parsers: PageParsers,
    page: Page,
    medias: Vec<Loaded>,
    refused: HashMap<String, Refused>,
    /// The playlists a main one lists, not listed, and that main one.
    variants: HashMap<String, String>,
    groups: Vec<Vec<GroupFile>>,
    info: PageInfo,
    /// The add of each file added, by its url.
    uploads: HashMap<String, String>,
}

impl PageCapture {
    pub fn new(parsers: PageParsers) -> PageCapture {
        PageCapture {
            parsers,
            ..Default::default()
        }
    }

    pub fn parsers(&self) -> &PageParsers {
        &self.parsers
    }

    /// Other parsers, from now on: read the page again.
    pub fn set_parsers(&mut self, parsers: PageParsers) {
        self.parsers = parsers;
    }

    /// Another page opens: all that was found is forgotten.
    pub fn opened(&mut self, url: &str) {
        self.page = Page {
            url: url.to_owned(),
            title: None,
        };
        self.groups.clear();
        self.info = PageInfo::default();
        self.clear();
    }

    /// The page changed its address without loading another one: what it loaded stays.
    pub fn moved(&mut self, url: &str) {
        self.page.url = url.to_owned();
    }

    /// Forgets the files found, not what the page says.
    pub fn clear(&mut self) {
        self.medias.clear();
        self.refused.clear();
        self.uploads.clear();
        self.variants.clear();
    }

    /// The text of the playlist at `url` ([`PageResponse::is_playlist`]). The main one of a
    /// video lists its others (its qualities, its sounds): only the main one stays in
    /// [`Self::medias`], as big as its best quality. Whether they changed.
    pub fn playlist(&mut self, url: &str, text: &str) -> bool {
        let Some(url) = web_url(url, None) else {
            return false;
        };
        let (variants, best) = variants(&url, text);
        if variants.is_empty() {
            return false;
        }
        if self.variants.len() >= MEDIAS_KEPT {
            self.variants.clear();
        }
        let main = |variant| (variant, url.to_string());
        self.variants.extend(variants.into_iter().map(main));
        let listed = |known: &mut Loaded| self.variants.contains_key(&known.url);
        let gone: Vec<Loaded> = self.medias.extract_if(.., listed).collect();
        let mut changed = !gone.is_empty();
        for variant in gone {
            self.keep(variant);
        }
        let main = self
            .medias
            .iter_mut()
            .find(|known| known.url == url.as_str());
        if let Some((main, (width, height))) = main.zip(best) {
            changed |= (main.width, main.height) != (Some(width), Some(height));
            (main.width, main.height) = (Some(width), Some(height));
        }
        changed
    }

    /// An answer the web view got. Whether [`Self::medias`] changed.
    pub fn heard(&mut self, response: PageResponse) -> bool {
        let answer = |name: &str| header(&response.response_headers, name);
        let asked = |name: &str| header(&response.request_headers, name);
        // Of a part, the whole file's size.
        let range = answer("content-range");
        let whole = range.and_then(|range| range.rsplit('/').next()?.trim().parse().ok());
        let length = answer("content-length").and_then(|length| length.trim().parse().ok());
        // A player's file under a type that says nothing.
        let video = asked("sec-fetch-dest") == Some("video");
        let told = Told {
            url: response.url.clone(),
            status: Some(response.status),
            mime: answer("content-type").map(str::to_owned),
            // The length of a part, or of a file not sent again (304), is not the file's.
            size: whole.or(length.filter(|_| response.status == 200)),
            tag: video.then(|| "video".to_owned()),
            ..Default::default()
        };
        let Some(mut loaded) = self.loaded(told) else {
            return false;
        };
        // Without any header told, its referer isn't known either.
        loaded.answered = !response.request_headers.is_empty();
        if loaded.answered {
            loaded.referer = asked("referer").map(str::to_owned);
        }
        loaded.headers = (response.request_headers.into_iter())
            .map(|(name, value)| (name.to_ascii_lowercase(), value))
            .filter(|(name, _)| !name.starts_with(':') && !OWN_HEADERS.contains(&name.as_str()))
            .collect();
        self.keep(loaded)
    }

    /// A text the page posted, for [`watch_script`]'s; any other is ignored. Whether
    /// [`Self::medias`] changed.
    pub fn message(&mut self, text: &str) -> bool {
        match serde_json::from_str::<Posted>(text) {
            Ok(Posted { redseat, mut told }) if redseat == "media" => {
                let playlist = told.playlist.take().map(|text| (told.url.clone(), text));
                let loaded = self.loaded(told);
                let kept = loaded.is_some_and(|loaded| self.keep(loaded));
                playlist.is_some_and(|(url, text)| self.playlist(&url, &text)) || kept
            }
            _ => false,
        }
    }

    /// The script reading the page as it is now, an expression: its value, as JSON, goes
    /// to [`Self::read`].
    pub fn read_script(&self) -> String {
        include_str!("page_capture/read.js")
            .replace("__PARSERS__", &self.parsers.asked(&self.page.url))
    }

    /// [`Self::read_script`] for a parser being written, whatever pages it reads; its
    /// answer goes to [`Self::tried`].
    pub fn try_script(&self, parser: &PageParser) -> String {
        include_str!("page_capture/read.js").replace("__PARSERS__", &parser.asked())
    }

    /// What `parser` finds in the open page, from what [`Self::try_script`] answered.
    /// Nothing of the page is changed. `None` for what isn't an answer of its site.
    pub fn tried(&self, parser: &PageParser, answer: &str) -> Option<ParserTried> {
        #[derive(Deserialize)]
        struct Answer {
            url: String,
            values: Values,
        }
        let answer = serde_json::from_str::<String>(answer).unwrap_or_else(|_| answer.to_owned());
        let answer = serde_json::from_str::<Answer>(&answer).ok()?;
        same_origin(&answer.url, &self.page.url).then(|| parser.tried(&answer.url, &answer.values))
    }

    /// Takes what [`Self::read_script`] answered, as JSON (or a JSON text holding it, as
    /// some web views give): the info, the albums, and the images and videos shown.
    /// `false` for what isn't one, or is another site's (the page left meanwhile).
    pub fn read(&mut self, answer: &str) -> bool {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Answer {
            url: String,
            title: Option<String>,
            values: Values,
            medias: Vec<Told>,
            /// The videos without a link of their own.
            players: Vec<Told>,
        }
        let answer = serde_json::from_str::<String>(answer).unwrap_or_else(|_| answer.to_owned());
        let Ok(answer) = serde_json::from_str::<Answer>(&answer) else {
            return false;
        };
        if !same_origin(&answer.url, &self.page.url) {
            return false;
        }
        let title = answer.title.map(|title| title.trim().to_owned());
        self.page = Page {
            url: answer.url,
            title: title.filter(|title| !title.is_empty()),
        };
        let parsed = self.parsers.parse(&self.page.url, &answer.values);
        let absolute = |link: &String| web_url(link, Some(&self.page.url)).map(String::from);
        // The format an image was found to show in is kept.
        let before: Vec<GroupFile> = self.groups.drain(..).flatten().collect();
        self.groups = (parsed.groups.iter())
            .map(|links| {
                (links.iter())
                    .filter_map(|(found, url)| {
                        let file = GroupFile {
                            first: absolute(url)?,
                            url: absolute(url)?,
                            found: found.clone(),
                            tried: Vec::new(),
                        };
                        let same = |b: &&GroupFile| b.first == file.first && b.found == file.found;
                        Some(before.iter().find(same).cloned().unwrap_or(file))
                    })
                    .collect::<Vec<_>>()
            })
            .filter(|group| !group.is_empty())
            .collect();
        self.info = PageInfo {
            title: self.page.title.clone(),
            description: parsed.description,
            people: parsed.people,
            tags: parsed.tags,
            series: parsed.series,
            season: parsed.season,
            episode: parsed.episode,
            thumbnail: parsed.thumbnail.as_ref().and_then(absolute),
        };
        // As the page is now: one it no longer shows covers nothing.
        for known in &mut self.medias {
            known.shown = None;
            known.playing = false;
        }
        for told in answer.medias {
            if let Some(loaded) = self.loaded(told) {
                self.keep(loaded);
            }
        }
        self.match_players(answer.players);
        true
    }

    /// Tells the streams what their players show. A page doesn't say which stream a player
    /// plays: its poster and its playlist are often kept under a same id, and a player
    /// alone with a stream plays it.
    fn match_players(&mut self, mut players: Vec<Told>) {
        players.retain(|player| player.shown.unwrap_or(0) > 0);
        players.retain(|player| {
            let stream = self.stream_of(player);
            if let Some(at) = stream {
                self.medias[at].plays(player.shown, player.playing, player.poster());
            }
            stream.is_none()
        });
        // Not one an element shows already.
        let mut left = (self.medias.iter_mut())
            .filter(|known| known.kind == Some(FoundKind::Stream) && known.shown.is_none());
        if let ([player], Some(stream), None) = (&players[..], left.next(), left.next()) {
            stream.plays(player.shown, player.playing, player.poster());
        }
    }

    /// The stream whose address has the most ids of the player's poster, when only one has.
    fn stream_of(&self, player: &Told) -> Option<usize> {
        let poster = web_url(player.poster.as_deref()?, None)?;
        let ids: HashSet<&str> = ids(&poster).collect();
        let shared = |loaded: &Loaded| {
            let url = web_url(&loaded.url, None)?;
            let shared = self::ids(&url).filter(|id| ids.contains(id)).count();
            (loaded.kind == Some(FoundKind::Stream) && shared > 0).then_some(shared)
        };
        let streams: Vec<(usize, usize)> = (self.medias.iter().enumerate())
            .filter_map(|(at, loaded)| Some((shared(loaded)?, at)))
            .collect();
        let most = streams.iter().map(|(shared, _)| *shared).max()?;
        let mut best = streams.iter().filter(|(shared, _)| *shared == most);
        best.next()
            .filter(|_| best.next().is_none())
            .map(|(_, at)| *at)
    }

    /// The page's address.
    pub fn url(&self) -> &str {
        &self.page.url
    }

    /// What the page says, as last read.
    pub fn info(&self) -> &PageInfo {
        &self.info
    }

    /// Those of the library's plugins ([`LibraryApi::page_plugins`](crate::LibraryApi))
    /// reading the page: [`Pick::Page`] is then what they find in it, for an app to offer
    /// by their name. None on a site's front page: it is no post.
    pub fn plugins(&self, plugins: &[PagePlugin]) -> Vec<PagePlugin> {
        let Some(page) = web_url(&self.page.url, None) else {
            return Vec::new();
        };
        let reads = |plugin: &&PagePlugin| plugin.domains.iter().any(|site| is_on(site, &page));
        plugins.iter().filter(reads).cloned().collect()
    }

    /// The files the page loaded, in their order.
    pub fn medias(&self) -> Vec<FoundMedia> {
        (self.medias.iter())
            .map(|loaded| {
                self.found(
                    loaded,
                    self.parsers.replace_url(&self.page.url, &loaded.url),
                )
            })
            .collect()
    }

    /// The same files, in the order a list shows them; those alike as the page loaded them.
    pub fn medias_by(&self, order: FoundOrder) -> Vec<FoundMedia> {
        let mut medias = self.medias();
        medias.sort_by_key(|media| std::cmp::Reverse(media.rank(order)));
        medias
    }

    /// The albums the parsers found, each its files in order.
    pub fn groups(&self) -> Vec<Vec<FoundMedia>> {
        let found = |file: &GroupFile| self.found(&self.group_file(&file.url), file.url.clone());
        (self.groups.iter())
            .map(|group| group.iter().map(found).collect())
            .collect()
    }

    /// An album's image didn't show: its link was guessed from a smaller picture's, whose
    /// format may be another. Tries the next one: whether there was one left.
    pub fn preview_failed(&mut self, url: &str) -> bool {
        let files = self.groups.iter_mut().flatten();
        let mut changed = false;
        for file in files.filter(|file| file.url == url) {
            let path = file.url.split(['?', '#']).next().unwrap_or_default();
            let end = path.len();
            let Some((start, extension)) = path.rsplit_once('.').map(|(s, e)| (s.len() + 1, e))
            else {
                continue;
            };
            let extension = extension.to_ascii_lowercase().replace("jpeg", "jpg");
            let Some(now) = FORMATS.into_iter().find(|format| *format == extension) else {
                continue;
            };
            file.tried.push(now);
            let next = FORMATS.into_iter().find(|f| !file.tried.contains(f));
            if let Some(next) = next {
                file.url.replace_range(start..end, next);
                changed = true;
            }
        }
        changed
    }

    /// The downloads of `pick` for the server
    /// ([`LibraryApi::download_medias_in_background`](crate::LibraryApi)), described by
    /// `info`: an album is one, each file added apart is its own (one failing doesn't stop
    /// the others). `again` adds a file whose page the library already has one of.
    pub fn downloads(
        &self,
        pick: &Pick,
        info: &PageInfo,
        browser: &BrowserState,
        again: bool,
    ) -> Vec<RsGroupDownload> {
        let page = &self.page.url;
        let link = |url: &str, referer: Option<String>| {
            let url = web_url(url, Some(page))?;
            let referer = referer.or_else(|| referer_of(page, &url));
            Some(request(url.into(), referer, &[], browser))
        };
        let (requests, album) = match pick {
            Pick::Page => (vec![link(page, Some(page.clone()))], false),
            Pick::Link { url } => (vec![link(url, None)], false),
            Pick::Medias { urls, album } => {
                let requests = urls.iter().map(|url| self.media_request(url, browser));
                (requests.collect(), *album)
            }
        };
        let thumbnail = info.thumbnail.as_deref().and_then(|url| link(url, None));
        let some = |list: &[String]| (!list.is_empty()).then(|| list.to_vec());
        let requests = requests.into_iter().flatten().map(|request| RsRequest {
            ignore_origin_duplicate: again,
            origin_url: Some(page.clone()),
            title: info.title.clone(),
            description: info.description.clone(),
            people_lookup: some(&info.people),
            tags_lookup: some(&info.tags),
            albums_lookup: some(&info.series),
            season: info.season,
            episode: info.episode,
            thumbnail: thumbnail.clone().map(Box::new),
            ..request
        });
        let download = |group: bool, requests: Vec<RsRequest>| RsGroupDownload {
            group,
            requests,
            // The album's name: the server reads it nowhere else.
            group_filename: info.title.clone().filter(|_| group),
            group_thumbnail: thumbnail.clone(),
            ..Default::default()
        };
        if album {
            let requests: Vec<RsRequest> = requests.collect();
            (!requests.is_empty())
                .then(|| download(true, requests))
                .into_iter()
                .collect()
        } else {
            requests
                .map(|request| download(false, vec![request]))
                .collect()
        }
    }

    /// Has the server add `pick` to `target`'s library: [`Self::downloads`], listed in
    /// `uploads` by the ids returned. The files added then say it ([`FoundMedia::upload`]).
    #[cfg(all(feature = "mirror", not(target_arch = "wasm32")))]
    pub fn add(
        &mut self,
        uploads: &crate::app::uploads::Uploads,
        target: crate::app::uploads::send::UploadTarget,
        pick: &Pick,
        info: &PageInfo,
        browser: &BrowserState,
        again: bool,
    ) -> Vec<String> {
        let mut added = Vec::new();
        for download in self.downloads(pick, info, browser, again) {
            added.push(uploads.add_download(target.clone(), download));
        }
        if let Pick::Medias { urls, album } = pick {
            // Those that made no request were not sent.
            let sent = |url: &&String| self.media_request(url, browser).is_some();
            let urls: Vec<String> = urls.iter().filter(sent).cloned().collect();
            for (at, url) in urls.into_iter().enumerate() {
                if let Some(upload) = added.get(if *album { 0 } else { at }) {
                    self.uploads.insert(url, upload.clone());
                }
            }
        }
        added
    }

    /// The request of a file of the page, by its url.
    fn media_request(&self, url: &str, browser: &BrowserState) -> Option<RsRequest> {
        web_url(url, None)?;
        let group = (self.groups.iter().flatten()).find(|file| file.url == url);
        // An album's link is changed already, and may be of no file loaded: then asked as
        // the picture it was made from.
        let loaded = (self.known(url))
            .or_else(|| self.known(&group?.found))
            .cloned()
            .unwrap_or_else(|| self.group_file(url));
        let file = match group {
            Some(_) => url.to_owned(),
            None => self.parsers.replace_url(&self.page.url, url),
        };
        // A parser may have made anything of it.
        let link = web_url(&file, None)?;
        // Changed to another site's link, it gets nothing that was meant for the first one
        // (an `authorization`), as when a browser asks another site.
        let same_site = same_origin(&loaded.url, &file);
        let document = loaded.referer.as_deref().unwrap_or(&self.page.url);
        let referer = match &loaded.referer {
            Some(referer) if same_site => Some(referer.clone()),
            // Asked without one, as its page wants: so is this.
            None if loaded.answered => None,
            _ => referer_of(document, &link),
        };
        let headers = if same_site { &loaded.headers[..] } else { &[] };
        let manifest = (loaded.kind == Some(FoundKind::Stream)).then(|| RsRequestManifest {
            kind: if is_dash(&loaded.url, loaded.mime.as_deref()) {
                RsManifestKind::Dash
            } else {
                RsManifestKind::Hls
            },
            data: None,
            fallback: None,
        });
        Some(RsRequest {
            manifest,
            ..request(file, referer, headers, browser)
        })
    }

    fn known(&self, url: &str) -> Option<&Loaded> {
        self.medias.iter().find(|loaded| loaded.url == url)
    }

    /// The file loaded from `url`, or what its address says of one that wasn't.
    fn group_file(&self, url: &str) -> Loaded {
        self.known(url).cloned().unwrap_or_else(|| Loaded {
            url: url.to_owned(),
            kind: web_url(url, None).and_then(|url| Some(kind_of(&url, "", None)?.0)),
            ..Default::default()
        })
    }

    fn found(&self, loaded: &Loaded, file: String) -> FoundMedia {
        FoundMedia {
            kind: loaded.kind.unwrap_or(FoundKind::Image),
            name: file_name(&file),
            file,
            mime: loaded.mime.clone(),
            size: loaded.size,
            width: loaded.width,
            height: loaded.height,
            shown: loaded.shown,
            playing: loaded.playing,
            poster: loaded.poster.clone(),
            upload: self.uploads.get(&loaded.url).cloned(),
            url: loaded.url.clone(),
        }
    }

    /// A file heard of, when it is one to list.
    fn loaded(&mut self, told: Told) -> Option<Loaded> {
        let url = web_url(&told.url, None)?;
        match told.status {
            // Not changed since the browser kept it (304): loaded all the same.
            Some(200..=203 | 206 | 304) => {
                self.refused.remove(url.as_str());
            }
            Some(status) => {
                if status >= 400 {
                    self.refuse(url, Refused::Failed);
                }
                return None;
            }
            // One an element shows with a size did load since.
            None => match self.refused.get(url.as_str()) {
                Some(Refused::Failed) if told.width.unwrap_or(0) > 0 => {}
                Some(_) => return None,
                None => {}
            },
        }
        let mime = told
            .mime
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mime = mime.split(';').next().unwrap_or_default().trim();
        let Some((kind, segment)) = kind_of(&url, mime, told.tag.as_deref()) else {
            // Only what an element or its address would list: not every answer of a page.
            if is_other(mime) && (mime.starts_with("image/") || kind_of(&url, "", None).is_some()) {
                self.refuse(url, Refused::Other);
            }
            return None;
        };
        let (url, part) = without_byte_range(url);
        // A frame's site only, as a browser tells another site.
        let frame = (told.document.as_deref())
            .and_then(|document| web_url(document, None))
            .map(|document| format!("{}/", document.origin().ascii_serialization()))
            .filter(|frame| !same_origin(frame, &self.page.url));
        let document = frame.as_deref().unwrap_or(&self.page.url);
        let side = |side: Option<u32>| side.filter(|side| *side > 0);
        Some(Loaded {
            referer: referer_of(document, &url),
            url: url.into(),
            kind: Some(kind),
            segment,
            mime: (!mime.is_empty()).then(|| mime.to_owned()),
            size: told.size.filter(|_| !part),
            width: side(told.width),
            height: side(told.height),
            shown: told.shown,
            playing: told.playing,
            poster: told.poster(),
            headers: Vec::new(),
            answered: false,
        })
    }

    fn refuse(&mut self, url: Url, why: Refused) {
        if self.refused.len() >= MEDIAS_KEPT {
            self.refused.clear();
        }
        self.refused.insert(url.into(), why);
    }

    /// Lists a file, or completes the one known. Whether the list changed.
    fn keep(&mut self, new: Loaded) -> bool {
        let stream = |loaded: &Loaded| loaded.kind == Some(FoundKind::Stream);
        // Shown by an element of its own, it is its video's main one that plays.
        if let Some(main) = self.variants.get(&new.url) {
            if let Some(main) = self.medias.iter_mut().find(|known| known.url == *main) {
                main.plays(new.shown, new.playing, new.poster);
            }
            return false;
        }
        let known = self.medias.iter().position(|known| known.url == new.url);
        // Its type tells a playlist an element showed as a video: its parts go too.
        if let Some(at) = known.filter(|at| stream(&new) && !stream(&self.medias[*at])) {
            self.medias[at].kind = new.kind;
            self.medias[at].segment = false;
            self.medias[at].mime = None;
            self.medias.retain(|known| !known.segment);
            self.keep(new);
            return true;
        }
        if let Some(known) = known.map(|at| &mut self.medias[at]) {
            let before = (known.size, known.width, known.height);
            known.mime = known.mime.take().or(new.mime);
            known.size = known.size.or(new.size);
            known.width = known.width.or(new.width);
            known.height = known.height.or(new.height);
            // Shown more than once: the biggest.
            known.shown = known.shown.max(new.shown);
            known.playing |= new.playing;
            known.poster = known.poster.take().or(new.poster);
            // The web view's own answer knows better than the page.
            if new.answered {
                known.answered = true;
                known.headers = new.headers;
                known.referer = new.referer;
            }
            return before != (known.size, known.width, known.height);
        }
        if new.segment && self.medias.iter().any(stream) {
            return false;
        }
        if stream(&new) {
            self.medias.retain(|known| !known.segment);
        }
        self.medias.push(new);
        let over = self.medias.len().saturating_sub(MEDIAS_KEPT);
        self.medias.drain(..over);
        true
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    (headers.iter())
        .find(|(known, _)| known.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// A link of the web, against `base` when it is relative.
fn web_url(link: &str, base: Option<&str>) -> Option<Url> {
    let url = match base.and_then(|base| Url::parse(base).ok()) {
        Some(base) => base.join(link),
        None => Url::parse(link),
    };
    (url.ok()).filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
}

/// Whether `page` is a page of `site` (`a.example`, or `a.example/novel` for those under
/// it only), its front page left out.
fn is_on(site: &str, page: &Url) -> bool {
    let (domain, root) = site.split_once('/').unwrap_or((site, ""));
    let host = page.host_str().unwrap_or_default();
    let under = match root.trim_matches('/') {
        "" => Some(page.path()),
        root => (page.path().strip_prefix('/'))
            .and_then(|path| path.strip_prefix(root))
            .filter(|rest| rest.is_empty() || rest.starts_with('/')),
    };
    covers(&domain.to_ascii_lowercase(), host.trim_end_matches('.'))
        && under.is_some_and(|rest| !rest.trim_matches('/').is_empty() || page.query().is_some())
}

fn same_origin(one: &str, other: &str) -> bool {
    match (Url::parse(one), Url::parse(other)) {
        (Ok(one), Ok(other)) => one.origin() == other.origin() && one.origin().is_tuple(),
        _ => false,
    }
}

/// What a browser sends as the referer of `url` loaded by `document`: its address on the
/// same site, else its site alone.
fn referer_of(document: &str, url: &Url) -> Option<String> {
    let mut document = web_url(document, None)?;
    if document.origin() != url.origin() {
        return Some(format!("{}/", document.origin().ascii_serialization()));
    }
    document.set_fragment(None);
    let _ = document.set_username("");
    let _ = document.set_password(None);
    Some(document.into())
}

/// The lower case extension of a link's file, empty without one.
fn extension(url: &Url) -> String {
    let name = url.path().rsplit('/').next().unwrap_or_default();
    (name.rsplit_once('.')).map_or_else(String::new, |(_, last)| last.to_ascii_lowercase())
}

fn is_dash(url: &str, mime: Option<&str>) -> bool {
    mime == Some("application/dash+xml")
        || web_url(url, None).is_some_and(|u| extension(&u) == "mpd")
}

/// A type that is no image nor video to add: icons, scripts, and pages about a file at an
/// address ending like it.
fn is_other(mime: &str) -> bool {
    mime.starts_with("image/svg")
        || mime.ends_with("icon")
        || mime.starts_with("text/")
        || mime.ends_with("json")
        || mime.ends_with("javascript")
        || mime.ends_with("typescript")
}

/// What a file is, by its type (lower case, without its parameters), its address, then
/// the element showing it; whether it is a part of a stream. `None` for what isn't an
/// image or a video.
fn kind_of(url: &Url, mime: &str, tag: Option<&str>) -> Option<(FoundKind, bool)> {
    let extension = extension(url);
    let one_of = |list: &[&str]| list.contains(&extension.as_str());
    let playlist = matches!(extension.as_str(), "m3u8" | "mpd")
        || mime.ends_with("mpegurl")
        || mime == "application/dash+xml";
    if playlist {
        return Some((FoundKind::Stream, false));
    }
    if is_other(mime) {
        return None;
    }
    if mime == "video/mp2t" || extension == "ts" {
        return Some((FoundKind::Video, true));
    }
    if mime == "video/iso.segment" || one_of(SEGMENTS) {
        return None;
    }
    let kind = if mime.starts_with("video/") {
        FoundKind::Video
    } else if mime.starts_with("image/") {
        FoundKind::Image
    } else if one_of(VIDEOS) {
        FoundKind::Video
    } else if one_of(IMAGES) {
        FoundKind::Image
    } else {
        match tag {
            Some("video") => FoundKind::Video,
            Some("image") if !matches!(extension.as_str(), "svg" | "ico") => FoundKind::Image,
            _ => return None,
        }
    };
    Some((kind, false))
}

impl Loaded {
    /// A stream, as its player shows it.
    fn plays(&mut self, shown: Option<u32>, playing: bool, poster: Option<String>) {
        self.shown = self.shown.max(shown);
        self.playing |= playing;
        self.poster = poster.or(self.poster.take());
    }
}

impl Told {
    fn poster(&self) -> Option<String> {
        web_url(self.poster.as_deref()?, None).map(String::from)
    }
}

/// The parts of an address that look like an id: long, with a digit.
fn ids(url: &Url) -> impl Iterator<Item = &str> {
    (url.path().split('/'))
        .map(|part| part.split('.').next().unwrap_or_default())
        .filter(|part| part.len() >= 8 && part.contains(|c: char| c.is_ascii_digit()))
}

/// The playlists the main one (HLS) of a video lists, and the size of its best quality.
/// None for another one: it lists the parts of the video.
fn variants(url: &Url, text: &str) -> (Vec<String>, Option<(u32, u32)>) {
    let (mut found, mut best, mut quality) = (Vec::new(), None::<(u32, u32)>, false);
    let mut add = |link: &str| {
        let link = web_url(link, Some(url.as_str())).filter(|link| link != url);
        found.extend(link.map(String::from));
    };
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if line.starts_with("#EXT-X-STREAM-INF:") {
            quality = true;
            let side = line.split_once("RESOLUTION=").map(|(_, side)| side);
            let side = side.and_then(|side| side.split(',').next()?.split_once('x'));
            let side = side.and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
            best = best.max(side);
        } else if line.starts_with("#EXT-X-MEDIA:")
            || line.starts_with("#EXT-X-I-FRAME-STREAM-INF:")
        {
            let link = line
                .split_once("URI=\"")
                .and_then(|(_, link)| link.split_once('"'));
            if let Some((link, _)) = link {
                add(link);
            }
        } else if !line.starts_with('#') && std::mem::take(&mut quality) {
            add(line);
        }
    }
    (found, best)
}

/// The link of the whole file, from that of a part some sites load by its bytes
/// (`bytestart`, `byteend`), and whether it was one. The rest of it is left as written: it
/// may be signed.
fn without_byte_range(mut url: Url) -> (Url, bool) {
    let part = |pair: &str| pair.starts_with("bytestart=") || pair.starts_with("byteend=");
    let query = url.query().unwrap_or_default().to_owned();
    if !query.split('&').any(part) {
        return (url, false);
    }
    let whole: Vec<&str> = query.split('&').filter(|pair| !part(pair)).collect();
    let whole = whole.join("&");
    url.set_query((!whole.is_empty()).then_some(&whole));
    (url, true)
}

/// The last part of a link, else its host.
fn file_name(url: &str) -> String {
    let Some(url) = web_url(url, None) else {
        return url.to_owned();
    };
    let name = url.path().trim_end_matches('/').rsplit('/').next();
    (name.filter(|name| !name.is_empty()))
        .or(url.host_str())
        .unwrap_or_default()
        .to_owned()
}

/// A plain request of `url`, as the browser would make it.
fn request(
    url: String,
    referer: Option<String>,
    headers: &[(String, String)],
    browser: &BrowserState,
) -> RsRequest {
    let mut headers = headers.to_vec();
    if let Some(agent) = &browser.user_agent
        && header(&headers, "user-agent").is_none()
    {
        headers.push(("user-agent".to_owned(), agent.clone()));
    }
    let cookies = cookies_of(&url, &browser.cookies);
    RsRequest {
        url,
        referer,
        headers: (!headers.is_empty()).then_some(headers),
        cookies: (!cookies.is_empty()).then_some(cookies),
        ..Default::default()
    }
}

/// The cookies a browser sends to `url`. A web view doesn't always say which cookies are
/// of their host alone ([`BrowserCookie::domain`]): those go to its subdomains too, but
/// for the ones whose name says it.
fn cookies_of(url: &str, cookies: &[BrowserCookie]) -> Vec<RsCookie> {
    let Some(url) = web_url(url, None) else {
        return Vec::new();
    };
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    let sent = |cookie: &&BrowserCookie| {
        let domain = cookie.domain.trim().trim_start_matches('.');
        let domain = domain.to_ascii_lowercase();
        let named = matches!(url.host(), Some(url::Host::Domain(_)));
        let alone = !named || cookie.name.starts_with("__Host-");
        let of_host = host == domain
            || !alone && (host.strip_suffix(&domain)).is_some_and(|sub| sub.ends_with('.'));
        let of_path = cookie.path.is_empty()
            || (url.path().strip_prefix(cookie.path.as_str())).is_some_and(|rest| {
                rest.is_empty() || rest.starts_with('/') || cookie.path.ends_with('/')
            });
        !domain.is_empty() && of_host && of_path && (!cookie.secure || url.scheme() == "https")
    };
    (cookies.iter().filter(sent))
        .map(|cookie| RsCookie {
            domain: cookie.domain.clone(),
            http_only: false,
            path: if cookie.path.is_empty() {
                "/".to_owned()
            } else {
                cookie.path.clone()
            },
            secure: cookie.secure,
            expiration: cookie.expires.map(|at| at as f64),
            name: cookie.name.clone(),
            value: cookie.value.clone(),
        })
        .collect()
}
