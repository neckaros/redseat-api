//! What an app shows beside its browser's page ([`PagePanel`]): what the page holds, by
//! kind, the files chosen, and where the adds made from here stand. It keeps what the
//! user does with a page; the app draws [`PagePanelView`], reads the page
//! ([`PageCapture::read_script`]) and gives the browser's cookies.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use rs_plugin_common_interfaces::domain::plugin::PagePlugin;

use super::{
    BrowserState, FoundKind, FoundMedia, FoundOrder, PageCapture, PageInfo, PageParsers,
    PageResponse, Pick, Posted, kind_of, web_url,
};
use crate::app::text;
use crate::app::uploads::{Upload, UploadStatus};

/// Why an add was not made: the page is another one since.
pub const LEFT: &str = "The page changed before it was added.";
/// The page's scripts are busy: what it holds isn't known.
pub const SILENT: &str = "The page doesn’t answer yet. Try again in a moment.";

/// The kinds of files, in the list's order, and what each is called.
const SECTIONS: [(FoundKind, &str); 3] = [
    (FoundKind::Image, "Images"),
    (FoundKind::Video, "Videos"),
    (FoundKind::Stream, "Playlists"),
];
/// The failures told at once.
const FAILURES: usize = 3;

/// Where an add made from the browser stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum AddStand {
    Adding,
    Added,
    /// The library had it already.
    There,
    Failed,
    /// It holds several files: one is to be chosen.
    Choose,
}

impl AddStand {
    pub fn of(status: &UploadStatus) -> AddStand {
        match status {
            UploadStatus::Added => AddStand::Added,
            UploadStatus::Duplicate(_) => AddStand::There,
            UploadStatus::Failed(_) => AddStand::Failed,
            UploadStatus::ChooseFile => AddStand::Choose,
            _ => AddStand::Adding,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AddStand::Adding => "Adding…",
            AddStand::Added => "Added",
            AddStand::There => "In Library",
            AddStand::Failed => "Not Added",
            AddStand::Choose => "Choose a File",
        }
    }

    /// In the library: nothing is left to do with it, so an app greys its picture out.
    pub fn done(self) -> bool {
        matches!(self, AddStand::Added | AddStand::There)
    }
}

/// An add's mark, over its file or beside what was added.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct AddMark {
    pub stand: AddStand,
    /// [`AddStand::label`].
    pub label: String,
    /// [`AddStand::done`].
    pub done: bool,
}

impl From<AddStand> for AddMark {
    fn from(stand: AddStand) -> Self {
        AddMark {
            stand,
            label: stand.label().to_owned(),
            done: stand.done(),
        }
    }
}

/// A file of the page, as it is listed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FoundFile {
    pub media: FoundMedia,
    /// "Playing · 1200 × 800 · 2.1 MB".
    pub measured: Option<String>,
    pub mark: Option<AddMark>,
    pub picked: bool,
}

/// The files of a kind. An app lets the user close it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FoundSection {
    pub kind: FoundKind,
    /// "Images (12)".
    pub label: String,
    pub files: Vec<FoundFile>,
    /// How many of them are chosen.
    pub picked: u32,
}

/// An album a parser found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FoundAlbum {
    /// "Album of 12 pictures".
    pub label: String,
    pub files: Vec<FoundMedia>,
    pub mark: Option<AddMark>,
}

/// What adds the page itself.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PageAdd {
    /// "Add This Page", or how far its add is while it goes on.
    pub label: String,
    /// A plugin of the library reads the site: what to do with the page, most often.
    pub reads: bool,
    pub going: bool,
    /// What became of the page's last add, once ended.
    pub mark: Option<AddMark>,
}

/// What an app shows beside the page.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PagePanelView {
    /// The page's address.
    pub url: String,
    /// What is added is named after it: the page's title, or what the user wrote instead.
    pub title: String,
    /// "People: A, B".
    pub people: Option<String>,
    pub tags: Option<String>,
    /// `None` in an encrypted library ([`PagePanel::set_fetch`]).
    pub page: Option<PageAdd>,
    pub albums: Vec<FoundAlbum>,
    pub sections: Vec<FoundSection>,
    /// How many files the page has to add, for the button showing the panel.
    pub count: u32,
    /// "Show Small Files (3)".
    pub show_small: String,
    /// What to say when nothing is listed.
    pub empty: Option<String>,
    /// "Add 3", while files are chosen.
    pub add_picked: Option<String>,
    /// They may be added as one album.
    pub album_of_picked: bool,
    /// "Adding 3 · 12 added · 1 not added".
    pub summary: Option<String>,
    /// Those that failed, or hold several files to choose from ([`Upload::files`]).
    pub to_see: Vec<Upload>,
}

/// What the page told changed ([`PagePanel::told`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PageTold {
    /// The list.
    pub found: bool,
    /// The page is worth reading again: it has another file, or a player goes, maybe not
    /// the one that was.
    pub read: bool,
}

/// What can be added of what the user pressed in the page.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PageOffer {
    /// "Add Link to “Photos” with Site Reader".
    pub label: String,
    pub pick: Pick,
}

/// The files of a browser's page and what the user adds of them to a library.
#[derive(Default)]
pub struct PagePanel {
    capture: PageCapture,
    plugins: Vec<PagePlugin>,
    order: FoundOrder,
    show_small: bool,
    /// The files chosen, by their address.
    picked: HashSet<String>,
    /// The title the user wrote.
    title: Option<String>,
    /// Raised by each page opened, and each address changed in place.
    visit: u64,
    /// The adds made here: the files', the albums', the links' and the pages'.
    adds: HashSet<String>,
    /// The last add of each page itself, by the page's address.
    page_adds: HashMap<String, String>,
    /// The adds that took the place of one holding several files, by its id: all were
    /// chosen.
    chosen: HashMap<String, Vec<String>>,
    /// Where this device writes the files it downloads itself, for an encrypted library.
    fetch: Option<PathBuf>,
}

impl PagePanel {
    pub fn new(parsers: PageParsers) -> PagePanel {
        PagePanel {
            capture: PageCapture::new(parsers),
            ..Default::default()
        }
    }

    pub fn capture(&self) -> &PageCapture {
        &self.capture
    }

    /// The page shown, by a number: what was asked of the one before is not of this one.
    pub fn visit(&self) -> u64 {
        self.visit
    }

    pub fn set_parsers(&mut self, parsers: PageParsers) {
        self.capture.set_parsers(parsers);
    }

    /// The library's plugins reading the pages of some sites
    /// ([`LibraryApi::page_plugins`](crate::LibraryApi)).
    pub fn set_plugins(&mut self, plugins: Vec<PagePlugin>) {
        self.plugins = plugins;
    }

    /// The library is encrypted, so its server downloads nothing: this device does, to
    /// `folder` (its cache), then sends the files. Then only images and videos can be added,
    /// each apart.
    #[cfg(all(feature = "http", not(target_arch = "wasm32")))]
    pub fn set_fetch(&mut self, folder: PathBuf) {
        self.fetch = Some(folder);
    }

    pub fn set_order(&mut self, order: FoundOrder) {
        self.order = order;
    }

    pub fn set_show_small(&mut self, show: bool) {
        self.show_small = show;
        self.forget_hidden();
    }

    /// Another page opens.
    pub fn opened(&mut self, url: &str) {
        self.leave();
        self.capture.opened(&address(url));
        self.picked.clear();
    }

    /// The page's address may have changed in place. Whether it did: what was read, typed
    /// or being added was of the last.
    pub fn moved(&mut self, url: &str) -> bool {
        let url = address(url);
        if self.capture.url() == url {
            return false;
        }
        self.leave();
        self.capture.moved(&url);
        true
    }

    fn leave(&mut self) {
        self.visit += 1;
        self.title = None;
    }

    /// The page got an answer ([`PageCapture::heard`]).
    pub fn heard(&mut self, response: PageResponse) -> PageTold {
        let part = response.is_part();
        let found = self.capture.heard(response);
        self.forget_hidden();
        PageTold {
            found,
            read: found || part,
        }
    }

    /// The page posted what it loads, or anything else ([`PageCapture::message`]).
    pub fn told(&mut self, text: &str) -> PageTold {
        let found = self.capture.message(text);
        self.forget_hidden();
        PageTold {
            found,
            read: found || tells_part(text),
        }
    }

    /// The text of a playlist the page got ([`PageCapture::playlist`]).
    pub fn playlist(&mut self, url: &str, text: &str) -> bool {
        let changed = self.capture.playlist(url, text);
        self.forget_hidden();
        changed
    }

    /// Takes what the page answered ([`PageCapture::read`]).
    pub fn read(&mut self, answer: &str) -> bool {
        let before = self.capture.url().to_owned();
        let read = self.capture.read(answer);
        if self.capture.url() != before {
            self.leave();
        }
        self.forget_hidden();
        read
    }

    /// An album's image has no picture at its link ([`PageCapture::preview_failed`]).
    pub fn preview_failed(&mut self, url: &str) -> bool {
        self.capture.preview_failed(url)
    }

    /// The user writes the title of what is added.
    pub fn set_title(&mut self, title: &str) {
        self.title = (title != self.page_title()).then(|| title.to_owned());
    }

    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or_else(|| self.page_title())
    }

    fn page_title(&self) -> &str {
        self.capture.info().title.as_deref().unwrap_or_default()
    }

    /// Chooses a file, or no more.
    pub fn pick(&mut self, url: &str) {
        if !self.picked.remove(url) {
            self.picked.insert(url.to_owned());
        }
    }

    /// Chooses all the files of a kind listed, or none.
    pub fn pick_all(&mut self, kind: FoundKind, all: bool) {
        for file in self.listed().into_iter().filter(|file| file.kind == kind) {
            if all {
                self.picked.insert(file.url);
            } else {
                self.picked.remove(&file.url);
            }
        }
    }

    /// The files chosen, in the page's order and not the list's: each its own media, or as
    /// an album.
    pub fn picked(&self, album: bool) -> Pick {
        let urls = (self.capture.medias().into_iter())
            .map(|file| file.url)
            .filter(|url| self.picked.contains(url))
            .collect();
        Pick::Medias { urls, album }
    }

    /// The album `at`, as its pictures' links are now.
    pub fn album(&self, at: usize) -> Option<Pick> {
        let files = self.capture.groups().into_iter().nth(at)?;
        let urls = files.into_iter().map(|file| file.url).collect();
        Some(Pick::Medias { urls, album: true })
    }

    /// Whether the file at `url` is a playlist, whatever shows it.
    fn is_playlist(&self, url: &str) -> bool {
        let named = web_url(url, None).and_then(|url| kind_of(&url, "", None));
        named.is_some_and(|(kind, _)| kind == FoundKind::Stream)
            || (self.capture.medias().iter())
                .any(|file| file.kind == FoundKind::Stream && (file.url == url || file.file == url))
    }

    /// The files listed, in their order.
    fn listed(&self) -> Vec<FoundMedia> {
        let mut files = self.capture.medias_by(self.order);
        files.retain(|file| self.show_small || !file.is_small());
        // The server's yt-dlp makes a playlist's file.
        files.retain(|file| self.fetch.is_none() || file.kind != FoundKind::Stream);
        files
    }

    /// A file no longer listed isn't chosen.
    fn forget_hidden(&mut self) {
        if !self.picked.is_empty() {
            let listed: HashSet<String> = self.listed().into_iter().map(|file| file.url).collect();
            self.picked.retain(|url| listed.contains(url));
        }
    }

    /// Adds `pick` to `target`'s library, under the title shown: the server downloads it, or
    /// this device ([`Self::set_fetch`]), whose files are named by their address until the
    /// user writes a title. `uploads` tells then where it stands, by the ids
    /// returned.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn send(
        &mut self,
        uploads: &crate::app::uploads::Uploads,
        target: crate::app::uploads::send::UploadTarget,
        pick: &Pick,
        browser: &BrowserState,
    ) -> Vec<String> {
        self.picked.clear();
        #[cfg(feature = "http")]
        if let Some(folder) = self.fetch.clone() {
            let added = self.fetch(uploads, target, pick, browser, &folder);
            self.adds.extend(added.iter().cloned());
            return added;
        }
        let title = self.title().trim().to_owned();
        let info = PageInfo {
            title: (!title.is_empty()).then_some(title),
            ..self.capture.info().clone()
        };
        // A file the library said it has, added again: it is another one of this page.
        let list = uploads.list();
        let again = match pick {
            Pick::Medias { urls, .. } => (self.capture.medias().iter())
                .chain(self.capture.groups().iter().flatten())
                .filter(|file| urls.contains(&file.url))
                .any(|file| self.stand_of(file, &list) == Some(AddStand::There)),
            Pick::Page | Pick::Link { .. } => false,
        };
        let added = (self.capture).add(uploads, target, pick, &info, browser, again);
        if let (Pick::Page, Some(id)) = (pick, added.first()) {
            (self.page_adds).insert(self.capture.url().to_owned(), id.clone());
        }
        self.adds.extend(added.iter().cloned());
        added
    }

    #[cfg(all(feature = "http", not(target_arch = "wasm32")))]
    fn fetch(
        &mut self,
        uploads: &crate::app::uploads::Uploads,
        target: crate::app::uploads::send::UploadTarget,
        pick: &Pick,
        browser: &BrowserState,
        folder: &std::path::Path,
    ) -> Vec<String> {
        let Pick::Medias { urls, .. } = pick else {
            return Vec::new();
        };
        let title = (self.title.as_deref().map(str::trim))
            .filter(|title| !title.is_empty())
            .map(str::to_owned);
        let mut added = Vec::new();
        for url in urls {
            let file = Pick::Medias {
                urls: vec![url.clone()],
                album: false,
            };
            if let Some(ask) = super::pictures::Ask::of(&self.capture, &file, browser) {
                let id = uploads.fetch(target.clone(), ask, title.clone(), folder);
                self.capture.uploads.insert(url.clone(), id.clone());
                added.push(id);
            }
        }
        added
    }

    /// Chooses the file of an add holding several
    /// ([`Uploads::choose_file`](crate::app::uploads::Uploads)): all of them are each
    /// their own add, whose ids are returned.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn choose_file(
        &mut self,
        uploads: &crate::app::uploads::Uploads,
        id: &str,
        file: Option<&str>,
    ) -> Vec<String> {
        let added = uploads.choose_file(id, file);
        self.adds.extend(added.iter().cloned());
        if !added.is_empty() {
            self.chosen.insert(id.to_owned(), added.clone());
        }
        added
    }

    /// What can be added to the library called `library` of what the user pressed: an image
    /// or a video, a link, and the page when a plugin reads it or there is nothing else.
    pub fn offers(
        &self,
        library: &str,
        link: Option<String>,
        media: Option<(FoundKind, String)>,
    ) -> Vec<PageOffer> {
        // This device downloads files only.
        let link = link.filter(|_| self.fetch.is_none());
        // A player's `blob:` is no file, a script's link no page.
        let media = media
            .filter(|(kind, url)| {
                let playlist = || *kind == FoundKind::Stream || self.is_playlist(url);
                web_url(url, None).is_some() && (self.fetch.is_none() || !playlist())
            })
            .map(|(kind, url)| {
                let what = match kind {
                    FoundKind::Image => "Image",
                    FoundKind::Video | FoundKind::Stream => "Video",
                };
                let urls = vec![url];
                (what, None, Pick::Medias { urls, album: false })
            });
        let reads = |url: &str| {
            let mut page = PageCapture::default();
            page.opened(url);
            with(&page.plugins(&self.plugins))
        };
        let link = (link.filter(|url| web_url(url, None).is_some()))
            .map(|url| ("Link", reads(&url), Pick::Link { url }));
        let mut picks: Vec<_> = media.into_iter().chain(link).collect();
        let read = reads(self.capture.url());
        if self.fetch.is_none() && (picks.is_empty() || read.is_some()) {
            picks.push(("Page", read, Pick::Page));
        }
        (picks.into_iter())
            .map(|(what, with, pick)| {
                let with = with.map(|with| format!(" {with}")).unwrap_or_default();
                let label = format!("Add {what} to “{library}”{with}");
                PageOffer { label, pick }
            })
            .collect()
    }

    /// What to show, `uploads` as the server's are now ([`Uploads::list`]).
    ///
    /// [`Uploads::list`]: crate::app::uploads::Uploads::list
    pub fn view(&self, uploads: &[Upload]) -> PagePanelView {
        let info = self.capture.info();
        let names = |label: &str, names: &[String]| {
            (!names.is_empty()).then(|| format!("{label}: {}", names.join(", ")))
        };
        let own: Vec<&Upload> = (uploads.iter())
            .filter(|upload| self.adds.contains(&upload.id))
            .collect();

        let listed = self.listed();
        let count = listed.len();
        let small = match self.show_small {
            true => 0,
            false => self
                .capture
                .medias()
                .iter()
                .filter(|f| f.is_small())
                .count(),
        };
        let album_of_picked = self.fetch.is_none()
            && self.picked.len() > 1
            && (listed.iter())
                .filter(|file| self.picked.contains(&file.url))
                .all(|file| file.kind == FoundKind::Image);
        let sections: Vec<FoundSection> = (SECTIONS.iter())
            .filter_map(|(kind, name)| {
                let files: Vec<FoundFile> = (listed.iter())
                    .filter(|file| file.kind == *kind)
                    .map(|file| FoundFile {
                        measured: measured(file),
                        mark: self.stand_of(file, uploads).map(AddMark::from),
                        picked: self.picked.contains(&file.url),
                        media: file.clone(),
                    })
                    .collect();
                (!files.is_empty()).then(|| FoundSection {
                    kind: *kind,
                    label: format!("{name} ({})", files.len()),
                    picked: files.iter().filter(|file| file.picked).count() as u32,
                    files,
                })
            })
            .collect();
        let albums: Vec<FoundAlbum> = (self.capture.groups().into_iter())
            .map(|files| FoundAlbum {
                label: match files.len() {
                    1 => "Album of 1 picture".to_owned(),
                    count => format!("Album of {count} pictures"),
                },
                mark: self.album_stand(&files, uploads).map(AddMark::from),
                files,
            })
            .collect();
        PagePanelView {
            url: self.capture.url().to_owned(),
            title: self.title().to_owned(),
            people: names("People", &info.people),
            tags: names("Tags", &info.tags),
            page: (self.fetch.is_none()).then(|| self.page_add(uploads)),
            count: match count {
                0 => albums.iter().map(|album| album.files.len()).sum::<usize>() as u32,
                count => count as u32,
            },
            show_small: match small {
                0 => "Show Small Files".to_owned(),
                small => format!("Show Small Files ({small})"),
            },
            empty: (albums.is_empty() && sections.is_empty()).then(|| {
                let said = match small {
                    0 => "The pictures and videos of the page show here once it loads them.",
                    _ => "Only small files so far.",
                };
                said.to_owned()
            }),
            add_picked: (!self.picked.is_empty()).then(|| format!("Add {}", self.picked.len())),
            album_of_picked,
            summary: summary(&own),
            to_see: (own.iter().rev())
                .filter(|upload| {
                    matches!(
                        AddStand::of(&upload.status),
                        AddStand::Failed | AddStand::Choose
                    )
                })
                .take(FAILURES)
                .map(|upload| (*upload).clone())
                .collect(),
            albums,
            sections,
        }
    }

    fn page_add(&self, uploads: &[Upload]) -> PageAdd {
        let reads = with(&self.capture.plugins(&self.plugins));
        let id = self.page_adds.get(self.capture.url());
        let adds: Vec<&Upload> = (id.into_iter())
            .flat_map(|id| self.uploads_of(id, uploads))
            .collect();
        let going = adds.iter().find(|add| !add.status.ended());
        PageAdd {
            reads: reads.is_some(),
            going: going.is_some(),
            mark: (going.is_none())
                .then(|| first_stand(adds.iter().map(|add| AddStand::of(&add.status))))
                .flatten()
                .map(AddMark::from),
            label: match (going, reads) {
                (Some(add), _) => add.status_text.clone(),
                (None, Some(with)) => format!("Add {with}"),
                (None, None) => "Add This Page".to_owned(),
            },
        }
    }

    /// The add `id`, or those that took its place.
    fn uploads_of<'a>(&self, id: &'a String, uploads: &'a [Upload]) -> Vec<&'a Upload> {
        let ids = (self.chosen.get(id)).map_or(std::slice::from_ref(id), Vec::as_slice);
        (uploads.iter())
            .filter(|upload| ids.contains(&upload.id))
            .collect()
    }

    /// Where the add of a file stands.
    fn stand_of(&self, file: &FoundMedia, uploads: &[Upload]) -> Option<AddStand> {
        let adds = self.uploads_of(file.upload.as_ref()?, uploads);
        first_stand(adds.iter().map(|add| AddStand::of(&add.status)))
    }

    /// Where an album stands, once all its files were added: together, or each apart (an
    /// encrypted library's).
    fn album_stand(&self, files: &[FoundMedia], uploads: &[Upload]) -> Option<AddStand> {
        if files.iter().any(|file| file.upload.is_none()) {
            return None;
        }
        first_stand(files.iter().filter_map(|file| self.stand_of(file, uploads)))
    }
}

/// Where several adds stand together: what is still to come, or to see, has the word.
fn first_stand(stands: impl Iterator<Item = AddStand>) -> Option<AddStand> {
    let stands: Vec<AddStand> = stands.collect();
    let first = [
        AddStand::Adding,
        AddStand::Choose,
        AddStand::Failed,
        AddStand::Added,
        AddStand::There,
    ];
    first.into_iter().find(|stand| stands.contains(stand))
}

/// An address as the page itself says it: "https://site.example" is
/// "https://site.example/" there, which is no other page.
fn address(url: &str) -> String {
    web_url(url, None).map_or_else(|| url.to_owned(), String::from)
}

/// Whether a text the page posted tells a part of a stream, as [`PageResponse::is_part`].
fn tells_part(text: &str) -> bool {
    let Ok(posted) = serde_json::from_str::<Posted>(text) else {
        return false;
    };
    let mime = posted.told.mime;
    let answer = PageResponse {
        url: posted.told.url,
        status: posted.told.status.unwrap_or(200),
        request_headers: Vec::new(),
        response_headers: (mime.into_iter())
            .map(|mime| ("content-type".to_owned(), mime))
            .collect(),
    };
    posted.redseat == "media" && answer.is_part()
}

/// The plugins an add goes through, as its command says them: "with Site Reader".
fn with(plugins: &[PagePlugin]) -> Option<String> {
    match plugins {
        [] => None,
        [plugin] => Some(format!("with {}", plugin.name)),
        several => Some(format!("with {} Plugins", several.len())),
    }
}

/// What became of the browser's adds, in a line: "Adding 3 · 12 added · 1 not added".
fn summary(uploads: &[&Upload]) -> Option<String> {
    let count = |stand: AddStand| {
        (uploads.iter())
            .filter(|upload| AddStand::of(&upload.status) == stand)
            .count()
    };
    let (going, added, there, choose, failed) = (
        count(AddStand::Adding),
        count(AddStand::Added),
        count(AddStand::There),
        count(AddStand::Choose),
        count(AddStand::Failed),
    );
    joined([
        (going > 0).then(|| format!("Adding {going}")),
        (added > 0).then(|| format!("{added} added")),
        (there > 0).then(|| format!("{there} already in the library")),
        (choose > 0).then(|| format!("{choose} with a file to choose")),
        (failed > 0).then(|| format!("{failed} not added")),
    ])
}

/// How big a file is, and whether it plays: "Playing · 1200 × 800 · 2.1 MB". No size for
/// one a parser finds a fuller picture of: what is added is bigger than what the page
/// loaded. A playlist's bytes say nothing of its video.
fn measured(file: &FoundMedia) -> Option<String> {
    let own = file.file == file.url;
    let side = file.width.zip(file.height).filter(|_| own);
    let size = (file.size).filter(|_| own && file.kind != FoundKind::Stream);
    joined([
        file.playing.then(|| "Playing".to_owned()),
        side.map(|(width, height)| format!("{width} × {height}")),
        size.map(text::bytes),
    ])
}

fn joined<const N: usize>(parts: [Option<String>; N]) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
