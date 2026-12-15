//! The catalogs of several libraries of several servers together, as the TV app shows
//! them (`apps/tv/src/catalog/rows.ts`): its home of movies and shows, its Movies and
//! Shows pages, and the All grid.
//!
//! A [`CombinedCatalog`] holds [`CatalogSource`]s, each a library's [`Catalog`] with
//! the ids of its server and library; every tile and featured title it gives says
//! where its title lives ([`Location`]). It reads nothing: the app reads each catalog
//! ([`ServerCopy::catalog`](super::ServerCopy::catalog)) and builds it again when one
//! changes. A home is a [`HomeKind`]: more kinds (a dashboard of every library, books,
//! photos) can join without changing the others.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use crate::types::episode::Episode;
use crate::types::movie::Movie;

use super::{
    Catalog, CatalogKind, DAY, Entry, FEATURED_LIMIT, Featured, GENRE_MIN, GENRE_SHELVES, Home,
    RESUME_WINDOW, SHELF_LIMIT, Shelf, ShelfKind, ShelfStyle, Tile, Title, TitleKind, TitleSort,
    TitleSummary, WatchedFilter, episode_label, episode_play, episode_progress, filter, finished,
    imdb, is_watched, movie_left, movie_play, movie_progress, next_episode, sort_key, text,
};

/// An unwatched movie shows in Up Next for this long after its digital release (30
/// days).
pub const RELEASE_WINDOW: i64 = 30 * DAY;
/// Genres the combined home of movies and shows has a shelf for, at most (its Movies
/// and Shows pages have [`GENRE_SHELVES`]).
pub const HOME_GENRE_SHELVES: usize = 3;

/// A library of a server, with its catalog.
#[deprecated(
    since = "0.52.0",
    note = "a catalog holds every title: use `CombinedHome` with `LibrarySource`s"
)]
#[derive(Debug, Clone)]
pub struct CatalogSource {
    pub server: String,
    pub library: String,
    pub catalog: Catalog,
}

/// Which combined home: the TV app's home (movies and shows), its Movies page or its
/// Shows page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum HomeKind {
    MoviesAndShows,
    Movies,
    Shows,
}

impl HomeKind {
    pub const ALL: [HomeKind; 3] = [HomeKind::MoviesAndShows, HomeKind::Movies, HomeKind::Shows];

    pub(super) fn movies(self) -> bool {
        self != HomeKind::Shows
    }

    pub(super) fn shows(self) -> bool {
        self != HomeKind::Movies
    }

    /// How many genre shelves it has at most.
    pub(super) fn genre_shelves(self) -> usize {
        match self {
            HomeKind::MoviesAndShows => HOME_GENRE_SHELVES,
            HomeKind::Movies | HomeKind::Shows => GENRE_SHELVES,
        }
    }
}

/// The catalogs of several libraries of several servers, together.
#[deprecated(
    since = "0.52.0",
    note = "holds every title of every library: use `CombinedHome`, which reads a shelf's titles only"
)]
#[derive(Debug, Clone, Default)]
pub struct CombinedCatalog {
    inner: Combined,
}

#[allow(deprecated)]
impl CombinedCatalog {
    /// The catalogs of `sources`, in their order (it breaks the ties left), at the
    /// latest time one was read, in UTC.
    pub fn new(sources: Vec<CatalogSource>) -> CombinedCatalog {
        let catalogs: Vec<Catalog> = (sources.into_iter())
            .map(|source| source.catalog.at(source.server, source.library))
            .collect();
        let now = catalogs.iter().map(|c| c.now).max().unwrap_or(0);
        CombinedCatalog {
            inner: Combined::new(catalogs, now, 0),
        }
    }

    /// The same, its "when" labels by the day of a user `seconds` east of UTC
    /// ([`text::when`]; with feature `local-time`, `filter::local_utc_offset`).
    pub fn with_utc_offset(mut self, seconds: i32) -> CombinedCatalog {
        self.inner.utc_offset = seconds;
        self
    }

    /// The catalogs, each with its location.
    pub fn catalogs(&self) -> &[Catalog] {
        &self.inner.catalogs
    }

    /// A home: featured titles, then the shelves that have titles (the TV app's
    /// `loadHome`, `loadMoviesPage`, `loadShowsPage`).
    pub fn home(&self, kind: HomeKind) -> Home {
        self.inner.home(kind)
    }

    /// Every movie or show of every catalog matching `filter`, in `order`, as poster
    /// tiles: the All grid (the TV app's `loadAllTitles`). Sorted like
    /// [`Catalog::search`]; full ties keep the sources' order.
    pub fn titles(&self, kind: TitleKind, order: TitleSort, filter: WatchedFilter) -> Vec<Tile> {
        self.inner.titles(kind, order, filter)
    }
}

/// The catalogs of several libraries together, each with its location set
/// ([`Catalog::at`]): the rules of the combined homes and grid. [`CombinedCatalog`]
/// gives it whole catalogs; [`super::CombinedHome`] the few titles each shelf reads.
#[derive(Debug, Clone, Default)]
pub(super) struct Combined {
    /// In the order given.
    pub(super) catalogs: Vec<Catalog>,
    /// When the rules apply (Unix ms): what aired, what is recent.
    pub(super) now: i64,
    /// Where the user is, in seconds east of UTC: the day of a "when" label.
    pub(super) utc_offset: i32,
}

/// A title of one of the catalogs.
pub(super) type Item<'a> = (&'a Catalog, &'a Entry);

/// The shelves of a combined home, before they are put in its order (empty when its
/// kind has none).
#[derive(Debug, Default)]
pub(super) struct HomeShelves {
    pub(super) up_next: Vec<Tile>,
    pub(super) coming_next: Vec<Tile>,
    pub(super) on_deck: Vec<Tile>,
    pub(super) continue_watching: Vec<Tile>,
    pub(super) recent_movies: Vec<Tile>,
    pub(super) recent_shows: Vec<Tile>,
    pub(super) unwatched: Vec<Tile>,
    pub(super) rated: Vec<Tile>,
    pub(super) genres: Vec<Shelf>,
}

/// A genre across libraries: how many titles have it, and how many times each spelling
/// is listed.
#[derive(Debug, Default)]
pub(super) struct GenreCount {
    pub(super) titles: usize,
    pub(super) spellings: HashMap<String, usize>,
}

/// The home of `kind` from its shelves, in its order, the empty ones left out.
pub(super) fn assemble(kind: HomeKind, parts: HomeShelves, featured: Vec<Featured>) -> Home {
    let poster = |kind, heading: &str, tiles| shelf(kind, heading, ShelfStyle::Poster, tiles);
    let landscape = |kind, heading: &str, tiles| shelf(kind, heading, ShelfStyle::Landscape, tiles);
    let mut shelves = match kind {
        HomeKind::MoviesAndShows => vec![
            landscape(ShelfKind::UpNext, "Up Next", parts.up_next),
            landscape(ShelfKind::ComingNext, "Coming Next", parts.coming_next),
            poster(
                ShelfKind::RecentlyAddedMovies,
                "Recently Added Movies",
                parts.recent_movies,
            ),
            landscape(ShelfKind::OnDeck, "On Deck", parts.on_deck),
            poster(
                ShelfKind::RecentlyAddedShows,
                "Recently Added Shows",
                parts.recent_shows,
            ),
            poster(ShelfKind::Unwatched, "Unwatched Movies", parts.unwatched),
            poster(ShelfKind::TopRated, "Top Rated", parts.rated),
        ],
        HomeKind::Movies => vec![
            landscape(
                ShelfKind::ContinueWatching,
                "Continue Watching",
                parts.continue_watching,
            ),
            landscape(ShelfKind::ComingNext, "Coming Next", parts.coming_next),
            poster(
                ShelfKind::RecentlyAdded,
                "Recently Added",
                parts.recent_movies,
            ),
            poster(ShelfKind::Unwatched, "Unwatched", parts.unwatched),
            poster(ShelfKind::TopRated, "Top Rated", parts.rated),
        ],
        HomeKind::Shows => vec![
            landscape(ShelfKind::UpNext, "Up Next", parts.up_next),
            landscape(ShelfKind::ComingNext, "Coming Next", parts.coming_next),
            landscape(ShelfKind::OnDeck, "On Deck", parts.on_deck),
            poster(
                ShelfKind::RecentlyAdded,
                "Recently Added Shows",
                parts.recent_shows,
            ),
            poster(ShelfKind::TopRated, "Top Rated", parts.rated),
        ],
    };
    shelves.extend(parts.genres);
    shelves.retain(|shelf| !shelf.tiles.is_empty());
    Home { featured, shelves }
}

/// The posters of a shelf: the first titles of a list.
pub(super) fn posters(items: &[Item]) -> Vec<Tile> {
    (items.iter().take(SHELF_LIMIT))
        .map(|(catalog, entry)| catalog.poster(entry))
        .collect()
}

impl Combined {
    pub(super) fn new(catalogs: Vec<Catalog>, now: i64, utc_offset: i32) -> Combined {
        Combined {
            catalogs,
            now,
            utc_offset,
        }
    }

    /// A home: featured titles, then the shelves that have titles.
    pub(super) fn home(&self, kind: HomeKind) -> Home {
        let recent_movies = self.by_added(CatalogKind::Movies, |_| true);
        let recent_shows = self.by_added(CatalogKind::Shows, |_| true);
        let unwatched = self.by_added(CatalogKind::Movies, |entry| !finished(entry, self.now));
        let featured = match kind {
            HomeKind::MoviesAndShows => {
                self.featured_picks(&[&unwatched, &recent_shows, &recent_movies])
            }
            HomeKind::Movies => self.featured_picks(&[&unwatched, &recent_movies]),
            HomeKind::Shows => self.featured_picks(&[&recent_shows]),
        };
        let featured = (featured.into_iter())
            .map(|(catalog, entry)| featured_title(catalog, entry))
            .collect();
        let mut parts = HomeShelves {
            coming_next: self.coming_next(kind),
            rated: posters(&self.top_rated(kind)),
            genres: self.genre_shelves(kind),
            ..HomeShelves::default()
        };
        if kind.movies() {
            parts.recent_movies = posters(&recent_movies);
            parts.unwatched = posters(&unwatched);
        }
        if kind.shows() {
            parts.recent_shows = posters(&recent_shows);
            parts.on_deck = self.on_deck();
        }
        match kind {
            HomeKind::Movies => parts.continue_watching = self.continue_watching(),
            HomeKind::MoviesAndShows | HomeKind::Shows => parts.up_next = self.up_next(kind),
        }
        assemble(kind, parts, featured)
    }

    /// Every movie or show of every catalog matching `filter`, in `order`, as poster
    /// tiles.
    pub(super) fn titles(
        &self,
        kind: TitleKind,
        order: TitleSort,
        filter: WatchedFilter,
    ) -> Vec<Tile> {
        let kind = match kind {
            TitleKind::Movie => CatalogKind::Movies,
            TitleKind::Show => CatalogKind::Shows,
        };
        let mut items: Vec<Item> = (self.items(kind))
            .filter(|(_, entry)| match filter {
                WatchedFilter::All => true,
                WatchedFilter::Unwatched => !finished(entry, self.now),
                WatchedFilter::Watched => finished(entry, self.now),
            })
            .collect();
        items.sort_by_cached_key(|(_, entry)| sort_key(order, &entry.title));
        (items.into_iter())
            .map(|(catalog, entry)| catalog.poster(entry))
            .collect()
    }

    /// The titles of the catalogs of `kind`.
    pub(super) fn items(&self, kind: CatalogKind) -> impl Iterator<Item = Item<'_>> {
        (self.catalogs.iter())
            .filter(move |catalog| catalog.kind == kind)
            .flat_map(|catalog| catalog.entries.iter().map(move |entry| (catalog, entry)))
    }

    /// The movies of the movies catalogs.
    fn movies(&self) -> impl Iterator<Item = (&Catalog, &Entry, &Movie)> {
        self.items(CatalogKind::Movies)
            .filter_map(|(catalog, entry)| match &entry.title {
                Title::Movie(movie) => Some((catalog, entry, movie)),
                Title::Show(_) => None,
            })
    }

    /// The titles of `kind` that `keep` keeps, the last added first: all of them, so the
    /// billboard finds titles with a backdrop past a shelf's worth.
    pub(super) fn by_added(
        &self,
        kind: CatalogKind,
        keep: impl Fn(&Entry) -> bool,
    ) -> Vec<Item<'_>> {
        let mut items: Vec<Item> = self.items(kind).filter(|(_, e)| keep(e)).collect();
        items.sort_by_cached_key(|(_, e)| sort_key(TitleSort::Added, &e.title));
        items
    }

    /// The titles of the home's kinds with an IMDb rating, the best first, at most a
    /// shelf.
    pub(super) fn top_rated(&self, kind: HomeKind) -> Vec<Item<'_>> {
        let mut items: Vec<Item> = Vec::new();
        if kind.movies() {
            items.extend(self.items(CatalogKind::Movies));
        }
        if kind.shows() {
            items.extend(self.items(CatalogKind::Shows));
        }
        items.retain(|(_, entry)| entry.title.imdb_rating().is_some());
        items.sort_by_cached_key(|(_, e)| sort_key(TitleSort::Rating, &e.title));
        items.truncate(SHELF_LIMIT);
        items
    }

    /// When a movie was resumed lately: started, not watched nor nearly done, its
    /// position changed within [`RESUME_WINDOW`] (or when unknown, at its last change).
    fn resumed(&self, movie: &Movie) -> Option<i64> {
        movie_progress(movie)?;
        let at = movie.progress_modified.map(|at| at as i64);
        if at.is_some_and(|at| at < self.now - RESUME_WINDOW) {
            return None;
        }
        Some(at.unwrap_or(movie.modified as i64))
    }

    /// When an unwatched movie came out in digital, within [`RELEASE_WINDOW`].
    fn released(&self, movie: &Movie) -> Option<i64> {
        if is_watched(movie.watched) {
            return None;
        }
        (movie.digitalairdate).filter(|at| (self.now - RELEASE_WINDOW..=self.now).contains(at))
    }

    /// Continue Watching: movies resumed lately, the last resumed first.
    pub(super) fn continue_watching(&self) -> Vec<Tile> {
        let cards = (self.movies()).filter_map(|(catalog, entry, movie)| {
            Some((self.resumed(movie)?, movie_card(catalog, entry, movie)))
        });
        latest(cards.collect())
    }

    /// Up Next: what to watch now, the latest first: movies resumed lately, unwatched
    /// movies just released in digital (a movie both, once, at the later), and the next
    /// episode of every show started, once aired (by the later of when the show was
    /// last watched, when its latest unwatched episode aired and when the next one was
    /// resumed).
    fn up_next(&self, kind: HomeKind) -> Vec<Tile> {
        let mut cards = Vec::new();
        if kind.movies() {
            cards.extend(self.movie_up_next());
        }
        if kind.shows() {
            cards.extend((self.items(CatalogKind::Shows)).filter_map(|item| self.next_up(item)));
        }
        latest(cards)
    }

    /// The movies of Up Next, each with its recency.
    pub(super) fn movie_up_next(&self) -> Vec<(i64, Tile)> {
        (self.movies())
            .filter_map(|(catalog, entry, movie)| {
                let recency = self.resumed(movie).max(self.released(movie))?;
                Some((recency, movie_card(catalog, entry, movie)))
            })
            .collect()
    }

    /// A started show's next episode, once aired, with its recency.
    fn next_up(&self, (catalog, entry): Item) -> Option<(i64, Tile)> {
        let regular: Vec<&Episode> = (entry.episodes.iter()).filter(|e| e.season > 0).collect();
        let started =
            (regular.iter()).any(|e| is_watched(e.watched) || e.progress.unwrap_or(0) > 0);
        if !started {
            return None;
        }
        let next = next_episode(&regular)?;
        let last_watched = (regular.iter())
            .filter_map(|e| e.watched.filter(|at| *at > 0))
            .max();
        let latest_aired = (regular.iter())
            .filter(|e| !is_watched(e.watched) && self.on_air(e))
            .filter_map(|e| e.airdate)
            .max();
        self.next_up_card(catalog, entry, next, last_watched, latest_aired)
    }

    /// The card of a started show's next episode, once aired, with its recency: the
    /// later of when the show was last watched, when its latest unwatched episode aired
    /// and when the next one was resumed.
    pub(super) fn next_up_card(
        &self,
        catalog: &Catalog,
        entry: &Entry,
        next: &Episode,
        last_watched: Option<i64>,
        latest_aired: Option<i64>,
    ) -> Option<(i64, Tile)> {
        if !self.on_air(next) {
            return None;
        }
        let resumed = next.progress_modified.map(|at| at as i64);
        let recency = last_watched.max(latest_aired).max(resumed).unwrap_or(0);
        let tile = Tile {
            available: catalog.has_file(next),
            ..catalog.episode_tile(entry, next)
        };
        Some((recency, tile))
    }

    /// Coming Next: what comes out next, the soonest first: the next episode to air of
    /// every show (the first of several airing together) and unwatched movies waiting
    /// for their digital release, each saying when.
    fn coming_next(&self, kind: HomeKind) -> Vec<Tile> {
        let mut cards: Vec<(i64, Tile)> = Vec::new();
        if kind.movies() {
            cards.extend(self.movies_coming());
        }
        if kind.shows() {
            cards.extend(
                (self.items(CatalogKind::Shows)).filter_map(|(catalog, entry)| {
                    let next = (entry.episodes.iter())
                        .filter(|e| e.airdate.is_some_and(|at| at >= self.now))
                        .min_by_key(|e| (e.airdate, e.season, e.number))?;
                    Some(self.coming_episode(catalog, entry, next))
                }),
            );
        }
        soonest(cards)
    }

    /// The movies of Coming Next, each with its digital release.
    pub(super) fn movies_coming(&self) -> Vec<(i64, Tile)> {
        (self.movies())
            .filter_map(|(catalog, entry, movie)| {
                let unwatched = !is_watched(movie.watched);
                let at = (movie.digitalairdate).filter(|at| unwatched && *at > self.now)?;
                let tile = Tile {
                    subtitle: "Digital release".to_owned(),
                    progress: movie_progress(movie),
                    watched: false,
                    when: Some(self.when(at)),
                    upcoming: true,
                    ..catalog.poster(entry)
                };
                Some((at, tile))
            })
            .collect()
    }

    /// A show's next episode to air on Coming Next, with when it airs.
    pub(super) fn coming_episode(
        &self,
        catalog: &Catalog,
        entry: &Entry,
        next: &Episode,
    ) -> (i64, Tile) {
        let at = next.airdate.unwrap_or(self.now);
        let tile = Tile {
            progress: None,
            imdb: None,
            when: Some(self.when(at)),
            upcoming: true,
            ..self.episode_card(catalog, entry, next)
        };
        (at, tile)
    }

    /// On Deck: the first unwatched aired episode of every show, started or not, the
    /// last aired first.
    fn on_deck(&self) -> Vec<Tile> {
        let cards = (self.items(CatalogKind::Shows)).filter_map(|(catalog, entry)| {
            let first = (entry.episodes.iter())
                .filter(|e| e.season > 0 && !is_watched(e.watched) && self.on_air(e))
                .min_by_key(|e| (e.season, e.number))?;
            Some(self.on_deck_card(catalog, entry, first))
        });
        latest(cards.collect())
    }

    /// A show's first unwatched aired episode on On Deck, with when it aired.
    pub(super) fn on_deck_card(
        &self,
        catalog: &Catalog,
        entry: &Entry,
        first: &Episode,
    ) -> (i64, Tile) {
        let at = first.airdate.unwrap_or(0);
        (at, self.episode_card(catalog, entry, first))
    }

    /// A landscape card of an episode that opens its show: "S2, E5 · Pilot".
    fn episode_card(&self, catalog: &Catalog, entry: &Entry, episode: &Episode) -> Tile {
        let name = episode.name.as_deref().map(str::trim);
        let subtitle = match name.filter(|name| !name.is_empty()) {
            Some(name) => format!("{} · {name}", episode_label(episode)),
            None => episode_label(episode),
        };
        Tile {
            subtitle,
            progress: episode_progress(episode),
            imdb: imdb(episode.imdb_rating.filter(|r| *r > 0.)),
            available: catalog.has_file(episode),
            play: None,
            ..catalog.episode_tile(entry, episode)
        }
    }

    /// A shelf for each of the most used genres of the home's kinds, matched by name
    /// across libraries and servers.
    fn genre_shelves(&self, kind: HomeKind) -> Vec<Shelf> {
        let mut items: Vec<Item> = Vec::new();
        if kind.movies() {
            items.extend(self.items(CatalogKind::Movies));
        }
        if kind.shows() {
            items.extend(self.items(CatalogKind::Shows));
        }
        let mut genres: HashMap<String, GenreCount> = HashMap::new();
        for (catalog, entry) in &items {
            let mut seen = HashSet::new();
            for spelling in genre_names(catalog, entry) {
                let count = genres.entry(genre_key(spelling)).or_default();
                if seen.insert(genre_key(spelling)) {
                    count.titles += 1;
                }
                *count.spellings.entry(spelling.to_owned()).or_default() += 1;
            }
        }
        (chosen_genres(genres, kind.genre_shelves()).into_iter())
            .map(|(key, heading)| {
                let titles: Vec<Item> = (items.iter().copied())
                    .filter(|(catalog, entry)| {
                        genre_names(catalog, entry).any(|name| genre_key(name) == key)
                    })
                    .collect();
                genre_shelf(key, &heading, titles)
            })
            .collect()
    }

    /// The billboard: titles with a backdrop from each list in turn, each once.
    pub(super) fn featured_picks<'a>(&self, lists: &[&[Item<'a>]]) -> Vec<Item<'a>> {
        let lists: Vec<Vec<&Item>> = (lists.iter())
            .map(|list| {
                list.iter()
                    .filter(|(_, e)| e.title.has_backdrop())
                    .collect()
            })
            .collect();
        let longest = lists.iter().map(Vec::len).max().unwrap_or(0);
        let mut seen = HashSet::new();
        (0..longest)
            .flat_map(|index| lists.iter().filter_map(move |list| list.get(index)))
            .filter(|(catalog, entry)| seen.insert((&catalog.location, entry.title.id())))
            .take(FEATURED_LIMIT)
            .map(|item| **item)
            .collect()
    }

    /// An episode or a movie the user can watch: its air date is known and past.
    fn on_air(&self, episode: &Episode) -> bool {
        episode.airdate.is_some_and(|at| at <= self.now)
    }

    fn when(&self, at: i64) -> String {
        text::when(at, self.now, self.utc_offset)
    }
}

/// The genres a home has a shelf for: those of [`GENRE_MIN`] titles or more, the most
/// first, ties by name, `count` at most; each with its heading, the spelling most
/// titles have (ties the first in code point order).
pub(super) fn chosen_genres(
    genres: HashMap<String, GenreCount>,
    count: usize,
) -> Vec<(String, String)> {
    let mut genres: Vec<(String, usize, String)> = (genres.into_iter())
        .filter(|(_, genre)| genre.titles >= GENRE_MIN)
        .map(|(key, genre)| {
            let heading = (genre.spellings.into_iter())
                .min_by(|(a, a_count), (b, b_count)| {
                    (Reverse(*a_count), a).cmp(&(Reverse(*b_count), b))
                })
                .map(|(spelling, _)| spelling)
                .unwrap_or_default();
            (key, genre.titles, heading)
        })
        .collect();
    genres.sort_by(|a, b| (Reverse(a.1), &a.0).cmp(&(Reverse(b.1), &b.0)));
    (genres.into_iter())
        .take(count)
        .map(|(key, _, heading)| (key, heading))
        .collect()
}

/// A genre's shelf: its titles, the last added first.
pub(super) fn genre_shelf(key: String, heading: &str, mut titles: Vec<Item>) -> Shelf {
    titles.sort_by_cached_key(|(_, e)| sort_key(TitleSort::Added, &e.title));
    shelf(
        ShelfKind::GenreName(key),
        heading,
        ShelfStyle::Poster,
        posters(&titles),
    )
}

/// Cards by when they come out, the soonest first, ties by name, at most a shelf.
pub(super) fn soonest(mut cards: Vec<(i64, Tile)>) -> Vec<Tile> {
    cards.sort_by_cached_key(|(at, tile)| (*at, filter::fold(&tile.title.name)));
    (cards.into_iter())
        .take(SHELF_LIMIT)
        .map(|(_, tile)| tile)
        .collect()
}

/// A landscape card of a movie that plays at once (Continue Watching, Up Next): "12
/// min left", "Resume" when its length is unknown, "New release" when not started.
fn movie_card(catalog: &Catalog, entry: &Entry, movie: &Movie) -> Tile {
    let progress = movie_progress(movie);
    Tile {
        subtitle: match progress {
            Some(_) => movie_left(movie),
            None => "New release".to_owned(),
        },
        progress,
        watched: false,
        play: Some(movie_play(movie)),
        ..catalog.poster(entry)
    }
}

/// A featured title: a movie plays where it stopped, a show its next episode.
pub(super) fn featured_title(catalog: &Catalog, entry: &Entry) -> Featured {
    let (progress, play) = match &entry.title {
        Title::Movie(movie) => (movie_progress(movie), Some(movie_play(movie))),
        Title::Show(_) => {
            let regular: Vec<&Episode> = (entry.episodes.iter()).filter(|e| e.season > 0).collect();
            (None, next_episode(&regular).map(episode_play))
        }
    };
    Featured {
        title: TitleSummary::from(&entry.title),
        location: catalog.location.clone(),
        available: entry.available,
        overview: entry.title.overview().map(str::to_owned),
        meta: catalog.meta(entry),
        imdb: imdb(entry.title.imdb_rating()),
        progress,
        play,
    }
}

/// Cards by recency, the latest first, ties by name, at most a shelf.
pub(super) fn latest(mut cards: Vec<(i64, Tile)>) -> Vec<Tile> {
    cards.sort_by_cached_key(|(at, tile)| (Reverse(*at), filter::fold(&tile.title.name)));
    (cards.into_iter())
        .take(SHELF_LIMIT)
        .map(|(_, tile)| tile)
        .collect()
}

fn shelf(kind: ShelfKind, heading: &str, style: ShelfStyle, tiles: Vec<Tile>) -> Shelf {
    Shelf {
        kind,
        heading: heading.to_owned(),
        style,
        tiles,
    }
}

/// The names of a title's genres, trimmed, the unnamed left out.
pub(super) fn genre_names<'a>(
    catalog: &'a Catalog,
    entry: &'a Entry,
) -> impl Iterator<Item = &'a str> {
    (entry.genres.iter())
        .filter_map(|id| catalog.genres.get(id))
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
}

/// What matches a genre across libraries: its name in lower case (accents kept).
pub(super) fn genre_key(name: &str) -> String {
    name.trim().to_lowercase()
}

#[cfg(test)]
mod tests;
