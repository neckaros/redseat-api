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
    fn movies(self) -> bool {
        self != HomeKind::Shows
    }

    fn shows(self) -> bool {
        self != HomeKind::Movies
    }
}

/// The catalogs of several libraries of several servers, together.
#[derive(Debug, Clone, Default)]
pub struct CombinedCatalog {
    /// Each with its location set ([`Catalog::at`]), in the order given.
    catalogs: Vec<Catalog>,
    /// The latest time a catalog was read (Unix ms): what aired, what is recent.
    now: i64,
    /// Where the user is, in seconds east of UTC: the day of a "when" label.
    utc_offset: i32,
}

/// A title of one of the catalogs.
type Item<'a> = (&'a Catalog, &'a Entry);

impl CombinedCatalog {
    /// The catalogs of `sources`, in their order (it breaks the ties left), at the
    /// latest time one was read, in UTC.
    pub fn new(sources: Vec<CatalogSource>) -> CombinedCatalog {
        let catalogs: Vec<Catalog> = (sources.into_iter())
            .map(|source| source.catalog.at(source.server, source.library))
            .collect();
        let now = catalogs.iter().map(|c| c.now).max().unwrap_or(0);
        CombinedCatalog {
            catalogs,
            now,
            utc_offset: 0,
        }
    }

    /// The same, its "when" labels by the day of a user `seconds` east of UTC
    /// ([`text::when`]; with feature `local-time`, `filter::local_utc_offset`).
    pub fn with_utc_offset(mut self, seconds: i32) -> CombinedCatalog {
        self.utc_offset = seconds;
        self
    }

    /// The catalogs, each with its location.
    pub fn catalogs(&self) -> &[Catalog] {
        &self.catalogs
    }

    /// A home: featured titles, then the shelves that have titles (the TV app's
    /// `loadHome`, `loadMoviesPage`, `loadShowsPage`).
    pub fn home(&self, kind: HomeKind) -> Home {
        let recent_movies = self.by_added(CatalogKind::Movies, |_| true);
        let recent_shows = self.by_added(CatalogKind::Shows, |_| true);
        let unwatched = self.by_added(CatalogKind::Movies, |entry| !finished(entry, self.now));
        let rated = self.top_rated(kind);
        let poster = |kind, heading: &str, items: &[Item]| {
            // The lists are whole (the billboard picks from them): a shelf takes the first.
            let tiles =
                (items.iter().take(SHELF_LIMIT)).map(|(catalog, entry)| catalog.poster(entry));
            shelf(kind, heading, ShelfStyle::Poster, tiles.collect())
        };
        let landscape =
            |kind, heading: &str, tiles| shelf(kind, heading, ShelfStyle::Landscape, tiles);
        let (featured, mut shelves) = match kind {
            HomeKind::MoviesAndShows => (
                self.featured(&[&unwatched, &recent_shows, &recent_movies]),
                vec![
                    landscape(ShelfKind::UpNext, "Up Next", self.up_next(kind)),
                    landscape(ShelfKind::ComingNext, "Coming Next", self.coming_next(kind)),
                    poster(
                        ShelfKind::RecentlyAddedMovies,
                        "Recently Added Movies",
                        &recent_movies,
                    ),
                    landscape(ShelfKind::OnDeck, "On Deck", self.on_deck()),
                    poster(
                        ShelfKind::RecentlyAddedShows,
                        "Recently Added Shows",
                        &recent_shows,
                    ),
                    poster(ShelfKind::Unwatched, "Unwatched Movies", &unwatched),
                    poster(ShelfKind::TopRated, "Top Rated", &rated),
                ],
            ),
            HomeKind::Movies => (
                self.featured(&[&unwatched, &recent_movies]),
                vec![
                    landscape(
                        ShelfKind::ContinueWatching,
                        "Continue Watching",
                        self.continue_watching(),
                    ),
                    landscape(ShelfKind::ComingNext, "Coming Next", self.coming_next(kind)),
                    poster(ShelfKind::RecentlyAdded, "Recently Added", &recent_movies),
                    poster(ShelfKind::Unwatched, "Unwatched", &unwatched),
                    poster(ShelfKind::TopRated, "Top Rated", &rated),
                ],
            ),
            HomeKind::Shows => (
                self.featured(&[&recent_shows]),
                vec![
                    landscape(ShelfKind::UpNext, "Up Next", self.up_next(kind)),
                    landscape(ShelfKind::ComingNext, "Coming Next", self.coming_next(kind)),
                    landscape(ShelfKind::OnDeck, "On Deck", self.on_deck()),
                    poster(
                        ShelfKind::RecentlyAdded,
                        "Recently Added Shows",
                        &recent_shows,
                    ),
                    poster(ShelfKind::TopRated, "Top Rated", &rated),
                ],
            ),
        };
        let genres = match kind {
            HomeKind::MoviesAndShows => HOME_GENRE_SHELVES,
            HomeKind::Movies | HomeKind::Shows => GENRE_SHELVES,
        };
        shelves.extend(self.genre_shelves(kind, genres));
        shelves.retain(|shelf| !shelf.tiles.is_empty());
        Home { featured, shelves }
    }

    /// Every movie or show of every catalog matching `filter`, in `order`, as poster
    /// tiles: the All grid (the TV app's `loadAllTitles`). Sorted like
    /// [`Catalog::titles`]; full ties keep the sources' order.
    pub fn titles(&self, kind: TitleKind, order: TitleSort, filter: WatchedFilter) -> Vec<Tile> {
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
    fn items(&self, kind: CatalogKind) -> impl Iterator<Item = Item<'_>> {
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
    fn by_added(&self, kind: CatalogKind, keep: impl Fn(&Entry) -> bool) -> Vec<Item<'_>> {
        let mut items: Vec<Item> = self.items(kind).filter(|(_, e)| keep(e)).collect();
        items.sort_by_cached_key(|(_, e)| sort_key(TitleSort::Added, &e.title));
        items
    }

    /// The titles of the home's kinds with an IMDb rating, the best first, at most a
    /// shelf.
    fn top_rated(&self, kind: HomeKind) -> Vec<Item<'_>> {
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
    fn continue_watching(&self) -> Vec<Tile> {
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
            cards.extend((self.movies()).filter_map(|(catalog, entry, movie)| {
                let recency = self.resumed(movie).max(self.released(movie))?;
                Some((recency, movie_card(catalog, entry, movie)))
            }));
        }
        if kind.shows() {
            cards.extend((self.items(CatalogKind::Shows)).filter_map(|item| self.next_up(item)));
        }
        latest(cards)
    }

    /// A started show's next episode, once aired, with its recency.
    fn next_up(&self, (catalog, entry): Item) -> Option<(i64, Tile)> {
        let regular: Vec<&Episode> = (entry.episodes.iter()).filter(|e| e.season > 0).collect();
        let started =
            (regular.iter()).any(|e| is_watched(e.watched) || e.progress.unwrap_or(0) > 0);
        if !started {
            return None;
        }
        let next = next_episode(&regular).filter(|e| self.on_air(e))?;
        let last_watched = (regular.iter())
            .filter_map(|e| e.watched.filter(|at| *at > 0))
            .max();
        let latest_aired = (regular.iter())
            .filter(|e| !is_watched(e.watched) && self.on_air(e))
            .filter_map(|e| e.airdate)
            .max();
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
            cards.extend((self.movies()).filter_map(|(catalog, entry, movie)| {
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
            }));
        }
        if kind.shows() {
            cards.extend(
                (self.items(CatalogKind::Shows)).filter_map(|(catalog, entry)| {
                    let next = (entry.episodes.iter())
                        .filter(|e| e.airdate.is_some_and(|at| at >= self.now))
                        .min_by_key(|e| (e.airdate, e.season, e.number))?;
                    let at = next.airdate.unwrap_or(self.now);
                    let tile = Tile {
                        progress: None,
                        imdb: None,
                        when: Some(self.when(at)),
                        upcoming: true,
                        ..self.episode_card(catalog, entry, next)
                    };
                    Some((at, tile))
                }),
            );
        }
        cards.sort_by_cached_key(|(at, tile)| (*at, filter::fold(&tile.title.name)));
        (cards.into_iter())
            .take(SHELF_LIMIT)
            .map(|(_, tile)| tile)
            .collect()
    }

    /// On Deck: the first unwatched aired episode of every show, started or not, the
    /// last aired first.
    fn on_deck(&self) -> Vec<Tile> {
        let cards = (self.items(CatalogKind::Shows)).filter_map(|(catalog, entry)| {
            let first = (entry.episodes.iter())
                .filter(|e| e.season > 0 && !is_watched(e.watched) && self.on_air(e))
                .min_by_key(|e| (e.season, e.number))?;
            let at = first.airdate.unwrap_or(0);
            Some((at, self.episode_card(catalog, entry, first)))
        });
        latest(cards.collect())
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
    fn genre_shelves(&self, kind: HomeKind, count: usize) -> Vec<Shelf> {
        let mut items: Vec<Item> = Vec::new();
        if kind.movies() {
            items.extend(self.items(CatalogKind::Movies));
        }
        if kind.shows() {
            items.extend(self.items(CatalogKind::Shows));
        }
        // By name: titles, and how many titles each spelling has.
        let mut genres: HashMap<String, (usize, HashMap<&str, usize>)> = HashMap::new();
        for (catalog, entry) in &items {
            let mut seen = HashSet::new();
            for spelling in genre_names(catalog, entry) {
                let (titles, spellings) = genres.entry(genre_key(spelling)).or_default();
                if seen.insert(genre_key(spelling)) {
                    *titles += 1;
                }
                *spellings.entry(spelling).or_default() += 1;
            }
        }
        let mut genres: Vec<(String, usize, String)> = (genres.into_iter())
            .filter(|(_, (titles, _))| *titles >= GENRE_MIN)
            .map(|(key, (titles, spellings))| {
                // The spelling most titles have, ties the first in code point order.
                let heading = (spellings.into_iter())
                    .min_by_key(|(spelling, count)| (Reverse(*count), *spelling))
                    .map(|(spelling, _)| spelling.to_owned())
                    .unwrap_or_default();
                (key, titles, heading)
            })
            .collect();
        genres.sort_by(|a, b| (Reverse(a.1), &a.0).cmp(&(Reverse(b.1), &b.0)));
        (genres.into_iter())
            .take(count)
            .map(|(key, _, heading)| {
                let mut titles: Vec<&Item> = (items.iter())
                    .filter(|(catalog, entry)| {
                        genre_names(catalog, entry).any(|name| genre_key(name) == key)
                    })
                    .collect();
                titles.sort_by_cached_key(|(_, e)| sort_key(TitleSort::Added, &e.title));
                let tiles = (titles.into_iter())
                    .take(SHELF_LIMIT)
                    .map(|(catalog, entry)| catalog.poster(entry))
                    .collect();
                shelf(
                    ShelfKind::GenreName(key),
                    &heading,
                    ShelfStyle::Poster,
                    tiles,
                )
            })
            .collect()
    }

    /// The billboard: titles with a backdrop from each list in turn, each once.
    fn featured(&self, lists: &[&[Item]]) -> Vec<Featured> {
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
            .map(|(catalog, entry)| featured_title(catalog, entry))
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
fn featured_title(catalog: &Catalog, entry: &Entry) -> Featured {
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
fn latest(mut cards: Vec<(i64, Tile)>) -> Vec<Tile> {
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
fn genre_names<'a>(catalog: &'a Catalog, entry: &'a Entry) -> impl Iterator<Item = &'a str> {
    (entry.genres.iter())
        .filter_map(|id| catalog.genres.get(id))
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
}

/// What matches a genre across libraries: its name in lower case (accents kept).
fn genre_key(name: &str) -> String {
    name.trim().to_lowercase()
}

#[cfg(test)]
mod tests;
