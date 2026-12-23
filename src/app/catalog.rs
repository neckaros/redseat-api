//! Movies and TV shows libraries as their screens show them, like the Redseat TV app:
//! a home (featured titles, then shelves: continue watching or up next, recently
//! added, unwatched, top rated, genres), every title in a chosen order, a movie's or a
//! show's page, and what Play plays.
//!
//! [`ServerCopy::home`] and [`ServerCopy::titles`] give a library's home and All grid,
//! [`CombinedHome`] those of several libraries of several servers together (the TV
//! app's home, Movies and Shows pages); each reads only the titles it shows, with
//! small queries of the copy (`queries`), and keeps nothing. [`Catalog`] holds every
//! title of a library ([`ServerCopy::catalog`]), for a text search and its suggestions
//! and a person's credits; its [`Catalog::home`] and [`Catalog::titles`], and
//! [`CombinedCatalog`], are the same rules on whole catalogs, deprecated.
//! [`ServerCopy::movie_page`] and [`ServerCopy::show_page`] read one title's page;
//! [`ServerCopy::files`] the files Play can play; [`ServerCopy::set_watched`] and
//! [`ServerCopy::save_progress`] change what the user watched. Read them again when a
//! [`super::Change`] of the library comes. Each tile says where its title lives
//! ([`Location`]).
//!
//! Units are the server's: a movie's or an episode's `duration` in minutes, `progress`
//! in milliseconds, dates in Unix milliseconds.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::library::MediaItem;
use crate::mirror::{FileLinks, ItemImage, SyncKind};
use crate::types::ItemWithRelations;
use crate::types::element_type::ElementType;
use crate::types::episode::Episode;
use crate::types::media::FileType;
use crate::types::movie::Movie;
use crate::types::person::{Person, PersonWithRoles};
use crate::types::serie::{Serie, SerieStatus};
use crate::types::tag::Tag;

use super::ServerCopy;
use super::filter::{self, NamedRelation, Relation, Token};
use super::text;
use crate::client::now_ms;
use crate::error::Result;
use crate::types::library::LibraryType;
use crate::types::media::{MediaQuery, RsSort, SqlOrder};

/// Titles a shelf shows at most.
pub const SHELF_LIMIT: usize = 20;
/// Titles the home features at most.
pub const FEATURED_LIMIT: usize = 6;
/// A movie stopped longer ago than this leaves Continue watching (10 days).
pub const RESUME_WINDOW: i64 = 10 * DAY;
/// Genres a home shows a shelf for, at most (a library's home, a combined Movies or
/// Shows page).
pub const GENRE_SHELVES: usize = 4;
/// A genre needs this many titles for a shelf of its own.
const GENRE_MIN: usize = 3;
/// Past this share of its runtime, a resume position is the end: the title starts
/// over.
const NEARLY_DONE: f32 = 0.95;
/// Played this far (a fraction of the length), a movie or an episode counts as
/// watched: what is left is the credits.
pub const WATCHED_AT: f64 = 0.9;

const DAY: i64 = 24 * 3600 * 1000;
const MINUTE: u64 = 60 * 1000;

/// Where a title lives: a library of a server. An app opens a tile's title in that
/// server's copy. A library's own catalog has an empty one until [`Catalog::at`] sets
/// it ([`ServerCopy::catalog`] does not know its server's id).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Location {
    pub server: String,
    pub library: String,
}

/// What a library holds: movies or TV shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CatalogKind {
    Movies,
    Shows,
}

/// A movie or a show.
#[derive(Debug, Clone, PartialEq)]
pub enum Title {
    Movie(Movie),
    Show(Serie),
}

impl Title {
    pub fn id(&self) -> &str {
        match self {
            Title::Movie(movie) => &movie.id,
            Title::Show(serie) => &serie.id,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Title::Movie(movie) => &movie.name,
            Title::Show(serie) => &serie.name,
        }
    }

    /// The names it is found by: its own, its original one, a show's other names.
    fn names(&self) -> impl Iterator<Item = &str> {
        let (original, alt) = match self {
            Title::Movie(movie) => (&movie.original, None),
            Title::Show(serie) => (&serie.original, serie.alt.as_ref()),
        };
        std::iter::once(self.name())
            .chain(original.as_deref())
            .chain(alt.into_iter().flatten().map(String::as_str))
    }

    pub fn year(&self) -> Option<u16> {
        match self {
            Title::Movie(movie) => movie.year,
            Title::Show(serie) => serie.year,
        }
    }

    pub fn overview(&self) -> Option<&str> {
        match self {
            Title::Movie(movie) => movie.overview.as_deref(),
            Title::Show(serie) => serie.overview.as_deref(),
        }
        .filter(|overview| !overview.trim().is_empty())
    }

    pub fn imdb_rating(&self) -> Option<f32> {
        match self {
            Title::Movie(movie) => movie.imdb_rating,
            Title::Show(serie) => serie.imdb_rating,
        }
        .filter(|rating| *rating > 0.)
    }

    /// When it joined the library.
    pub fn added(&self) -> u64 {
        match self {
            Title::Movie(movie) => movie.added,
            Title::Show(serie) => serie.added,
        }
    }

    /// Whether it has a wide image (a background or a card): what a featured title or
    /// a page's backdrop needs.
    pub fn has_backdrop(&self) -> bool {
        let (background, card) = match self {
            Title::Movie(movie) => (movie.backgroundv, movie.cardv),
            Title::Show(serie) => (serie.backgroundv, serie.cardv),
        };
        background > 0 || card > 0
    }

    /// What it is, over its name on a featured title or a page: "Movie" or "TV Show".
    pub fn eyebrow(&self) -> &'static str {
        self.kind().eyebrow()
    }

    pub fn kind(&self) -> TitleKind {
        match self {
            Title::Movie(_) => TitleKind::Movie,
            Title::Show(_) => TitleKind::Show,
        }
    }

    /// Its poster, background and card ([`ServerCopy::mirror`]'s `artwork`).
    pub fn image(&self) -> ItemImage {
        match self {
            Title::Movie(movie) => ItemImage::from(movie),
            Title::Show(serie) => ItemImage::from(serie),
        }
    }
}

/// A movie or a show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum TitleKind {
    Movie,
    Show,
}

impl TitleKind {
    /// What it is, over its name on a featured title or a page: "Movie" or "TV Show".
    pub fn eyebrow(self) -> &'static str {
        match self {
            TitleKind::Movie => "Movie",
            TitleKind::Show => "TV Show",
        }
    }
}

/// What a tile or a featured title shows of a movie or a show: enough to draw it, and
/// to open its page by id ([`ServerCopy::movie_page`], [`ServerCopy::show_page`]).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TitleSummary {
    pub kind: TitleKind,
    pub id: String,
    pub name: String,
    pub year: Option<u16>,
    /// Its poster, background and card.
    pub image: ItemImage,
}

impl TitleSummary {
    /// What it is, over its name on a featured title: "Movie" or "TV Show".
    pub fn eyebrow(&self) -> &'static str {
        self.kind.eyebrow()
    }
}

impl From<&Title> for TitleSummary {
    fn from(title: &Title) -> Self {
        TitleSummary {
            kind: title.kind(),
            id: title.id().to_owned(),
            name: title.name().to_owned(),
            year: title.year(),
            image: title.image(),
        }
    }
}

/// What a landscape card shows of an episode (Up next).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct EpisodeSummary {
    pub serie: String,
    pub season: u32,
    pub number: u32,
    pub name: Option<String>,
    /// The user watched it.
    pub watched: bool,
    /// Its still.
    pub image: ItemImage,
}

impl EpisodeSummary {
    /// Its id among the series' episodes, as [`Episode::id`].
    pub fn id(&self) -> String {
        format!("{}x{}x{}", self.serie, self.season, self.number)
    }

    /// What Play plays for it.
    pub fn playable(&self) -> Playable {
        Playable::Episode {
            serie: self.serie.clone(),
            season: self.season,
            number: self.number,
        }
    }
}

impl From<&Episode> for EpisodeSummary {
    fn from(episode: &Episode) -> Self {
        EpisodeSummary {
            serie: episode.serie.clone(),
            season: episode.season,
            number: episode.number,
            name: episode.name.clone(),
            watched: is_watched(episode.watched),
            image: ItemImage::from(episode),
        }
    }
}

/// What Play plays: a movie, or an episode of a show.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Playable {
    Movie(String),
    Episode {
        serie: String,
        season: u32,
        number: u32,
    },
}

impl Playable {
    pub fn episode(episode: &Episode) -> Playable {
        Playable::Episode {
            serie: episode.serie.clone(),
            season: episode.season,
            number: episode.number,
        }
    }
}

/// A Play button: what it plays, where it starts and what it says.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Play {
    pub target: Playable,
    /// Where playback starts, in milliseconds: the resume position, or 0.
    pub start: u64,
    /// "Play", "Resume 12:05" (a movie, where it starts), "Play S2, E5", "Resume S2,
    /// E5".
    pub label: String,
}

impl Play {
    /// Whether it starts where the user stopped.
    pub fn resumes(&self) -> bool {
        self.start > 0
    }
}

/// How a shelf draws its titles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ShelfStyle {
    /// Wide cards (16:9) with a subtitle and a progress bar: what to watch now.
    Landscape,
    /// Posters (2:3) with the name and the year.
    Poster,
}

/// Which shelf it is.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ShelfKind {
    ContinueWatching,
    UpNext,
    /// What comes out next: episodes about to air, movies about to be released in
    /// digital (combined homes).
    ComingNext,
    /// The first unwatched aired episode of every show, started or not (combined
    /// homes).
    OnDeck,
    RecentlyAdded,
    /// The movies added last, on a combined home of movies and shows.
    RecentlyAddedMovies,
    /// The shows added last, on a combined home of movies and shows.
    RecentlyAddedShows,
    Unwatched,
    TopRated,
    /// The titles of a tag (its id).
    Genre(String),
    /// The titles of every tag with this name, trimmed and in lower case: a combined
    /// home's genre (each library has its own tag ids).
    GenreName(String),
}

/// A title on a shelf, in a grid or featured.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Tile {
    pub title: TitleSummary,
    /// Where it lives.
    pub location: Location,
    /// The episode a landscape card is about (Up Next, Coming Next, On Deck).
    pub episode: Option<EpisodeSummary>,
    /// Under the name: the year on a poster; "12 min left", "New release", "S2, E5 ·
    /// Next episode", "S2, E5 · Pilot", "Digital release" on a landscape card.
    pub subtitle: String,
    /// Its IMDb rating, "7.8", for a badge on its image: the title's, or the episode's
    /// on an episode's card.
    pub imdb: Option<String>,
    /// When it comes out, by calendar day, on a Coming Next card: "Today", "Tomorrow",
    /// "In 3 days", "Oct 12" ([`text::when`]).
    pub when: Option<String>,
    /// It has not come out yet (Coming Next).
    pub upcoming: bool,
    /// How far the user is, from 0 to 1, when they started it.
    pub progress: Option<f32>,
    /// A watched movie (a show is never marked as a whole).
    pub watched: bool,
    /// A file can be played.
    pub available: bool,
    /// What a click plays at once on a landscape card; other tiles open the title's
    /// page.
    pub play: Option<Play>,
}

/// A row of titles under a heading.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Shelf {
    pub kind: ShelfKind,
    pub heading: String,
    pub style: ShelfStyle,
    pub tiles: Vec<Tile>,
}

/// A title the home's billboard shows.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Featured {
    pub title: TitleSummary,
    /// Where it lives.
    pub location: Location,
    /// A file can be played.
    pub available: bool,
    /// What it is about, when the server has it.
    pub overview: Option<String>,
    /// "2019 · Drama, Crime · 2h 5m" (or "3 seasons").
    pub meta: String,
    /// Its IMDb rating, "7.8", for a chip beside the meta line.
    pub imdb: Option<String>,
    /// Its progress when the user started it.
    pub progress: Option<f32>,
    pub play: Option<Play>,
}

/// A library's home.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Home {
    pub featured: Vec<Featured>,
    pub shelves: Vec<Shelf>,
}

/// The order of every title.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum TitleSort {
    #[default]
    Name,
    Added,
    Released,
    Rating,
}

impl TitleSort {
    pub const ALL: [TitleSort; 4] = [
        TitleSort::Name,
        TitleSort::Added,
        TitleSort::Released,
        TitleSort::Rating,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TitleSort::Name => "Title",
            TitleSort::Added => "Recently Added",
            TitleSort::Released => "Release Date",
            TitleSort::Rating => "IMDb Rating",
        }
    }
}

/// Which titles show, by what the user watched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum WatchedFilter {
    #[default]
    All,
    Unwatched,
    Watched,
}

impl WatchedFilter {
    pub const ALL: [WatchedFilter; 3] = [
        WatchedFilter::All,
        WatchedFilter::Unwatched,
        WatchedFilter::Watched,
    ];

    pub fn label(self) -> &'static str {
        match self {
            WatchedFilter::All => "All",
            WatchedFilter::Unwatched => "Unwatched",
            WatchedFilter::Watched => "Watched",
        }
    }
}

/// What the user searched among every title: a text in their names, and genres or
/// people each title must have. The default finds every title.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TitleSearch {
    /// Searched in the titles' names, their original and other names, without case or
    /// accents ([`filter::fold`]).
    pub text: String,
    /// Each must match: a genre ([`Relation::Tag`]) or someone in the cast or crew
    /// ([`Relation::Person`]).
    pub relations: Vec<NamedRelation>,
}

impl TitleSearch {
    /// Whether it finds every title: no token.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.relations.is_empty()
    }

    /// What is searched, each with what its removable token reads: the text, then
    /// the genres and people in the order picked.
    pub fn tokens(&self) -> Vec<(Token, String)> {
        let text = self.text.trim();
        let text = (!text.is_empty()).then(|| (Token::Text, format!("“{text}”")));
        (text.into_iter())
            .chain(
                (self.relations.iter())
                    .map(|named| (Token::Relation(named.relation.clone()), named.name.clone())),
            )
            .collect()
    }

    /// Removes what a token shows.
    pub fn remove(&mut self, token: &Token) {
        match token {
            Token::Text => self.text.clear(),
            Token::Relation(relation) => self.relations.retain(|r| &r.relation != relation),
            _ => {}
        }
    }
}

/// A title of a catalog, with what its screens need.
#[derive(Debug, Clone)]
struct Entry {
    title: Title,
    /// Its tags' ids: its genres.
    genres: Vec<String>,
    /// The ids of its cast and crew.
    people: Vec<String>,
    /// Its cast and crew with their roles in it, as its details give them.
    credits: Vec<PersonWithRoles>,
    /// A file can be played: a movie with a media, a show with an episode's.
    available: bool,
    /// A show's episodes in order, specials (season 0) last.
    episodes: Vec<Episode>,
}

/// A movies or shows library's titles, read from the copy ([`ServerCopy::catalog`]).
/// A clone is cheap: its titles are shared, its location and `now` are its own.
#[derive(Debug, Clone)]
pub struct Catalog {
    kind: CatalogKind,
    /// Where its library is: what its tiles say.
    location: Location,
    entries: Arc<Vec<Entry>>,
    /// Tag names by id.
    genres: Arc<HashMap<String, String>>,
    /// The cast and crew of its titles, by id.
    people: Arc<HashMap<String, Person>>,
    links: Arc<FileLinks>,
    /// When its rules apply, in Unix milliseconds: what aired, what is recent, what
    /// was resumed lately. Every rule reads it as it runs, nothing is computed from it
    /// beforehand: [`Catalog::with_now`] moves it.
    now: i64,
}

impl Catalog {
    /// A catalog of movies (with their tags' names and what has a file), read at `now`.
    pub fn movies(
        movies: Vec<ItemWithRelations<Movie>>,
        tags: &[Tag],
        links: FileLinks,
        now: i64,
    ) -> Catalog {
        let people = cast(movies.iter().map(|movie| movie.relations.as_ref()));
        let entries = movies
            .into_iter()
            .map(|movie| Entry {
                genres: tag_ids(movie.relations.as_ref()),
                people: person_ids(movie.relations.as_ref()),
                credits: credits(movie.relations.as_ref()),
                available: links.movies.contains(&movie.item.id),
                title: Title::Movie(movie.item),
                episodes: Vec::new(),
            })
            .collect();
        Catalog::new(CatalogKind::Movies, entries, tags, links, now).with_people(people)
    }

    /// A catalog of shows with their episodes (of every show, in any order).
    pub fn shows(
        series: Vec<ItemWithRelations<Serie>>,
        episodes: Vec<Episode>,
        tags: &[Tag],
        links: FileLinks,
        now: i64,
    ) -> Catalog {
        let mut by_serie: HashMap<String, Vec<Episode>> = HashMap::new();
        for episode in episodes {
            by_serie
                .entry(episode.serie.clone())
                .or_default()
                .push(episode);
        }
        let people = cast(series.iter().map(|serie| serie.relations.as_ref()));
        let entries = series
            .into_iter()
            .map(|serie| {
                let episodes = by_serie.remove(&serie.item.id).unwrap_or_default();
                show_entry(serie, episodes, &links)
            })
            .collect();
        Catalog::new(CatalogKind::Shows, entries, tags, links, now).with_people(people)
    }

    fn with_people(mut self, people: HashMap<String, Person>) -> Catalog {
        self.people = Arc::new(people);
        self
    }

    fn new(
        kind: CatalogKind,
        entries: Vec<Entry>,
        tags: &[Tag],
        links: FileLinks,
        now: i64,
    ) -> Catalog {
        let genres = (tags.iter())
            .map(|tag| (tag.id.clone(), tag.name.clone()))
            .collect();
        Catalog {
            kind,
            location: Location::default(),
            entries: Arc::new(entries),
            genres: Arc::new(genres),
            people: Arc::default(),
            links: Arc::new(links),
            now,
        }
    }

    pub fn kind(&self) -> CatalogKind {
        self.kind
    }

    /// The same catalog with its rules applied at `now` (Unix milliseconds) instead of
    /// when it was read: a catalog kept for a while stays right about what aired, what
    /// is recent and what was resumed lately.
    pub fn with_now(mut self, now: i64) -> Catalog {
        self.now = now;
        self
    }

    /// When its rules apply ([`Catalog::with_now`]).
    pub fn now(&self) -> i64 {
        self.now
    }

    /// Whether `other` shares its titles: the same read, kept.
    pub fn same_titles(&self, other: &Catalog) -> bool {
        Arc::ptr_eq(&self.entries, &other.entries)
    }

    /// The same catalog, its tiles and featured titles saying they live in `library` of
    /// `server`.
    pub fn at(mut self, server: impl Into<String>, library: impl Into<String>) -> Catalog {
        self.location = Location {
            server: server.into(),
            library: library.into(),
        };
        self
    }

    /// Where its library is ([`Catalog::at`]).
    pub fn location(&self) -> &Location {
        &self.location
    }

    /// How many titles it has.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The home: featured titles, then the shelves that have titles.
    #[deprecated(
        since = "0.52.0",
        note = "read every title at once: use `ServerCopy::home`, which reads a shelf's titles only"
    )]
    pub fn home(&self) -> Home {
        self.home_rules()
    }

    fn home_rules(&self) -> Home {
        match self.kind {
            CatalogKind::Movies => self.movies_home(),
            CatalogKind::Shows => self.shows_home(),
        }
    }

    /// Every title matching `filter`, in `order`, as poster tiles.
    #[deprecated(
        since = "0.52.0",
        note = "read every title at once: use `ServerCopy::titles`, which reads light rows"
    )]
    pub fn titles(&self, order: TitleSort, filter: WatchedFilter) -> Vec<Tile> {
        self.search(order, filter, &TitleSearch::default())
    }

    /// The titles matching `filter` and `search`, in `order`, as poster tiles.
    pub fn search(
        &self,
        order: TitleSort,
        filter: WatchedFilter,
        search: &TitleSearch,
    ) -> Vec<Tile> {
        let text = filter::fold(search.text.trim());
        let mut entries: Vec<&Entry> = (self.entries.iter())
            .filter(|entry| match filter {
                WatchedFilter::All => true,
                WatchedFilter::Unwatched => !self.finished(entry),
                WatchedFilter::Watched => self.finished(entry),
            })
            .filter(|entry| filter::found_by(&text, entry.title.names()))
            .filter(|entry| {
                (search.relations.iter()).all(|named| match &named.relation {
                    Relation::Tag(id) => entry.genres.contains(id),
                    Relation::Person(id) => entry.people.contains(id),
                    Relation::Serie(_) => false,
                })
            })
            .collect();
        entries.sort_by_cached_key(|entry| sort_key(order, &entry.title));
        entries.into_iter().map(|e| self.poster(e)).collect()
    }

    /// What a search field offers for what was typed: the genres and the people of
    /// these titles whose name matches, `per_kind` of each at most, people first, the
    /// ones already `picked` left out ([`filter::suggestions`]).
    pub fn suggestions(
        &self,
        typed: &str,
        picked: &[NamedRelation],
        per_kind: usize,
    ) -> Vec<NamedRelation> {
        let mut genres = HashSet::new();
        let mut people = HashSet::new();
        for entry in self.entries.iter() {
            genres.extend(entry.genres.iter());
            people.extend(entry.people.iter());
        }
        let genres = (genres.into_iter()).filter_map(|id| {
            Some(NamedRelation {
                relation: Relation::Tag(id.clone()),
                name: self.genres.get(id)?.clone(),
            })
        });
        let people = (people.into_iter()).filter_map(|id| {
            Some(NamedRelation {
                relation: Relation::Person(id.clone()),
                name: self.people.get(id)?.name.clone(),
            })
        });
        let choices: Vec<filter::Suggestible> = (genres.chain(people)).map(Into::into).collect();
        filter::suggestions(typed, &choices, picked, per_kind)
    }

    /// Someone in the cast or crew of these titles: their portrait for a suggestion
    /// or a token.
    pub fn person(&self, id: &str) -> Option<&Person> {
        self.people.get(id)
    }

    /// The titles `person` is in the cast or crew of, the latest released first, as
    /// poster tiles, each with their credit in it (`None` when the title names them
    /// without details).
    pub fn credits(&self, person: &str) -> Vec<(Tile, Option<PersonWithRoles>)> {
        let search = TitleSearch {
            text: String::new(),
            relations: vec![NamedRelation {
                relation: Relation::Person(person.to_owned()),
                name: String::new(),
            }],
        };
        let tiles = self.search(TitleSort::Released, WatchedFilter::All, &search);
        (tiles.into_iter())
            .map(|tile| {
                let credit = (self.entries.iter())
                    .find(|e| e.title.id() == tile.title.id)
                    .and_then(|e| e.credits.iter().find(|c| c.person.id == person))
                    .cloned();
                (tile, credit)
            })
            .collect()
    }

    /// Whether the user watched it all: a movie marked watched, a show whose aired
    /// episodes are all watched.
    fn finished(&self, entry: &Entry) -> bool {
        finished(entry, self.now)
    }

    fn poster(&self, entry: &Entry) -> Tile {
        let (watched, progress) = match &entry.title {
            Title::Movie(movie) => (is_watched(movie.watched), movie_progress(movie)),
            Title::Show(_) => (false, None),
        };
        Tile {
            title: TitleSummary::from(&entry.title),
            location: self.location.clone(),
            episode: None,
            subtitle: (entry.title.year())
                .map(|year| year.to_string())
                .unwrap_or_default(),
            imdb: imdb(entry.title.imdb_rating()),
            when: None,
            upcoming: false,
            progress,
            watched,
            available: entry.available,
            play: None,
        }
    }

    fn movies_home(&self) -> Home {
        let recent = self.by_added(|_| true);
        let unwatched = self.by_added(|entry| !self.finished(entry));
        let shelves = vec![
            self.continue_watching(),
            self.posters(ShelfKind::RecentlyAdded, &recent),
            self.posters(ShelfKind::Unwatched, &unwatched),
            self.posters(ShelfKind::TopRated, &self.top_rated()),
        ];
        // Featured: unwatched and recent ones in turn, with a backdrop and a file.
        let featured = interleave_picks((&unwatched, true), (&recent, true), featurable)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|entry| self.featured_movie(entry))
            .collect();
        assemble(shelves, self.genre_shelves(), featured)
    }

    /// Continue watching: started, not watched nor done, stopped lately, with a file.
    fn continue_watching(&self) -> Shelf {
        let movie = |entry: &Entry| match &entry.title {
            Title::Movie(movie) => Some(movie.clone()),
            Title::Show(_) => None,
        };
        let mut resumed: Vec<(&Entry, Movie)> = (self.entries.iter())
            .filter_map(|entry| Some((entry, movie(entry)?)))
            .filter(|(entry, movie)| {
                entry.available
                    && movie_progress(movie).is_some()
                    && movie
                        .progress_modified
                        .is_none_or(|at| at as i64 >= self.now - RESUME_WINDOW)
            })
            .collect();
        resumed
            .sort_by_key(|(_, movie)| Reverse(movie.progress_modified.unwrap_or(movie.modified)));
        let continuing = (resumed.into_iter())
            .take(SHELF_LIMIT)
            .map(|(entry, movie)| Tile {
                subtitle: movie_left(&movie),
                progress: movie_progress(&movie),
                watched: false,
                available: true,
                play: Some(movie_play(&movie)),
                episode: None,
                imdb: imdb(entry.title.imdb_rating()),
                when: None,
                upcoming: false,
                location: self.location.clone(),
                title: TitleSummary::from(&entry.title),
            })
            .collect();
        self.shelf(
            ShelfKind::ContinueWatching,
            ShelfStyle::Landscape,
            continuing,
        )
    }

    /// A featured movie: it plays where the user stopped.
    fn featured_movie(&self, entry: &Entry) -> Option<Featured> {
        let Title::Movie(movie) = &entry.title else {
            return None;
        };
        Some(Featured {
            meta: self.meta(entry),
            imdb: imdb(entry.title.imdb_rating()),
            progress: movie_progress(movie),
            play: Some(movie_play(movie)),
            overview: entry.title.overview().map(str::to_owned),
            location: self.location.clone(),
            available: entry.available,
            title: TitleSummary::from(&entry.title),
        })
    }

    fn shows_home(&self) -> Home {
        // Up next: the next episode of every show the user started, the latest first.
        let next: Vec<(&Entry, &Episode, i64)> = (self.entries.iter())
            .filter_map(|entry| {
                let regular: Vec<&Episode> =
                    (entry.episodes.iter()).filter(|e| e.season > 0).collect();
                let started =
                    (regular.iter()).any(|e| is_watched(e.watched) || e.progress.unwrap_or(0) > 0);
                if !started {
                    return None;
                }
                let episode = next_episode(&regular)?;
                let last_watched = (regular.iter())
                    .filter_map(|e| e.watched.filter(|w| *w > 0))
                    .max()
                    .unwrap_or(0);
                Some((entry, episode, last_watched))
            })
            .collect();
        let up_next = self.up_next(next);

        let recent = self.by_added(|_| true);
        let shelves = vec![
            up_next,
            self.posters(ShelfKind::RecentlyAdded, &recent),
            self.posters(ShelfKind::TopRated, &self.top_rated()),
        ];
        let featured = (recent.iter().copied())
            .filter(|entry| featurable(entry))
            .take(FEATURED_LIMIT)
            .map(|entry| self.featured_show(entry))
            .collect();
        assemble(shelves, self.genre_shelves(), featured)
    }

    /// Up next: of the shows started (in the catalog's order), each with its next
    /// episode and when it was last watched, those whose episode aired and has a file,
    /// the latest first.
    fn up_next(&self, started: Vec<(&Entry, &Episode, i64)>) -> Shelf {
        let mut next: Vec<(i64, Tile)> = (started.into_iter())
            .filter(|(_, episode, _)| aired(episode, self.now) && self.has_file(episode))
            .map(|(entry, episode, last_watched)| {
                let recency = last_watched
                    .max(episode.progress_modified.unwrap_or(0) as i64)
                    .max(episode.airdate.unwrap_or(0));
                (recency, self.episode_tile(entry, episode))
            })
            .collect();
        next.sort_by_key(|(recency, _)| Reverse(*recency));
        let up_next = (next.into_iter())
            .take(SHELF_LIMIT)
            .map(|(_, tile)| tile)
            .collect();
        self.shelf(ShelfKind::UpNext, ShelfStyle::Landscape, up_next)
    }

    /// A featured show: it plays its next episode.
    fn featured_show(&self, entry: &Entry) -> Featured {
        Featured {
            meta: self.meta(entry),
            imdb: imdb(entry.title.imdb_rating()),
            progress: None,
            play: self.show_play(entry),
            overview: entry.title.overview().map(str::to_owned),
            location: self.location.clone(),
            available: entry.available,
            title: TitleSummary::from(&entry.title),
        }
    }

    /// A landscape card of a show's next episode.
    fn episode_tile(&self, entry: &Entry, episode: &Episode) -> Tile {
        let progress = episode_progress(episode);
        let state = match episode_left(episode) {
            Some(left) => left,
            None if progress.is_some() => "Resume".to_owned(),
            None => "Next episode".to_owned(),
        };
        Tile {
            title: TitleSummary::from(&entry.title),
            location: self.location.clone(),
            subtitle: format!("{} · {state}", episode_label(episode)),
            imdb: imdb(episode.imdb_rating.filter(|r| *r > 0.)),
            when: None,
            upcoming: false,
            progress,
            watched: false,
            available: true,
            play: Some(episode_play(episode)),
            episode: Some(EpisodeSummary::from(episode)),
        }
    }

    /// What a show's Play plays: its next episode, when it has a file.
    fn show_play(&self, entry: &Entry) -> Option<Play> {
        let regular: Vec<&Episode> = (entry.episodes.iter()).filter(|e| e.season > 0).collect();
        next_episode(&regular)
            .filter(|episode| self.has_file(episode))
            .map(episode_play)
    }

    fn has_file(&self, episode: &Episode) -> bool {
        (self.links).has_episode(&episode.serie, episode.season, episode.number)
    }

    /// The titles `keep` keeps, the last added first.
    fn by_added(&self, keep: impl Fn(&Entry) -> bool) -> Vec<&Entry> {
        let mut entries: Vec<&Entry> = self.entries.iter().filter(|e| keep(e)).collect();
        entries.sort_by_key(|e| Reverse(e.title.added()));
        entries
    }

    /// The titles with an IMDb rating, the best first.
    fn top_rated(&self) -> Vec<&Entry> {
        let mut entries: Vec<&Entry> = (self.entries.iter())
            .filter(|e| e.title.imdb_rating().is_some())
            .collect();
        entries.sort_by_key(|e| Reverse((e.title.imdb_rating().unwrap_or(0.) * 100.) as i64));
        entries
    }

    /// A shelf for each of the genres with the most titles.
    fn genre_shelves(&self) -> Vec<Shelf> {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for entry in self.entries.iter() {
            for genre in &entry.genres {
                *counts.entry(genre).or_default() += 1;
            }
        }
        let counts = counts.into_iter().map(|(id, count)| (id.to_owned(), count));
        (self.chosen_genres(counts).into_iter())
            .map(|id| {
                let titles = self.by_added(|entry| entry.genres.contains(&id));
                self.genre_shelf(id, &titles)
            })
            .collect()
    }

    /// The genres a home has a shelf for, from how many times its titles list each tag
    /// (by id): those named, listed [`GENRE_MIN`] times or more, the most first, ties
    /// by name without case (then id), [`GENRE_SHELVES`] at most.
    fn chosen_genres(&self, counts: impl IntoIterator<Item = (String, usize)>) -> Vec<String> {
        let mut genres: Vec<(String, usize, String)> = (counts.into_iter())
            .filter(|(_, count)| *count >= GENRE_MIN)
            .filter_map(|(id, count)| {
                let name = self.genres.get(&id)?.to_lowercase();
                Some((id, count, name))
            })
            .collect();
        genres.sort_by(|a, b| (Reverse(a.1), &a.2, &a.0).cmp(&(Reverse(b.1), &b.2, &b.0)));
        (genres.into_iter())
            .take(GENRE_SHELVES)
            .map(|(id, _, _)| id)
            .collect()
    }

    /// A genre's shelf: its titles, the last added first.
    fn genre_shelf(&self, id: String, titles: &[&Entry]) -> Shelf {
        let heading = self.genres.get(&id).cloned().unwrap_or_default();
        let mut shelf = self.posters(ShelfKind::Genre(id), titles);
        shelf.heading = heading;
        shelf
    }

    fn posters(&self, kind: ShelfKind, entries: &[&Entry]) -> Shelf {
        let tiles = (entries.iter())
            .take(SHELF_LIMIT)
            .map(|entry| self.poster(entry))
            .collect();
        self.shelf(kind, ShelfStyle::Poster, tiles)
    }

    fn shelf(&self, kind: ShelfKind, style: ShelfStyle, tiles: Vec<Tile>) -> Shelf {
        let heading = match (&kind, self.kind) {
            (ShelfKind::ContinueWatching, _) => "Continue Watching",
            (ShelfKind::UpNext, _) => "Up Next",
            (ShelfKind::RecentlyAdded, CatalogKind::Movies) => "Recently Added",
            (ShelfKind::RecentlyAdded, CatalogKind::Shows) => "Recently Added Shows",
            (ShelfKind::Unwatched, _) => "Unwatched",
            (ShelfKind::TopRated, _) => "Top Rated",
            (ShelfKind::ComingNext, _) => "Coming Next",
            (ShelfKind::OnDeck, _) => "On Deck",
            (ShelfKind::RecentlyAddedMovies, _) => "Recently Added Movies",
            (ShelfKind::RecentlyAddedShows, _) => "Recently Added Shows",
            (ShelfKind::Genre(_) | ShelfKind::GenreName(_), _) => "",
        };
        Shelf {
            kind,
            heading: heading.to_owned(),
            style,
            tiles,
        }
    }

    /// The genres' names of an entry, the first two.
    fn genre_names(&self, entry: &Entry) -> Vec<String> {
        (entry.genres.iter())
            .filter_map(|id| self.genres.get(id).cloned())
            .take(2)
            .collect()
    }

    /// "2019 · Drama, Crime · 2h 5m", or "… · 3 seasons" for a show.
    fn meta(&self, entry: &Entry) -> String {
        let length = match &entry.title {
            Title::Movie(movie) => movie.duration.map(|m| text::runtime(u64::from(m))),
            Title::Show(_) => seasons_label(&entry.episodes),
        };
        meta_line(entry.title.year(), &self.genre_names(entry), length)
    }
}

/// A movie's page. It holds what the page shows, never the whole movie: read that
/// from the copy by its id when needed ([`ServerCopy::movie`]).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct MoviePage {
    /// Its id, name, year and images.
    pub title: TitleSummary,
    /// What it is about, when the server has it.
    pub overview: Option<String>,
    /// "2019 · Drama, Crime · 2h 5m".
    pub meta: String,
    /// Its IMDb rating, "7.8", for a chip beside the meta line.
    pub imdb: Option<String>,
    /// Its runtime in minutes, when the server has it: shown with no file too.
    pub runtime: Option<u32>,
    /// The user's rating, 1 to 10 ([`ServerCopy::title_rating`]).
    pub rating: Option<u8>,
    pub genres: Vec<String>,
    /// The tags' ids of [`Self::genres`], in the same order.
    pub genre_ids: Vec<String>,
    pub watched: bool,
    pub progress: Option<f32>,
    /// "1h 12m left" while started.
    pub left: Option<String>,
    /// Play or Resume, with a file.
    pub play: Option<Play>,
    /// Plays from the start, while it resumes.
    pub start_over: Option<Play>,
    /// Its video files: the first one plays.
    pub files: Vec<FileRow>,
    /// Released, original title, country...
    pub facts: Vec<Fact>,
    /// Its cast and crew, then the people tagged on its files ([`movie_page`]).
    pub cast: Vec<CastMember>,
    /// Its original language's code, as the server has it ("en"): a player's audio
    /// and subtitles ([`super::tracks::choose_audio`]).
    pub lang: Option<String>,
}

/// A label and its value on a page: "Released", "Mar 3, 2021".
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Fact {
    pub label: String,
    pub value: String,
}

/// The facts of a page, in order, from labels and values: the absent and blank
/// values left out.
pub(crate) fn facts<'a>(rows: impl IntoIterator<Item = (&'a str, Option<String>)>) -> Vec<Fact> {
    (rows.into_iter())
        .filter_map(|(label, value)| {
            let value = value.filter(|v| !v.trim().is_empty())?;
            Some(Fact {
                label: label.to_owned(),
                value,
            })
        })
        .collect()
}

/// Someone on a title's page: in its cast or crew, or tagged on its files. Read the
/// whole person from the copy by their id when needed ([`ServerCopy::person`]).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct CastMember {
    pub id: String,
    pub name: String,
    /// Their portrait.
    pub image: ItemImage,
    /// "Actor · as Tyler Durden", "Director"; `None` when the title names them
    /// without a role, and for the people tagged on its files.
    pub role: Option<String>,
}

impl CastMember {
    fn new(person: &Person, role: Option<String>) -> CastMember {
        CastMember {
            id: person.id.clone(),
            name: person.name.clone(),
            image: ItemImage::from(person),
            role,
        }
    }
}

/// A title's cast and crew, by their rank in it (the unranked last, in the order
/// given), then the people of `tagged` it does not credit, by name.
fn cast_members(relations: Option<&crate::types::Relations>, tagged: &[Person]) -> Vec<CastMember> {
    let credits = ranked_credits(relations);
    let credited: HashSet<&str> = (credits.iter()).map(|c| c.person.id.as_str()).collect();
    let mut tagged: Vec<&Person> = (tagged.iter())
        .filter(|person| !credited.contains(person.id.as_str()))
        .collect();
    tagged.sort_by_cached_key(|person| (person.name.to_lowercase(), person.id.clone()));
    tagged.dedup_by(|a, b| a.id == b.id);
    (credits.iter())
        .map(|credit| CastMember::new(&credit.person, super::person::credit_role(credit)))
        .chain(
            tagged
                .into_iter()
                .map(|person| CastMember::new(person, None)),
        )
        .collect()
}

/// A show's page. It holds what the page shows, never the whole show: read that from
/// the copy by its id when needed ([`ServerCopy::serie`]).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ShowPage {
    /// Its id, name, year and images.
    pub title: TitleSummary,
    /// What it is about, when the server has it.
    pub overview: Option<String>,
    /// "2008 · Drama · 5 seasons".
    pub meta: String,
    /// Its IMDb rating, "9.5", for a chip beside the meta line.
    pub imdb: Option<String>,
    /// The user's rating, 1 to 10 ([`ServerCopy::title_rating`]).
    pub rating: Option<u8>,
    pub genres: Vec<String>,
    /// The tags' ids of [`Self::genres`], in the same order.
    pub genre_ids: Vec<String>,
    /// Its seasons in order, specials last.
    pub seasons: Vec<Season>,
    /// The season to open on: the next episode's, else the first regular one.
    pub current_season: Option<u32>,
    /// Plays the next episode, with a file.
    pub play: Option<Play>,
    /// Status, original title, language, ratings.
    pub facts: Vec<Fact>,
    /// Its cast and crew, by their rank in it.
    pub cast: Vec<CastMember>,
    /// Its original language's code, as the server has it ("en"): a player's audio
    /// and subtitles ([`super::tracks::choose_audio`]).
    pub lang: Option<String>,
}

/// A season of a show's page.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Season {
    pub number: u32,
    /// "Season 2", or "Specials".
    pub name: String,
    pub episodes: Vec<EpisodeRow>,
}

/// An episode on a show's page.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct EpisodeRow {
    /// Which episode, its name and its still.
    pub episode: EpisodeSummary,
    /// "1. Pilot", or "1. Episode 1" without a name.
    pub name: String,
    /// "Mar 3, 2021 · 45m · 12m left".
    pub details: String,
    /// What it is about, when the server has it.
    pub overview: Option<String>,
    /// Its IMDb rating, "7.8".
    pub imdb: Option<String>,
    /// Its runtime in minutes, when the server has it: shown with no file too.
    pub runtime: Option<u32>,
    pub watched: bool,
    pub progress: Option<f32>,
    /// It has not aired yet.
    pub upcoming: bool,
    /// A file can be played.
    pub available: bool,
    /// The next episode to watch.
    pub next: bool,
    pub play: Option<Play>,
}

/// A video file of a movie or an episode. Read the whole media from the copy by its
/// id when needed ([`ServerCopy::files`]).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FileRow {
    /// The media's id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// "2160p · 14.2 GB · 2:01:13".
    pub details: String,
}

impl From<&MediaItem> for FileRow {
    fn from(media: &MediaItem) -> FileRow {
        let item = &media.item;
        let mut parts = Vec::new();
        if let Some(height) = item.height.filter(|h| *h > 0) {
            parts.push(format!("{height}p"));
        }
        if let Some(size) = item.size.filter(|s| *s > 0) {
            parts.push(text::bytes(size));
        }
        if let Some(duration) = item.duration.filter(|d| *d > 0) {
            parts.push(text::duration(duration as u64));
        }
        FileRow {
            id: item.id.clone(),
            name: item.name.clone(),
            details: parts.join(" · "),
        }
    }
}

/// Whether a media can be played as a video.
pub fn is_video(media: &MediaItem) -> bool {
    media.item.kind == FileType::Video || media.item.mimetype.starts_with("video/")
}

/// A movie's page from its copy, its tags, its video files and the people tagged on
/// them, at `now`.
///
/// Its cast: the movie's cast and crew by their rank in it (the unranked last), then
/// the people of `tagged` the movie does not credit, by name.
pub fn movie_page(
    movie: ItemWithRelations<Movie>,
    tags: &[Tag],
    files: Vec<MediaItem>,
    tagged: &[Person],
    now: i64,
) -> MoviePage {
    let cast = cast_members(movie.relations.as_ref(), tagged);
    let catalog = Catalog::movies(vec![movie.clone()], tags, FileLinks::default(), now);
    let (genre_ids, genres) = (catalog.entries.first())
        .map(|entry| catalog.named_genres(entry))
        .unwrap_or_default();
    let meta = (catalog.entries.first())
        .map(|entry| catalog.meta(entry))
        .unwrap_or_default();
    let movie = movie.item;
    let files: Vec<FileRow> = (files.iter())
        .filter(|media| is_video(media))
        .map(FileRow::from)
        .collect();
    let progress = movie_progress(&movie);
    let play = (!files.is_empty()).then(|| movie_play(&movie));
    let start_over = play.as_ref().filter(|p| p.resumes()).map(|p| Play {
        start: 0,
        label: "Start Over".to_owned(),
        ..p.clone()
    });
    let facts = movie_facts(&movie);
    let watched = is_watched(movie.watched);
    let left = progress.and(minutes_left(movie.progress, movie.duration.map(u64::from)));
    let lang = movie.lang.clone();
    let runtime = movie.duration.filter(|m| *m > 0);
    let title = Title::Movie(movie);
    MoviePage {
        title: TitleSummary::from(&title),
        overview: title.overview().map(str::to_owned),
        meta,
        rating: None,
        imdb: imdb(title.imdb_rating()),
        runtime,
        genres,
        genre_ids,
        watched,
        progress,
        left,
        play,
        start_over,
        files,
        facts,
        cast,
        lang,
    }
}

/// The facts of a movie's page: released, runtime, original title, country...
pub(super) fn movie_facts(movie: &Movie) -> Vec<Fact> {
    facts([
        ("Released", movie.airdate.map(text::day)),
        ("Digital release", movie.digitalairdate.map(text::day)),
        (
            "Runtime",
            movie.duration.map(|m| text::runtime(u64::from(m))),
        ),
        (
            "Original title",
            movie.original.clone().filter(|o| *o != movie.name),
        ),
        ("Country", movie.country.clone()),
        ("Language", movie.lang.clone()),
        ("IMDb", rating(movie.imdb_rating, movie.imdb_votes)),
        (
            "Trakt",
            rating(movie.trakt_rating, movie.trakt_votes.map(u64::from)),
        ),
    ])
}

/// The facts of a show's page: status, original title, language, ratings.
pub(super) fn show_facts(serie: &Serie) -> Vec<Fact> {
    facts([
        ("Status", serie.status.as_ref().and_then(status_label)),
        (
            "Original title",
            serie.original.clone().filter(|o| *o != serie.name),
        ),
        ("Language", serie.lang.clone()),
        ("IMDb", rating(serie.imdb_rating, serie.imdb_votes)),
        ("Trakt", rating(serie.trakt_rating, serie.trakt_votes)),
    ])
}

/// A show's page from its copy, its episodes (any order), its tags and what has a
/// file, at `now`.
pub fn show_page(
    serie: ItemWithRelations<Serie>,
    episodes: Vec<Episode>,
    tags: &[Tag],
    links: FileLinks,
    now: i64,
) -> ShowPage {
    let cast = cast_members(serie.relations.as_ref(), &[]);
    let entry = show_entry(serie, episodes, &links);
    let catalog = Catalog::new(CatalogKind::Shows, Vec::new(), tags, links, now);
    let entry = &entry;
    let (genre_ids, genres) = catalog.named_genres(entry);
    let regular: Vec<&Episode> = (entry.episodes.iter()).filter(|e| e.season > 0).collect();
    let next = next_episode(&regular).map(Episode::id);
    let mut seasons: Vec<Season> = Vec::new();
    for episode in &entry.episodes {
        let available = catalog.has_file(episode);
        let progress = episode_progress(episode);
        let upcoming = !aired(episode, now);
        let mut details = Vec::new();
        if let Some(airdate) = episode.airdate {
            details.push(text::day(airdate));
        }
        if let Some(duration) = episode.duration.filter(|d| *d > 0) {
            details.push(text::runtime(duration));
        }
        if let Some(left) = progress.and(episode_left(episode)) {
            details.push(left);
        }
        let name = (episode.name.clone())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| format!("Episode {}", episode.number));
        let row = EpisodeRow {
            name: format!("{}. {name}", episode.number),
            details: details.join(" · "),
            overview: (episode.overview.clone()).filter(|o| !o.trim().is_empty()),
            imdb: imdb(episode.imdb_rating.filter(|r| *r > 0.)),
            runtime: (episode.duration.filter(|m| *m > 0))
                .map(|m| u32::try_from(m).unwrap_or(u32::MAX)),
            watched: is_watched(episode.watched),
            progress,
            upcoming,
            available,
            next: next.as_deref() == Some(&episode.id()),
            play: available.then(|| episode_play(episode)),
            episode: EpisodeSummary::from(episode),
        };
        match seasons.last_mut() {
            Some(season) if season.number == episode.season => season.episodes.push(row),
            _ => seasons.push(Season {
                number: episode.season,
                name: season_name(episode.season),
                episodes: vec![row],
            }),
        }
    }
    let current_season = (next.as_ref())
        .and_then(|id| regular.iter().find(|e| &e.id() == id))
        .map(|e| e.season)
        .or_else(|| seasons.iter().map(|s| s.number).find(|n| *n > 0))
        .or_else(|| seasons.first().map(|s| s.number));
    let lang = match &entry.title {
        Title::Show(serie) => serie.lang.clone(),
        Title::Movie(movie) => movie.lang.clone(),
    };
    let facts = match &entry.title {
        Title::Show(serie) => show_facts(serie),
        Title::Movie(_) => Vec::new(),
    };
    ShowPage {
        title: TitleSummary::from(&entry.title),
        overview: entry.title.overview().map(str::to_owned),
        meta: catalog.meta(entry),
        rating: None,
        imdb: imdb(entry.title.imdb_rating()),
        genres,
        genre_ids,
        play: catalog.show_play(entry),
        current_season,
        seasons,
        facts,
        cast,
        lang,
    }
}

/// The ids of the people tagged on `files`, each once.
fn tagged_people(files: &[MediaItem]) -> Vec<String> {
    let mut ids: Vec<String> = (files.iter())
        .filter_map(|media| media.relations.as_ref()?.people.as_ref())
        .flatten()
        .map(|person| person.id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// A show with its episodes in order, specials last, and whether one has a file.
fn show_entry(
    serie: ItemWithRelations<Serie>,
    mut episodes: Vec<Episode>,
    links: &FileLinks,
) -> Entry {
    episodes.sort_by_key(episode_order);
    let available = (episodes.iter()).any(|e| links.has_episode(&e.serie, e.season, e.number));
    Entry {
        genres: tag_ids(serie.relations.as_ref()),
        people: person_ids(serie.relations.as_ref()),
        credits: credits(serie.relations.as_ref()),
        available,
        title: Title::Show(serie.item),
        episodes,
    }
}

impl Catalog {
    /// Every genre of an entry that has a name: their ids and their names.
    fn named_genres(&self, entry: &Entry) -> (Vec<String>, Vec<String>) {
        (entry.genres.iter())
            .filter_map(|id| Some((id.clone(), self.genres.get(id)?.clone())))
            .unzip()
    }
}

/// Episodes in order: by season and number, specials (season 0) last.
fn episode_order(episode: &Episode) -> (bool, u32, u32) {
    (episode.season == 0, episode.season, episode.number)
}

/// The episode to watch next among a show's regular episodes (in order): the one
/// started and not finished, else the first not watched after the last watched, else
/// the first. `None` once every one after the last watched is watched.
pub fn next_episode<'a>(regular: &[&'a Episode]) -> Option<&'a Episode> {
    if let Some(started) =
        (regular.iter()).find(|e| !is_watched(e.watched) && e.progress.unwrap_or(0) > 0)
    {
        return Some(started);
    }
    let last = (regular.iter().enumerate())
        .filter(|(_, e)| is_watched(e.watched))
        .max_by_key(|(_, e)| e.watched);
    match last {
        Some((at, _)) => (regular[at + 1..].iter())
            .find(|e| !is_watched(e.watched))
            .copied(),
        None => regular.first().copied(),
    }
}

/// The ids of a title's cast and crew, with or without their details.
fn person_ids(relations: Option<&crate::types::Relations>) -> Vec<String> {
    let Some(relations) = relations else {
        return Vec::new();
    };
    let detailed = (relations.people_details.iter().flatten()).map(|p| &p.person.id);
    let referenced = (relations.people.iter().flatten()).map(|p| &p.id);
    let mut ids: Vec<String> = detailed.chain(referenced).cloned().collect();
    ids.sort();
    ids.dedup();
    ids
}

/// A title's cast and crew by their rank in it, the unranked last in the order given.
pub(super) fn ranked_credits(relations: Option<&crate::types::Relations>) -> Vec<PersonWithRoles> {
    let mut credits = credits(relations);
    credits.sort_by_key(|credit| credit.rank.unwrap_or(u32::MAX));
    credits
}

/// A title's cast and crew with their roles, as its details give them.
fn credits(relations: Option<&crate::types::Relations>) -> Vec<PersonWithRoles> {
    relations
        .and_then(|r| r.people_details.clone())
        .unwrap_or_default()
}

/// The cast and crew the titles' details name, by id.
fn cast<'a>(
    relations: impl Iterator<Item = Option<&'a crate::types::Relations>>,
) -> HashMap<String, Person> {
    (relations.flatten())
        .flat_map(|r| r.people_details.iter().flatten())
        .map(|credit| (credit.person.id.clone(), credit.person.clone()))
        .collect()
}

fn tag_ids(relations: Option<&crate::types::Relations>) -> Vec<String> {
    (relations
        .and_then(|r| r.tags.as_ref())
        .into_iter()
        .flatten())
    .map(|tag| tag.id.clone())
    .collect()
}

/// Whether the user watched it all at `now`: a movie marked watched, a show whose aired
/// episodes are all watched.
fn finished(entry: &Entry, now: i64) -> bool {
    match &entry.title {
        Title::Movie(movie) => is_watched(movie.watched),
        Title::Show(_) => {
            let mut aired = (entry.episodes.iter())
                .filter(|e| e.season > 0 && aired(e, now))
                .peekable();
            aired.peek().is_some() && aired.all(|e| is_watched(e.watched))
        }
    }
}

/// What a grid sorts a title by in `order`, one key for every order (a combined grid
/// sorts like a library's): without a year or a rating last, ties by name without case
/// or accents ([`filter::fold`]).
fn sort_key(order: TitleSort, title: &Title) -> (bool, Reverse<i64>, Reverse<i64>, String) {
    let name = filter::fold(title.name());
    match order {
        TitleSort::Name => (false, Reverse(0), Reverse(0), name),
        TitleSort::Added => (false, Reverse(title.added() as i64), Reverse(0), name),
        TitleSort::Released => {
            let airdate = match title {
                Title::Movie(movie) => movie.airdate,
                Title::Show(_) => None,
            };
            let year = title.year().map(i64::from);
            (
                year.is_none(),
                Reverse(year.unwrap_or(0)),
                Reverse(airdate.unwrap_or(i64::MIN)),
                name,
            )
        }
        TitleSort::Rating => {
            let rating = title.imdb_rating().map(|r| (r * 100.) as i64);
            (
                rating.is_none(),
                Reverse(rating.unwrap_or(0)),
                Reverse(0),
                name,
            )
        }
    }
}

/// A `watched` date means watched; the server and older copies say 0 for not.
fn is_watched(watched: Option<i64>) -> bool {
    watched.is_some_and(|date| date > 0)
}

fn aired(episode: &Episode, now: i64) -> bool {
    episode.airdate.is_none_or(|airdate| airdate <= now)
}

/// How far into something of `duration` minutes `progress` milliseconds are, from 0
/// to 1: `None` when not started, or nearly done.
fn ratio(progress: Option<u64>, duration: Option<u64>) -> Option<f32> {
    let progress = progress.filter(|p| *p > 0)?;
    let ratio = match duration.filter(|d| *d > 0) {
        Some(duration) => (progress as f32 / (duration * MINUTE) as f32).min(1.),
        // Started, length unknown: a sliver.
        None => 0.02,
    };
    (ratio < NEARLY_DONE).then_some(ratio)
}

fn movie_progress(movie: &Movie) -> Option<f32> {
    if is_watched(movie.watched) {
        return None;
    }
    ratio(movie.progress, movie.duration.map(u64::from))
}

fn episode_progress(episode: &Episode) -> Option<f32> {
    if is_watched(episode.watched) {
        return None;
    }
    ratio(episode.progress, episode.duration)
}

/// "1h 12m left", "12 min left", when the length is known.
fn minutes_left(progress: Option<u64>, duration: Option<u64>) -> Option<String> {
    let total = duration.filter(|d| *d > 0)? * MINUTE;
    let left = total
        .saturating_sub(progress.unwrap_or(0))
        .div_ceil(MINUTE)
        .max(1);
    Some(match left {
        60.. => format!("{} left", text::runtime(left)),
        _ => format!("{left} min left"),
    })
}

fn movie_left(movie: &Movie) -> String {
    minutes_left(movie.progress, movie.duration.map(u64::from)).unwrap_or_else(|| "Resume".into())
}

fn episode_left(episode: &Episode) -> Option<String> {
    episode_progress(episode)?;
    minutes_left(episode.progress, episode.duration)
}

fn movie_play(movie: &Movie) -> Play {
    let start = match movie_progress(movie) {
        Some(_) => movie.progress.unwrap_or(0),
        None => 0,
    };
    Play {
        target: Playable::Movie(movie.id.clone()),
        start,
        label: resume_label(start),
    }
}

/// "Resume 12:05" (where it starts, `h:mm:ss` past an hour), or "Play" from the start.
fn resume_label(start: u64) -> String {
    match start {
        0 => "Play".to_owned(),
        start => format!("Resume {}", text::duration(start / 1000)),
    }
}

fn episode_play(episode: &Episode) -> Play {
    let start = match episode_progress(episode) {
        Some(_) => episode.progress.unwrap_or(0),
        None => 0,
    };
    let verb = if start > 0 { "Resume" } else { "Play" };
    Play {
        target: Playable::episode(episode),
        start,
        label: format!("{verb} {}", episode_label(episode)),
    }
}

/// "S2, E5".
pub fn episode_label(episode: &Episode) -> String {
    format!("S{}, E{}", episode.season, episode.number)
}

/// "Season 2", or "Specials" for season 0.
pub fn season_name(season: u32) -> String {
    match season {
        0 => "Specials".to_owned(),
        n => format!("Season {n}"),
    }
}

/// "3 seasons" for a show's regular seasons.
fn seasons_label(episodes: &[Episode]) -> Option<String> {
    let seasons: HashSet<u32> = (episodes.iter())
        .map(|e| e.season)
        .filter(|s| *s > 0)
        .collect();
    match seasons.len() {
        0 => None,
        1 => Some("1 season".to_owned()),
        n => Some(format!("{n} seasons")),
    }
}

/// "2019 · Drama, Crime · 2h 5m", what is known of it.
pub(super) fn meta_line(year: Option<u16>, genres: &[String], length: Option<String>) -> String {
    let mut parts = Vec::new();
    if let Some(year) = year {
        parts.push(year.to_string());
    }
    if !genres.is_empty() {
        parts.push(genres.join(", "));
    }
    parts.extend(length);
    parts.join(" · ")
}

/// "7.8".
pub(super) fn imdb(rating: Option<f32>) -> Option<String> {
    rating.map(|rating| format!("{rating:.1}"))
}

/// "7.8 (12,345 votes)".
fn rating(rating: Option<f32>, votes: Option<u64>) -> Option<String> {
    let rating = rating.filter(|r| *r > 0.)?;
    Some(match votes.filter(|v| *v > 0) {
        Some(votes) => format!("{rating:.1} ({} votes)", text::thousands(votes)),
        None => format!("{rating:.1}"),
    })
}

pub(super) fn status_label(status: &SerieStatus) -> Option<String> {
    Some(
        match status {
            SerieStatus::Returning => "Returning series",
            SerieStatus::InProduction => "In production",
            SerieStatus::PostProduction => "Post-production",
            SerieStatus::Planned => "Planned",
            SerieStatus::Rumored => "Rumored",
            SerieStatus::Ended => "Ended",
            SerieStatus::Released => "Released",
            SerieStatus::Canceled => "Canceled",
            SerieStatus::Pilot => "Pilot",
            SerieStatus::Other(other) => return Some(other.clone()),
            SerieStatus::Unknown => return None,
        }
        .to_owned(),
    )
}

/// What a library's billboard features: a title with a file and a backdrop.
fn featurable(entry: &Entry) -> bool {
    entry.available && entry.title.has_backdrop()
}

/// The entries of `first` and `second` in turn, each once, that `keep` keeps,
/// [`FEATURED_LIMIT`] at most. Each list comes with whether it is whole: `None` when
/// a list that is not ran out before the end (read more of it).
fn interleave_picks<'a>(
    (first, first_whole): (&[&'a Entry], bool),
    (second, second_whole): (&[&'a Entry], bool),
    keep: impl Fn(&Entry) -> bool,
) -> Option<Vec<&'a Entry>> {
    let mut seen = HashSet::new();
    let mut picks = Vec::new();
    let longest = first.len().max(second.len());
    for index in 0.. {
        if picks.len() >= FEATURED_LIMIT {
            break;
        }
        let more =
            (!first_whole && index >= first.len()) || (!second_whole && index >= second.len());
        if more {
            return None;
        }
        if index >= longest {
            break;
        }
        for entry in [first.get(index), second.get(index)].into_iter().flatten() {
            if picks.len() < FEATURED_LIMIT && seen.insert(entry.title.id()) && keep(entry) {
                picks.push(*entry);
            }
        }
    }
    Some(picks)
}

/// A library's home: the shelves that have titles, then its genres'.
fn assemble(mut shelves: Vec<Shelf>, genres: Vec<Shelf>, featured: Vec<Featured>) -> Home {
    shelves.extend(genres);
    shelves.retain(|shelf| !shelf.tiles.is_empty());
    Home { featured, shelves }
}

/// Files of a movie or an episode read at most: its versions.
const MAX_FILES: usize = 100;

/// What a catalog is read from: a write of one of these kinds in its library makes it
/// read again. Medias for what has a file; ratings for the user's.
pub(crate) const CATALOG_KINDS: [SyncKind; 6] = [
    SyncKind::Movies,
    SyncKind::Series,
    SyncKind::Episodes,
    SyncKind::Tags,
    SyncKind::Medias,
    SyncKind::Ratings,
];

/// The catalogs [`ServerCopy::catalog`] read (only it: homes and grids keep nothing), by library, each with the copy's count of writes of
/// [`CATALOG_KINDS`] in its library ([`Mirror::write_count`](crate::Mirror::write_count))
/// when it was read, and whether its library was unlocked (names read while locked are
/// still encrypted). A catalog is served while its library's count has not moved;
/// one whose read a write overtook is not kept.
#[derive(Default)]
pub(crate) struct CatalogCache {
    libraries: HashMap<String, KeptCatalog>,
}

struct KeptCatalog {
    written: u64,
    unlocked: bool,
    catalog: Catalog,
}

impl CatalogCache {
    /// The catalog kept for `library`, read at write count `written` while it was
    /// `unlocked` as it is now.
    pub(crate) fn get(&self, library: &str, written: u64, unlocked: bool) -> Option<Catalog> {
        (self.libraries.get(library))
            .filter(|kept| kept.written == written && kept.unlocked == unlocked)
            .map(|kept| kept.catalog.clone())
    }

    /// Keeps a catalog read from write count `before` to `after`: only when no write
    /// came in between (else it may be older than the copy).
    pub(crate) fn keep(
        &mut self,
        library: &str,
        (before, after): (u64, u64),
        unlocked: bool,
        catalog: &Catalog,
    ) {
        if before == after {
            let kept = KeptCatalog {
                written: before,
                unlocked,
                catalog: catalog.clone(),
            };
            self.libraries.insert(library.to_owned(), kept);
        }
    }

    /// Forgets a library's catalog (a library gone, or no longer of movies or shows).
    pub(crate) fn forget(&mut self, library: Option<&str>) {
        match library {
            Some(library) => {
                self.libraries.remove(library);
            }
            None => self.libraries.clear(),
        }
    }
}

impl ServerCopy {
    /// A movies or shows library's titles, from the copy, every one of them, its rules
    /// applied now: for what needs them all, a text search and its suggestions
    /// ([`Catalog::search`], [`Catalog::suggestions`]) and a person's credits. A home
    /// and a grid read only what they show: [`Self::home`], [`Self::titles`]. `None`
    /// for another kind of library.
    ///
    /// Kept per library until the copy writes one of its movies, series, episodes,
    /// tags, medias or ratings ([`CATALOG_KINDS`]: a sync, a live event, the user's
    /// change, [`Self::refresh_viewing`]) or it is unlocked: a call in between gives
    /// the same titles ([`Catalog::same_titles`]) at once, re-stamped with the current
    /// time ([`Catalog::with_now`]), so a screen can call it on every change it is
    /// told and every sort or filter.
    pub async fn catalog(&self, library: &str) -> Result<Option<Catalog>> {
        let kind = match self.mirror().library(library).await?.map(|l| l.kind) {
            Some(LibraryType::Movies) => CatalogKind::Movies,
            Some(LibraryType::Shows) => CatalogKind::Shows,
            _ => {
                self.catalogs().forget(Some(library));
                return Ok(None);
            }
        };
        let unlocked = self.mirror().text_key(library).is_some();
        let written = || self.mirror().write_count(library, &CATALOG_KINDS);
        let before = written();
        let now = now_ms();
        if let Some(kept) = self.catalogs().get(library, before, unlocked) {
            return Ok(Some(kept.with_now(now)));
        }
        let tags = self.tags(library).await?;
        let links = self.mirror().file_links(library).await?;
        let catalog = match kind {
            CatalogKind::Movies => Catalog::movies(self.movies(library).await?, &tags, links, now),
            CatalogKind::Shows => {
                let series = self.series(library).await?;
                let episodes = self.episodes(library, None).await?;
                Catalog::shows(series, episodes, &tags, links, now)
            }
        };
        let read = (before, written());
        self.catalogs().keep(library, read, unlocked, &catalog);
        Ok(Some(catalog))
    }

    /// A movie's page, from the copy. `None` when the copy does not have it. Its cast
    /// ends with the people tagged on its video files ([`movie_page`]).
    pub async fn movie_page(&self, library: &str, movie: &str) -> Result<Option<MoviePage>> {
        let Some(found) = self.movie(library, movie).await? else {
            return Ok(None);
        };
        let tags = self.tags(library).await?;
        let files = self
            .files(library, &Playable::Movie(movie.to_owned()))
            .await?;
        let mut tagged = Vec::new();
        for id in tagged_people(&files) {
            tagged.extend(self.person(library, &id).await?);
        }
        let rating = self
            .title_rating(library, &ElementType::Movie, movie)
            .await?;
        Ok(Some(MoviePage {
            rating,
            ..movie_page(found, &tags, files, &tagged, now_ms())
        }))
    }

    /// A show's page, from the copy. `None` when the copy does not have it.
    pub async fn show_page(&self, library: &str, serie: &str) -> Result<Option<ShowPage>> {
        let Some(found) = self.serie(library, serie).await? else {
            return Ok(None);
        };
        let tags = self.tags(library).await?;
        let episodes = self.episodes(library, Some(serie)).await?;
        let links = self.mirror().file_links(library).await?;
        let rating = self
            .title_rating(library, &ElementType::Serie, serie)
            .await?;
        Ok(Some(ShowPage {
            rating,
            ..show_page(found, episodes, &tags, links, now_ms())
        }))
    }

    /// The video files of a movie or an episode, by name, from the copy: the first
    /// one is what Play plays, the others are its versions. An episode's include a
    /// file of several episodes.
    pub async fn files(&self, library: &str, target: &Playable) -> Result<Vec<MediaItem>> {
        let mut query = MediaQuery {
            sort: RsSort::Name,
            order: SqlOrder::ASC,
            ..Default::default()
        };
        match target {
            Playable::Movie(movie) => query.movie = Some(movie.clone()),
            Playable::Episode {
                serie,
                season,
                number,
            } => query.series = vec![format!("{serie}|{season}|{number}")],
        }
        // Page by page: other files linked to it (subtitles, images) may sort first.
        let mut files = Vec::new();
        let mut offset = 0;
        loop {
            let page = self.medias(library, &query, offset, MAX_FILES).await?;
            let read = page.len();
            files.extend(page.into_iter().filter(is_video));
            if read < MAX_FILES || files.len() >= MAX_FILES {
                break;
            }
            offset += read;
        }
        files.truncate(MAX_FILES);
        Ok(files)
    }

    /// Marks a movie or an episode watched now, or not watched: in the copy at once,
    /// which tells it as a change of the library, then on the server when it can be
    /// reached (the copy's action queue, offline too).
    pub async fn set_watched(&self, library: &str, target: &Playable, watched: bool) -> Result<()> {
        match target {
            Playable::Movie(movie) => {
                (self.mirror())
                    .set_movie_watched(library, movie, watched)
                    .await
            }
            Playable::Episode { .. } => {
                let episode = self.target_episode(library, target).await?;
                (self.mirror())
                    .set_episode_watched(library, &episode, watched)
                    .await
            }
        }
    }

    /// Saves where the user stopped in a movie or an episode, in milliseconds: in the
    /// copy at once, then on the server when it can be reached (offline too).
    pub async fn save_progress(
        &self,
        library: &str,
        target: &Playable,
        progress: u64,
    ) -> Result<()> {
        match target {
            Playable::Movie(movie) => {
                (self.mirror())
                    .set_movie_progress(library, movie, progress)
                    .await
            }
            Playable::Episode { .. } => {
                let episode = self.target_episode(library, target).await?;
                (self.mirror())
                    .set_episode_progress(library, &episode, progress)
                    .await
            }
        }
    }

    /// Records where playback of a movie or an episode is, in milliseconds of a
    /// `duration`: watched once past [`WATCHED_AT`], else the resume position. Offline
    /// too: the server gets it when it can be reached.
    pub async fn record_playback(
        &self,
        library: &str,
        target: &Playable,
        position: u64,
        duration: u64,
    ) -> Result<()> {
        if super::player::is_watched_at(position, duration) {
            self.set_watched(library, target, true).await
        } else {
            self.save_progress(library, target, position).await
        }
    }

    /// Reads what the user watched in a movies, shows or books library again from the
    /// server (see [`Mirror::refresh_viewing`](crate::Mirror::refresh_viewing)). The copy
    /// already does it once per connection, after the library's catch-up, and live
    /// events bring what another device does since. Needs the server.
    pub async fn refresh_viewing(&self, library: &str) -> Result<()> {
        self.mirror().refresh_viewing(library).await
    }

    /// The episode `target` names, from the copy, or its series, season and number
    /// alone when the copy does not have it.
    async fn target_episode(&self, library: &str, target: &Playable) -> Result<Episode> {
        let Playable::Episode {
            serie,
            season,
            number,
        } = target
        else {
            return Ok(Episode::default());
        };
        let wanted = Episode {
            serie: serie.clone(),
            season: *season,
            number: *number,
            ..Default::default()
        };
        Ok(self.episode(library, &wanted.id()).await?.unwrap_or(wanted))
    }
}

mod combined;
#[allow(deprecated)]
pub use combined::{CatalogSource, CombinedCatalog};
pub use combined::{HOME_GENRE_SHELVES, HomeKind, RELEASE_WINDOW};
pub(crate) mod queries;
pub use queries::{CombinedHome, LibrarySource, TitlePage};

#[cfg(test)]
mod tests;
