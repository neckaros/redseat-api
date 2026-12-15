//! A movies or shows library's home and All grid from small queries of the copy
//! ([`crate::mirror::titles`]), instead of a [`Catalog`] of every title.
//!
//! Each shelf reads the few titles it can show: the first ones in its order, plus every
//! title tied with the last (the store's order is the shelf's first key; the shelf's
//! own ties, names without case or accents and the copy's order, are broken here), as
//! light rows. The rules are the catalog's: a small [`Catalog`] of each shelf's rows
//! goes through the same function a whole one does, so a shelf is the same either way.
//! Rules a query cannot apply exactly (a movie's 95 %) get a few rows more, and more
//! again while too few pass. The next episode of the shows started, the first unwatched
//! one and the next to air come one per show from the episodes' index; the genres are
//! counted by the store. Featured titles alone are read whole (their overview and
//! genres), with their shows' episodes. A grid sorts every title's light key (name,
//! dates, rating: [`crate::mirror::TitleKey`]) by the catalog's order, then reads the
//! rows of its page only.
//!
//! [`ServerCopy::home`] and [`ServerCopy::titles`] give a library's own home and grid
//! ([`Catalog::home`]'s rules); [`CombinedHome`] those of several libraries of several
//! servers ([`CombinedCatalog`](super::CombinedCatalog)'s rules). Nothing is kept between calls: a call reads
//! the copy as it is, so call again on each change.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::combined::{
    Combined, GenreCount, HomeShelves, Item, assemble as assemble_combined, chosen_genres,
    featured_title, genre_key, genre_shelf, latest, posters, soonest,
};
use super::{
    Catalog, CatalogKind, Entry, FEATURED_LIMIT, Featured, Home, HomeKind, Location,
    RELEASE_WINDOW, RESUME_WINDOW, SHELF_LIMIT, ShelfKind, Tile, Title, TitleKind, TitleSort,
    WatchedFilter, assemble, credits, featurable, interleave_picks, movie_progress, person_ids,
    show_entry, sort_key, tag_ids,
};
use crate::app::ServerCopy;
use crate::client::now_ms;
use crate::error::{Error, Result};
use crate::mirror::{
    EpisodeQuery, EpisodeRow, EpisodeSpan, FileLinks, NextUpRule, Ranked, TitleCondition,
    TitleOrder, TitleQuery, TitleRow, TitleTable,
};
use crate::types::ItemWithRelations;
use crate::types::episode::Episode;
use crate::types::library::LibraryType;
use crate::types::movie::Movie;
use crate::types::serie::Serie;

/// Rows a shelf reads past what it shows when its rule is checked after the query (a
/// movie's 95 %): a few fail it.
const SLACK: usize = 8;
/// Titles each list a billboard picks from reads at first.
const FEATURED_READ: usize = 32;

/// A library of a server, read through the copy of that server: what a combined home
/// reads.
#[derive(Clone)]
pub struct LibrarySource {
    /// The server's id, for the tiles' [`Location`].
    pub server: String,
    pub library: String,
    pub copy: ServerCopy,
}

/// A page of an All grid: its tiles, and how many titles the whole grid has.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TitlePage {
    pub tiles: Vec<Tile>,
    pub total: u64,
}

/// Where a title stands in the copy's order: its stored name without case (SQLite's
/// `NOCASE`: ASCII letters only), then its id. A catalog read whole lists its titles
/// so, and its shelves keep that order for their last ties.
type OrderKey = (Vec<u8>, String);

/// Entries read, each with its place in the copy's order.
type Entries = Vec<(OrderKey, Entry)>;

fn order_key(name: &str, id: &str) -> OrderKey {
    let name = name.bytes().map(|b| b.to_ascii_lowercase()).collect();
    (name, id.to_owned())
}

fn movie_of(row: TitleRow) -> Movie {
    Movie {
        id: row.id,
        name: row.name,
        year: row.year,
        airdate: row.airdate,
        digitalairdate: row.digitalairdate,
        duration: row.duration,
        imdb_rating: row.imdb_rating,
        modified: row.modified,
        added: row.added,
        watched: row.watched,
        progress: row.progress,
        progress_modified: row.progress_modified,
        posterv: row.posterv,
        backgroundv: row.backgroundv,
        cardv: row.cardv,
        ..Default::default()
    }
}

fn serie_of(row: TitleRow) -> Serie {
    Serie {
        id: row.id,
        name: row.name,
        year: row.year,
        imdb_rating: row.imdb_rating,
        modified: row.modified,
        added: row.added,
        posterv: row.posterv,
        backgroundv: row.backgroundv,
        cardv: row.cardv,
        ..Default::default()
    }
}

fn episode_of(row: &EpisodeRow) -> Episode {
    Episode {
        serie: row.serie.clone(),
        season: row.season,
        number: row.number,
        name: row.name.clone(),
        airdate: row.airdate,
        duration: row.duration,
        imdb_rating: row.imdb_rating,
        watched: row.watched,
        progress: row.progress,
        progress_modified: row.progress_modified,
        modified: row.modified,
        ..Default::default()
    }
}

/// What has a file among `episodes`: each one that has, as its own span.
fn links_of<'a>(episodes: impl IntoIterator<Item = &'a EpisodeRow>) -> FileLinks {
    let mut links = FileLinks::default();
    for episode in episodes.into_iter().filter(|e| e.available) {
        (links.episodes.entry(episode.serie.clone()).or_default()).push(EpisodeSpan {
            season: episode.season,
            first: episode.number,
            last: episode.number,
        });
    }
    links
}

fn watched_condition(filter: WatchedFilter, now: i64) -> Option<TitleCondition> {
    match filter {
        WatchedFilter::All => None,
        WatchedFilter::Unwatched => Some(TitleCondition::Unfinished { now }),
        WatchedFilter::Watched => Some(TitleCondition::Finished { now }),
    }
}

/// A movie started that Continue Watching keeps (with a file in a library's own home).
fn resumes(entry: &Entry) -> bool {
    matches!(&entry.title, Title::Movie(movie) if movie_progress(movie).is_some())
}

/// A movies or shows library, read through its copy at `now`.
struct Source<'a> {
    copy: &'a ServerCopy,
    library: &'a str,
    kind: CatalogKind,
    location: Location,
    now: i64,
    /// Its tags' names (decrypted), by id.
    genres: Arc<HashMap<String, String>>,
}

/// What a library is for a catalog: movies or shows; `None` for another kind.
async fn catalog_kind(copy: &ServerCopy, library: &str) -> Result<Option<CatalogKind>> {
    Ok(
        match copy.mirror().library(library).await?.map(|l| l.kind) {
            Some(LibraryType::Movies) => Some(CatalogKind::Movies),
            Some(LibraryType::Shows) => Some(CatalogKind::Shows),
            _ => None,
        },
    )
}

impl<'a> Source<'a> {
    async fn open(
        copy: &'a ServerCopy,
        library: &'a str,
        kind: CatalogKind,
        location: Location,
        now: i64,
    ) -> Result<Source<'a>> {
        let genres = (copy.tags(library).await?.into_iter())
            .map(|tag| (tag.id, tag.name))
            .collect();
        Ok(Source {
            copy,
            library,
            kind,
            location,
            now,
            genres: Arc::new(genres),
        })
    }

    fn table(&self) -> TitleTable {
        match self.kind {
            CatalogKind::Movies => TitleTable::Movies,
            CatalogKind::Shows => TitleTable::Series,
        }
    }

    fn query(&self, order: TitleOrder) -> TitleQuery {
        TitleQuery::new(self.table(), order)
    }

    /// The rows of a query, their names decrypted, each with its place in the copy's
    /// order.
    async fn rows(&self, query: TitleQuery) -> Result<(Vec<(OrderKey, TitleRow)>, bool)> {
        let Ranked { rows, complete } = self.copy.mirror().title_rows(self.library, query).await?;
        let keys: Vec<OrderKey> = rows.iter().map(|r| order_key(&r.name, &r.id)).collect();
        let rows = self.copy.reveal(self.library, rows);
        Ok((keys.into_iter().zip(rows).collect(), complete))
    }

    /// A row as a catalog's entry (no genres or episodes: a tile needs none).
    fn entry(&self, row: TitleRow) -> Entry {
        let available = row.available;
        let title = match self.kind {
            CatalogKind::Movies => Title::Movie(movie_of(row)),
            CatalogKind::Shows => Title::Show(serie_of(row)),
        };
        Entry {
            title,
            genres: Vec::new(),
            people: Vec::new(),
            credits: Vec::new(),
            available,
            episodes: Vec::new(),
        }
    }

    /// A catalog of these entries, in the copy's order, each once.
    fn catalog(&self, mut entries: Vec<(OrderKey, Entry)>, links: FileLinks) -> Catalog {
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries.dedup_by(|a, b| a.0 == b.0);
        Catalog {
            kind: self.kind,
            location: self.location.clone(),
            entries: Arc::new(entries.into_iter().map(|(_, entry)| entry).collect()),
            genres: Arc::clone(&self.genres),
            people: Arc::default(),
            links: Arc::new(links),
            now: self.now,
        }
    }

    /// The titles of a query as entries, each with its place in the copy's order, and
    /// whether they are all it matches.
    async fn entries(&self, query: TitleQuery) -> Result<(Entries, bool)> {
        let (rows, complete) = self.rows(query).await?;
        let entries = (rows.into_iter())
            .map(|(key, row)| (key, self.entry(row)))
            .collect();
        Ok((entries, complete))
    }

    /// The titles of a query as a catalog, and whether they are all it matches.
    async fn read(&self, query: TitleQuery) -> Result<(Catalog, bool)> {
        let (entries, complete) = self.entries(query).await?;
        Ok((self.catalog(entries, FileLinks::default()), complete))
    }

    /// The first `count` titles of a query, in its order, read as a catalog.
    async fn first(&self, query: TitleQuery, count: usize) -> Result<Catalog> {
        Ok(self.read(query.limit(count)).await?.0)
    }

    /// Titles of a query until `count` of them pass `keep` (or none is left).
    async fn until(
        &self,
        query: TitleQuery,
        count: usize,
        keep: impl Fn(&Entry) -> bool,
    ) -> Result<Entries> {
        let mut limit = count + SLACK;
        loop {
            let (entries, complete) = self.entries(query.clone().limit(limit)).await?;
            if complete || entries.iter().filter(|(_, e)| keep(e)).count() >= count {
                return Ok(entries);
            }
            limit *= 4;
        }
    }

    /// Continue Watching's movies: started lately (the rest of its rule is the shelf's).
    fn resumed_query(&self) -> TitleQuery {
        let since = self.now - RESUME_WINDOW;
        self.query(TitleOrder::Resumed)
            .with(TitleCondition::Resumed { since })
    }

    /// Movies or series by id, whole, as the entries of a catalog with what has a file:
    /// their genres, cast and overview for a featured title; a show with its episodes.
    async fn whole(&self, picks: &[(String, bool)]) -> Result<Catalog> {
        let ids: Vec<String> = picks.iter().map(|(id, _)| id.clone()).collect();
        let available: HashMap<&str, bool> =
            (picks.iter()).map(|(id, a)| (id.as_str(), *a)).collect();
        let mirror = self.copy.mirror();
        let (entries, links) = match self.kind {
            CatalogKind::Movies => {
                let movies: Vec<ItemWithRelations<Movie>> = mirror
                    .titles_by_id(self.library, TitleTable::Movies, ids)
                    .await?;
                let movies = self.copy.reveal(self.library, movies);
                let entries = (movies.into_iter())
                    .map(|movie| {
                        let key = order_key(&movie.item.name, &movie.item.id);
                        let entry = Entry {
                            genres: tag_ids(movie.relations.as_ref()),
                            people: person_ids(movie.relations.as_ref()),
                            credits: credits(movie.relations.as_ref()),
                            available: available.get(movie.item.id.as_str()) == Some(&true),
                            title: Title::Movie(movie.item),
                            episodes: Vec::new(),
                        };
                        (key, entry)
                    })
                    .collect();
                (entries, FileLinks::default())
            }
            CatalogKind::Shows => {
                let series: Vec<ItemWithRelations<Serie>> = mirror
                    .titles_by_id(self.library, TitleTable::Series, ids.clone())
                    .await?;
                let series = self.copy.reveal(self.library, series);
                let rows = mirror
                    .episode_rows(self.library, EpisodeQuery::Of(ids))
                    .await?;
                let links = links_of(&rows.rows);
                let mut episodes: HashMap<&str, Vec<Episode>> = HashMap::new();
                for row in &rows.rows {
                    (episodes.entry(row.serie.as_str()).or_default()).push(episode_of(row));
                }
                let entries = (series.into_iter())
                    .map(|serie| {
                        let key = order_key(&serie.item.name, &serie.item.id);
                        let own = episodes.remove(serie.item.id.as_str()).unwrap_or_default();
                        (key, show_entry(serie, own, &links))
                    })
                    .collect();
                (entries, links)
            }
        };
        Ok(self.catalog(entries, links))
    }

    /// The genre shelves of a library's own home.
    async fn genre_shelves(&self) -> Result<Vec<super::Shelf>> {
        let counts = (self.copy.mirror())
            .tag_counts(self.library, self.table())
            .await?;
        let counts = (counts.into_values()).map(|c| (c.tag, usize::try_from(c.uses).unwrap_or(0)));
        let chosen = self
            .catalog(Vec::new(), FileLinks::default())
            .chosen_genres(counts);
        let mut shelves = Vec::new();
        for id in chosen {
            let query =
                (self.query(TitleOrder::Added)).with(TitleCondition::Tagged(vec![id.clone()]));
            let catalog = self.first(query, SHELF_LIMIT).await?;
            shelves.push(catalog.genre_shelf(id, &catalog.by_added(|_| true)));
        }
        Ok(shelves)
    }

    /// A library's own home ([`Catalog::home`]'s rules).
    async fn home(&self) -> Result<Home> {
        match self.kind {
            CatalogKind::Movies => self.movies_home().await,
            CatalogKind::Shows => self.shows_home().await,
        }
    }

    async fn movies_home(&self) -> Result<Home> {
        let resumed = self.resumed_query().with(TitleCondition::Available);
        let resumed = self.until(resumed, SHELF_LIMIT, resumes).await?;
        let continuing = self.catalog(resumed, FileLinks::default());
        let recent = self
            .first(self.query(TitleOrder::Added), SHELF_LIMIT)
            .await?;
        let unwatched_query =
            (self.query(TitleOrder::Added)).with(TitleCondition::Unfinished { now: self.now });
        let unwatched = self.first(unwatched_query.clone(), SHELF_LIMIT).await?;
        let rated_query = self.query(TitleOrder::Rating).with(TitleCondition::Rated);
        let rated = self.first(rated_query, SHELF_LIMIT).await?;
        let shelves = vec![
            continuing.continue_watching(),
            recent.posters(ShelfKind::RecentlyAdded, &recent.by_added(|_| true)),
            unwatched.posters(
                ShelfKind::Unwatched,
                &unwatched.by_added(|entry| !unwatched.finished(entry)),
            ),
            rated.posters(ShelfKind::TopRated, &rated.top_rated()),
        ];

        // Featured: unwatched and recent ones in turn, read until six are found.
        let mut limit = FEATURED_READ;
        let picks = loop {
            let (unwatched, unwatched_all) =
                self.read(unwatched_query.clone().limit(limit)).await?;
            let (recent, recent_all) = self
                .read(self.query(TitleOrder::Added).limit(limit))
                .await?;
            let first = unwatched.by_added(|entry| !unwatched.finished(entry));
            let second = recent.by_added(|_| true);
            let picks =
                interleave_picks((&first, unwatched_all), (&second, recent_all), featurable);
            if let Some(picks) = picks {
                break (picks.iter())
                    .map(|e| (e.title.id().to_owned(), e.available))
                    .collect::<Vec<_>>();
            }
            limit *= 4;
        };
        let featured = self
            .featured(&picks, |catalog, entry| catalog.featured_movie(entry))
            .await?;
        Ok(assemble(shelves, self.genre_shelves().await?, featured))
    }

    async fn shows_home(&self) -> Result<Home> {
        let mirror = self.copy.mirror();
        let next = (mirror.next_up(
            self.library,
            self.now,
            NextUpRule::AiredWithFile,
            SHELF_LIMIT,
        ))
        .await?
        .rows;
        let (shows, episodes) = self.shows_of(next.iter().map(|n| &n.episode)).await?;
        let last: HashMap<&str, i64> = (next.iter())
            .map(|n| (n.episode.serie.as_str(), n.last_watched.unwrap_or(0)))
            .collect();
        let started: Vec<(&Entry, &Episode, i64)> = (shows.entries.iter())
            .filter_map(|entry| {
                let id = entry.title.id();
                Some((entry, episodes.get(id)?, *last.get(id)?))
            })
            .collect();
        let up_next = shows.up_next(started);

        let recent = self
            .first(self.query(TitleOrder::Added), SHELF_LIMIT)
            .await?;
        let rated_query = self.query(TitleOrder::Rating).with(TitleCondition::Rated);
        let rated = self.first(rated_query, SHELF_LIMIT).await?;
        let shelves = vec![
            up_next,
            recent.posters(ShelfKind::RecentlyAdded, &recent.by_added(|_| true)),
            rated.posters(ShelfKind::TopRated, &rated.top_rated()),
        ];

        let featurable_query = (self.query(TitleOrder::Added))
            .with(TitleCondition::Available)
            .with(TitleCondition::Backdrop);
        let candidates = self.first(featurable_query, FEATURED_LIMIT).await?;
        let picks: Vec<(String, bool)> = (candidates.by_added(|_| true).into_iter())
            .filter(|entry| featurable(entry))
            .take(FEATURED_LIMIT)
            .map(|e| (e.title.id().to_owned(), e.available))
            .collect();
        let featured = self
            .featured(&picks, |catalog, entry| Some(catalog.featured_show(entry)))
            .await?;
        Ok(assemble(shelves, self.genre_shelves().await?, featured))
    }

    /// The featured titles of `picks` (id, has a file), in their order, read whole.
    async fn featured(
        &self,
        picks: &[(String, bool)],
        feature: impl Fn(&Catalog, &Entry) -> Option<Featured>,
    ) -> Result<Vec<Featured>> {
        if picks.is_empty() {
            return Ok(Vec::new());
        }
        let whole = self.whole(picks).await?;
        Ok((picks.iter())
            .filter_map(|(id, _)| {
                let entry = whole.entries.iter().find(|e| e.title.id() == id)?;
                feature(&whole, entry)
            })
            .collect())
    }

    /// The shows of `episodes` as a catalog with what has a file among them, and each
    /// show's episode.
    async fn shows_of<'r>(
        &self,
        episodes: impl Iterator<Item = &'r EpisodeRow> + Clone,
    ) -> Result<(Catalog, HashMap<String, Episode>)> {
        let ids: Vec<String> = episodes.clone().map(|e| e.serie.clone()).collect();
        if ids.is_empty() {
            return Ok((
                self.catalog(Vec::new(), FileLinks::default()),
                HashMap::new(),
            ));
        }
        let (rows, _) = self
            .rows(self.query(TitleOrder::Name).with(TitleCondition::Ids(ids)))
            .await?;
        let entries = (rows.into_iter())
            .map(|(key, row)| (key, self.entry(row)))
            .collect();
        let links = links_of(episodes.clone());
        let by_show = episodes.map(|e| (e.serie.clone(), episode_of(e))).collect();
        Ok((self.catalog(entries, links), by_show))
    }

    /// Every title matching `filter`, by its grid key (light: its rows are read for a
    /// page, [`Self::page`]).
    async fn grid(
        &self,
        order: TitleSort,
        filter: WatchedFilter,
    ) -> Result<Vec<(GridKey, String)>> {
        let conditions = watched_condition(filter, self.now).into_iter().collect();
        let keys = (self.copy.mirror())
            .title_keys(self.library, self.table(), conditions)
            .await?;
        let places: Vec<OrderKey> = keys.iter().map(|k| order_key(&k.name, &k.id)).collect();
        let keys = self.copy.reveal(self.library, keys);
        Ok((keys.into_iter().zip(places))
            .map(|(key, place)| {
                let title = match self.kind {
                    CatalogKind::Movies => Title::Movie(Movie {
                        name: key.name,
                        added: key.added,
                        year: key.year,
                        airdate: key.airdate,
                        imdb_rating: key.imdb_rating,
                        ..Default::default()
                    }),
                    CatalogKind::Shows => Title::Show(Serie {
                        name: key.name,
                        added: key.added,
                        year: key.year,
                        imdb_rating: key.imdb_rating,
                        ..Default::default()
                    }),
                };
                ((sort_key(order, &title), place), key.id)
            })
            .collect())
    }

    /// The poster tiles of titles `ids`, in that order.
    async fn page(&self, ids: Vec<String>) -> Result<Vec<Tile>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let query = self
            .query(TitleOrder::Name)
            .with(TitleCondition::Ids(ids.clone()));
        let (rows, _) = self.rows(query).await?;
        let mut rows: HashMap<String, TitleRow> = (rows.into_iter())
            .map(|(_, row)| (row.id.clone(), row))
            .collect();
        let catalog = self.catalog(Vec::new(), FileLinks::default());
        Ok((ids.iter())
            .filter_map(|id| rows.remove(id))
            .map(|row| catalog.poster(&self.entry(row)))
            .collect())
    }
}

/// What a grid sorts a title by: the catalog's key, then the copy's order.
type GridKey = (
    (bool, std::cmp::Reverse<i64>, std::cmp::Reverse<i64>, String),
    OrderKey,
);

/// The tiles of `range` of a grid of several sources (`keys`: each title's key and
/// source), sorted: full ties keep the sources' order.
async fn grid_page(
    sources: &[Source<'_>],
    mut keys: Vec<((GridKey, usize), String)>,
    range: std::ops::Range<usize>,
) -> Result<TitlePage> {
    keys.sort_by(|a, b| {
        let ((key_a, source_a), _) = a;
        let ((key_b, source_b), _) = b;
        (&key_a.0, source_a, &key_a.1).cmp(&(&key_b.0, source_b, &key_b.1))
    });
    let total = keys.len() as u64;
    let page: Vec<(usize, String)> = (keys.into_iter())
        .skip(range.start)
        .take(range.end.saturating_sub(range.start))
        .map(|((_, source), id)| (source, id))
        .collect();
    // Each source's titles of the page, read together, then in the page's order.
    let mut tiles: Vec<Option<Tile>> = vec![None; page.len()];
    for (index, source) in sources.iter().enumerate() {
        let (places, ids): (Vec<usize>, Vec<String>) = (page.iter().enumerate())
            .filter(|(_, (from, _))| *from == index)
            .map(|(place, (_, id))| (place, id.clone()))
            .unzip();
        let read = source.page(ids).await?;
        for (place, tile) in places.into_iter().zip(read) {
            tiles[place] = Some(tile);
        }
    }
    Ok(TitlePage {
        tiles: tiles.into_iter().flatten().collect(),
        total,
    })
}

impl ServerCopy {
    /// A movies or shows library's home, from the copy: featured titles, then the
    /// shelves that have titles, by the rules of a library's own home (see
    /// [`Catalog`]: a file is needed for Continue Watching, Up Next and featured; up to
    /// 4 genres). Each shelf reads only the titles it can show (see the module). `None`
    /// for another kind of library. Its tiles' [`Location`] is empty.
    pub async fn home(&self, library: &str) -> Result<Option<Home>> {
        self.home_at(library, now_ms()).await
    }

    /// [`Self::home`] with its rules applied at `now` (Unix ms).
    pub async fn home_at(&self, library: &str, now: i64) -> Result<Option<Home>> {
        let Some(kind) = catalog_kind(self, library).await? else {
            return Ok(None);
        };
        if !self.mirror().has_title_queries(library).await? {
            return Ok(self
                .catalog(library)
                .await?
                .map(|c| c.with_now(now).home_rules()));
        }
        let source = Source::open(self, library, kind, Location::default(), now).await?;
        Ok(Some(source.home().await?))
    }

    /// Every title of a movies or shows library matching `filter`, in `order`, as
    /// poster tiles, from the copy: its All grid. The copy filters and sorts light rows
    /// (no whole title is read); ties are broken like [`Catalog::search`]. `None` for
    /// another kind of library.
    pub async fn titles(
        &self,
        library: &str,
        order: TitleSort,
        filter: WatchedFilter,
    ) -> Result<Option<Vec<Tile>>> {
        let page = self
            .titles_page(library, order, filter, 0, u64::MAX)
            .await?;
        Ok(page.map(|page| page.tiles))
    }

    /// The tiles `offset` to `offset + limit` of [`Self::titles`], with how many there
    /// are: a grid that draws its tiles page by page keeps only those.
    pub async fn titles_page(
        &self,
        library: &str,
        order: TitleSort,
        filter: WatchedFilter,
        offset: u64,
        limit: u64,
    ) -> Result<Option<TitlePage>> {
        self.titles_page_at(library, order, filter, offset, limit, now_ms())
            .await
    }

    /// [`Self::titles_page`] with its rules applied at `now` (Unix ms): what aired.
    pub async fn titles_page_at(
        &self,
        library: &str,
        order: TitleSort,
        filter: WatchedFilter,
        offset: u64,
        limit: u64,
        now: i64,
    ) -> Result<Option<TitlePage>> {
        let Some(kind) = catalog_kind(self, library).await? else {
            return Ok(None);
        };
        let range = page_range(offset, limit);
        if !self.mirror().has_title_queries(library).await? {
            let Some(catalog) = self.catalog(library).await? else {
                return Ok(None);
            };
            let tiles = catalog
                .with_now(now)
                .search(order, filter, &Default::default());
            return Ok(Some(slice(tiles, range)));
        }
        let source = Source::open(self, library, kind, Location::default(), now).await?;
        let keys = source.grid(order, filter).await?;
        let keys = keys.into_iter().map(|(key, id)| ((key, 0), id)).collect();
        Ok(Some(grid_page(&[source], keys, range).await?))
    }
}

/// The kind of library holding titles of `kind`.
fn catalog_of(kind: TitleKind) -> CatalogKind {
    match kind {
        TitleKind::Movie => CatalogKind::Movies,
        TitleKind::Show => CatalogKind::Shows,
    }
}

fn page_range(offset: u64, limit: u64) -> std::ops::Range<usize> {
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    let end = start.saturating_add(usize::try_from(limit).unwrap_or(usize::MAX));
    start..end
}

fn slice(tiles: Vec<Tile>, range: std::ops::Range<usize>) -> TitlePage {
    let total = tiles.len() as u64;
    let tiles = (tiles.into_iter())
        .skip(range.start)
        .take(range.end.saturating_sub(range.start))
        .collect();
    TitlePage { tiles, total }
}

/// The movies and shows libraries of several servers together, as the TV app shows
/// them: its home, its Movies and Shows pages ([`HomeKind`]) and the All grid, by the
/// rules [`CombinedCatalog`](super::CombinedCatalog) has, read with small queries of each library's copy (see
/// the module). Each tile and featured title says where its title lives
/// ([`Location`]). Sources of another kind of library are left out; ties left by every
/// rule keep the sources' order. A library that cannot be read (its copy's store fails
/// on it) is left out too: the others still show. Only when every library fails is the
/// read an error.
#[derive(Clone)]
pub struct CombinedHome {
    sources: Vec<LibrarySource>,
    utc_offset: i32,
    now: Option<i64>,
}

impl CombinedHome {
    /// The libraries of `sources`, in their order, in UTC, their rules applied when
    /// read.
    pub fn new(sources: Vec<LibrarySource>) -> CombinedHome {
        CombinedHome {
            sources,
            utc_offset: 0,
            now: None,
        }
    }

    /// The same, its "when" labels by the day of a user `seconds` east of UTC
    /// ([`super::text::when`]; with feature `local-time`, `filter::local_utc_offset`).
    pub fn with_utc_offset(mut self, seconds: i32) -> CombinedHome {
        self.utc_offset = seconds;
        self
    }

    /// The same, its rules applied at `now` (Unix ms) instead of when read.
    pub fn with_now(mut self, now: i64) -> CombinedHome {
        self.now = Some(now);
        self
    }

    /// The sources of movies and shows libraries, opened; `None` when a copy's store
    /// has no title queries (then every catalog is read whole).
    async fn open(&self, now: i64) -> Result<Option<Vec<Source<'_>>>> {
        let mut sources = Vec::new();
        for source in &self.sources {
            let Some(kind) = catalog_kind(&source.copy, &source.library).await? else {
                continue;
            };
            if !source
                .copy
                .mirror()
                .has_title_queries(&source.library)
                .await?
            {
                return Ok(None);
            }
            let location = Location {
                server: source.server.clone(),
                library: source.library.clone(),
            };
            sources.push(Source::open(&source.copy, &source.library, kind, location, now).await?);
        }
        Ok(Some(sources))
    }

    /// The rules of every catalog read whole, for copies without title queries.
    async fn whole(&self, now: i64) -> Result<Combined> {
        let mut catalogs = Vec::new();
        for source in &self.sources {
            if let Some(catalog) = source.copy.catalog(&source.library).await? {
                catalogs.push(catalog.with_now(now).at(&source.server, &source.library));
            }
        }
        Ok(self.combined(catalogs, now))
    }

    /// The titles of `query` of each source, together.
    async fn read_each(
        &self,
        sources: &[&Source<'_>],
        query: impl Fn(&Source) -> TitleQuery,
        now: i64,
    ) -> Result<Combined> {
        let mut catalogs = Vec::new();
        for source in sources {
            catalogs.push(source.read(query(source)).await?.0);
        }
        Ok(self.combined(catalogs, now))
    }

    fn combined(&self, catalogs: Vec<Catalog>, now: i64) -> Combined {
        Combined::new(catalogs, now, self.utc_offset)
    }

    /// The sources of `kinds` whose libraries read on their own with `read`, when
    /// reading all of them together failed with `error`; that error when none does.
    async fn readable<T, F>(
        &self,
        error: Error,
        kinds: impl Fn(CatalogKind) -> bool,
        read: impl Fn(CombinedHome) -> F,
    ) -> Result<Self>
    where
        F: Future<Output = Result<T>>,
    {
        let mut sources = Vec::new();
        for source in &self.sources {
            // Another kind of library adds nothing to the read.
            let kind = catalog_kind(&source.copy, &source.library).await;
            if !matches!(kind, Ok(Some(kind)) if kinds(kind)) {
                continue;
            }
            let alone = CombinedHome {
                sources: vec![source.clone()],
                ..self.clone()
            };
            if read(alone).await.is_ok() {
                sources.push(source.clone());
            }
        }
        if sources.is_empty() || sources.len() == self.sources.len() {
            // None reads, or each reads alone: the error is not one library's.
            return Err(error);
        }
        Ok(CombinedHome {
            sources,
            ..self.clone()
        })
    }

    /// A home: featured titles, then the shelves that have titles (the TV app's
    /// `loadHome`, `loadMoviesPage`, `loadShowsPage`). A library that fails is left
    /// out.
    pub async fn home(&self, kind: HomeKind) -> Result<Home> {
        let home = self.pinned();
        match home.read_home(kind).await {
            Err(error) if home.sources.len() > 1 => {
                let kinds = |of: CatalogKind| match of {
                    CatalogKind::Movies => kind.movies(),
                    CatalogKind::Shows => kind.shows(),
                };
                let read = |alone: CombinedHome| async move { alone.read_home(kind).await };
                let readable = home.readable(error, kinds, read).await?;
                readable.read_home(kind).await
            }
            read => read,
        }
    }

    /// The same, its rules applied at one `now` however many times it is read.
    fn pinned(&self) -> CombinedHome {
        CombinedHome {
            now: Some(self.now.unwrap_or_else(now_ms)),
            ..self.clone()
        }
    }

    async fn read_home(&self, kind: HomeKind) -> Result<Home> {
        let now = self.now.unwrap_or_else(now_ms);
        let Some(sources) = self.open(now).await? else {
            return Ok(self.whole(now).await?.home(kind));
        };
        let movies: Vec<&Source> = (sources.iter())
            .filter(|s| kind.movies() && s.kind == CatalogKind::Movies)
            .collect();
        let shows: Vec<&Source> = (sources.iter())
            .filter(|s| kind.shows() && s.kind == CatalogKind::Shows)
            .collect();
        // Movies first, then shows: the order of the lists the rules join.
        let both: Vec<&Source> = movies.iter().chain(shows.iter()).copied().collect();
        let added = |count: usize| move |s: &Source| s.query(TitleOrder::Added).limit(count);
        let unwatched = |count: usize| {
            move |s: &Source| {
                (s.query(TitleOrder::Added))
                    .with(TitleCondition::Unfinished { now })
                    .limit(count)
            }
        };

        let mut parts = HomeShelves::default();
        if !movies.is_empty() {
            let recent = self.read_each(&movies, added(SHELF_LIMIT), now).await?;
            parts.recent_movies = posters(&recent.by_added(CatalogKind::Movies, |_| true));
            let unwatched = self.read_each(&movies, unwatched(SHELF_LIMIT), now).await?;
            parts.unwatched =
                posters(&unwatched.by_added(CatalogKind::Movies, |e| !super::finished(e, now)));
        }
        if !shows.is_empty() {
            let recent = self.read_each(&shows, added(SHELF_LIMIT), now).await?;
            parts.recent_shows = posters(&recent.by_added(CatalogKind::Shows, |_| true));
        }
        let rated = (self.read_each(
            &both,
            |s: &Source| {
                (s.query(TitleOrder::Rating))
                    .with(TitleCondition::Rated)
                    .limit(SHELF_LIMIT)
            },
            now,
        ))
        .await?;
        parts.rated = posters(&rated.top_rated(kind));

        // Movies resumed lately (Continue Watching, Up Next).
        let mut resumed = Vec::new();
        for source in &movies {
            resumed.push(
                source
                    .until(source.resumed_query(), SHELF_LIMIT, resumes)
                    .await?,
            );
        }
        match kind {
            HomeKind::Movies => {
                let catalogs = (movies.iter().zip(resumed))
                    .map(|(source, entries)| source.catalog(entries, FileLinks::default()))
                    .collect();
                parts.continue_watching = self.combined(catalogs, now).continue_watching();
            }
            HomeKind::MoviesAndShows | HomeKind::Shows => {
                parts.up_next = self.up_next(&movies, &shows, resumed, now).await?;
            }
        }
        parts.coming_next = self.coming_next(&movies, &shows, now).await?;
        if !shows.is_empty() {
            parts.on_deck = self.on_deck(&shows, now).await?;
        }
        parts.genres = self.genre_shelves(&both, kind, now).await?;

        // The billboard's lists: titles with a backdrop, the last added first.
        let featured = FEATURED_LIMIT * 3;
        let backdrop = |query: TitleQuery| query.with(TitleCondition::Backdrop);
        let unwatched_list =
            (self.read_each(&movies, |s: &Source| backdrop(unwatched(featured)(s)), now)).await?;
        let recent_shows =
            (self.read_each(&shows, |s: &Source| backdrop(added(featured)(s)), now)).await?;
        let recent_movies =
            (self.read_each(&movies, |s: &Source| backdrop(added(featured)(s)), now)).await?;
        let unwatched_list =
            unwatched_list.by_added(CatalogKind::Movies, |e| !super::finished(e, now));
        let recent_shows = recent_shows.by_added(CatalogKind::Shows, |_| true);
        let recent_movies = recent_movies.by_added(CatalogKind::Movies, |_| true);
        let lists: Vec<&[Item]> = match kind {
            HomeKind::MoviesAndShows => vec![&unwatched_list, &recent_shows, &recent_movies],
            HomeKind::Movies => vec![&unwatched_list, &recent_movies],
            HomeKind::Shows => vec![&recent_shows],
        };
        let picks = self.combined(Vec::new(), now).featured_picks(&lists);
        let featured = self.featured(&sources, &picks).await?;
        Ok(assemble_combined(kind, parts, featured))
    }

    /// Up Next: movies resumed lately (`resumed`) or just released in digital, and the
    /// next episode of the shows started.
    async fn up_next(
        &self,
        movies: &[&Source<'_>],
        shows: &[&Source<'_>],
        resumed: Vec<Entries>,
        now: i64,
    ) -> Result<Vec<Tile>> {
        let mut catalogs = Vec::new();
        for (source, mut entries) in movies.iter().zip(resumed) {
            let released = (source.query(TitleOrder::DigitalLast))
                .with(TitleCondition::Unfinished { now })
                .with(TitleCondition::Digital {
                    from: Some(now - RELEASE_WINDOW),
                    to: Some(now),
                })
                .limit(SHELF_LIMIT);
            // Both lists, each title once ([`Source::catalog`]).
            entries.extend(source.entries(released).await?.0);
            catalogs.push(source.catalog(entries, FileLinks::default()));
        }
        let combined = self.combined(catalogs, now);
        let mut cards = combined.movie_up_next();
        for source in shows {
            let next = (source.copy.mirror())
                .next_up(source.library, now, NextUpRule::OnAir, SHELF_LIMIT)
                .await?
                .rows;
            let (catalog, episodes) = source.shows_of(next.iter().map(|n| &n.episode)).await?;
            let rows: HashMap<&str, _> = (next.iter())
                .map(|n| (n.episode.serie.as_str(), n))
                .collect();
            for entry in catalog.entries.iter() {
                let id = entry.title.id();
                let (Some(episode), Some(row)) = (episodes.get(id), rows.get(id)) else {
                    continue;
                };
                cards.extend(combined.next_up_card(
                    &catalog,
                    entry,
                    episode,
                    row.last_watched,
                    row.latest_aired,
                ));
            }
        }
        Ok(latest(cards))
    }

    /// Coming Next: movies waiting for their digital release and each show's next
    /// episode to air.
    async fn coming_next(
        &self,
        movies: &[&Source<'_>],
        shows: &[&Source<'_>],
        now: i64,
    ) -> Result<Vec<Tile>> {
        let mut catalogs = Vec::new();
        for source in movies {
            let coming = (source.query(TitleOrder::DigitalFirst))
                .with(TitleCondition::Unfinished { now })
                .with(TitleCondition::Digital {
                    from: Some(now.saturating_add(1)),
                    to: None,
                });
            catalogs.push(source.first(coming, SHELF_LIMIT).await?);
        }
        let combined = self.combined(catalogs, now);
        let mut cards = combined.movies_coming();
        for source in shows {
            let query = EpisodeQuery::ComingNext {
                now,
                limit: SHELF_LIMIT,
            };
            let next = source
                .copy
                .mirror()
                .episode_rows(source.library, query)
                .await?
                .rows;
            let (catalog, episodes) = source.shows_of(next.iter()).await?;
            for entry in catalog.entries.iter() {
                if let Some(episode) = episodes.get(entry.title.id()) {
                    cards.push(combined.coming_episode(&catalog, entry, episode));
                }
            }
        }
        Ok(soonest(cards))
    }

    /// On Deck: each show's first unwatched aired episode.
    async fn on_deck(&self, shows: &[&Source<'_>], now: i64) -> Result<Vec<Tile>> {
        let combined = self.combined(Vec::new(), now);
        let mut cards = Vec::new();
        for source in shows {
            let query = EpisodeQuery::OnDeck {
                now,
                limit: SHELF_LIMIT,
            };
            let first = source
                .copy
                .mirror()
                .episode_rows(source.library, query)
                .await?
                .rows;
            let (catalog, episodes) = source.shows_of(first.iter()).await?;
            for entry in catalog.entries.iter() {
                if let Some(episode) = episodes.get(entry.title.id()) {
                    cards.push(combined.on_deck_card(&catalog, entry, episode));
                }
            }
        }
        Ok(latest(cards))
    }

    /// The genre shelves: genres matched by name across libraries, counted by each
    /// library's store.
    async fn genre_shelves(
        &self,
        sources: &[&Source<'_>],
        kind: HomeKind,
        now: i64,
    ) -> Result<Vec<super::Shelf>> {
        let mut genres: HashMap<String, GenreCount> = HashMap::new();
        // Each source's tags of each genre.
        let mut tags: Vec<BTreeMap<String, Vec<String>>> = Vec::new();
        for source in sources {
            let counts = (source.copy.mirror())
                .tag_counts(source.library, source.table())
                .await?;
            let mut by_key: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for count in counts.values() {
                let Some(spelling) = source.genres.get(&count.tag).map(|n| n.trim()) else {
                    continue;
                };
                if spelling.is_empty() {
                    continue;
                }
                let genre = genres.entry(genre_key(spelling)).or_default();
                let uses = usize::try_from(count.uses).unwrap_or(0);
                *genre.spellings.entry(spelling.to_owned()).or_default() += uses;
                by_key
                    .entry(genre_key(spelling))
                    .or_default()
                    .push(count.tag.clone());
            }
            for (key, ids) in &by_key {
                let titles = match ids.as_slice() {
                    [id] => counts.get(id).map_or(0, |c| c.titles),
                    _ => {
                        (source.copy.mirror())
                            .tagged_count(source.library, source.table(), ids.clone())
                            .await?
                    }
                };
                if let Some(genre) = genres.get_mut(key) {
                    genre.titles += usize::try_from(titles).unwrap_or(0);
                }
            }
            tags.push(by_key);
        }
        let mut shelves = Vec::new();
        for (key, heading) in chosen_genres(genres, kind.genre_shelves()) {
            let mut catalogs = Vec::new();
            for (source, by_key) in sources.iter().zip(&tags) {
                let Some(ids) = by_key.get(&key) else {
                    continue;
                };
                let query = (source.query(TitleOrder::Added))
                    .with(TitleCondition::Tagged(ids.clone()))
                    .limit(SHELF_LIMIT);
                catalogs.push(source.read(query).await?.0);
            }
            let combined = self.combined(catalogs, now);
            let titles: Vec<Item> = (combined.items(CatalogKind::Movies))
                .chain(combined.items(CatalogKind::Shows))
                .collect();
            shelves.push(genre_shelf(key, &heading, titles));
        }
        Ok(shelves)
    }

    /// The featured titles of `picks`, read whole, in their order.
    async fn featured(&self, sources: &[Source<'_>], picks: &[Item<'_>]) -> Result<Vec<Featured>> {
        let mut featured = Vec::new();
        for (catalog, entry) in picks {
            let Some(source) = sources.iter().find(|s| s.location == catalog.location) else {
                continue;
            };
            let pick = [(entry.title.id().to_owned(), entry.available)];
            let whole = source.whole(&pick).await?;
            if let Some(entry) = whole.entries.first() {
                featured.push(featured_title(&whole, entry));
            }
        }
        Ok(featured)
    }

    /// Every movie or show of every library matching `filter`, in `order`, as poster
    /// tiles: the All grid (the TV app's `loadAllTitles`). Sorted like
    /// [`ServerCopy::titles`]; full ties keep the sources' order.
    pub async fn titles(
        &self,
        kind: TitleKind,
        order: TitleSort,
        filter: WatchedFilter,
    ) -> Result<Vec<Tile>> {
        Ok(self
            .titles_page(kind, order, filter, 0, u64::MAX)
            .await?
            .tiles)
    }

    /// The tiles `offset` to `offset + limit` of [`Self::titles`], with how many there
    /// are. A library that fails is left out.
    pub async fn titles_page(
        &self,
        kind: TitleKind,
        order: TitleSort,
        filter: WatchedFilter,
        offset: u64,
        limit: u64,
    ) -> Result<TitlePage> {
        let home = self.pinned();
        let read = |home: CombinedHome| async move {
            home.read_titles_page(kind, order, filter, offset, limit)
                .await
        };
        match read(home.clone()).await {
            Err(error) if home.sources.len() > 1 => {
                // Each library alone reads its first tile only: enough to fail.
                let probe = |alone: CombinedHome| async move {
                    alone.read_titles_page(kind, order, filter, 0, 1).await
                };
                let wanted = |of: CatalogKind| of == catalog_of(kind);
                read(home.readable(error, wanted, probe).await?).await
            }
            page => page,
        }
    }

    async fn read_titles_page(
        &self,
        kind: TitleKind,
        order: TitleSort,
        filter: WatchedFilter,
        offset: u64,
        limit: u64,
    ) -> Result<TitlePage> {
        let now = self.now.unwrap_or_else(now_ms);
        let range = page_range(offset, limit);
        let Some(sources) = self.open(now).await? else {
            let tiles = self.whole(now).await?.titles(kind, order, filter);
            return Ok(slice(tiles, range));
        };
        let wanted = catalog_of(kind);
        let mut keys = Vec::new();
        for (index, source) in sources.iter().enumerate() {
            if source.kind != wanted {
                continue;
            }
            let grid = source.grid(order, filter).await?;
            keys.extend(grid.into_iter().map(|(key, id)| ((key, index), id)));
        }
        grid_page(&sources, keys, range).await
    }
}

#[cfg(all(test, feature = "sqlite"))]
pub(crate) mod tests;
