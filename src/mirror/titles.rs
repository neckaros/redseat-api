//! What a movies or shows library's home and grid read: small queries the store answers
//! from its indexes, light rows instead of whole items ([`MirrorStore::title_rows`](super::MirrorStore::title_rows),
//! [`MirrorStore::title_keys`](super::MirrorStore::title_keys) for a grid's order, [`MirrorStore::episode_rows`](super::MirrorStore::episode_rows),
//! [`MirrorStore::next_up`](super::MirrorStore::next_up), [`MirrorStore::tag_counts`](super::MirrorStore::tag_counts)).
//!
//! A row holds what a tile needs (names, dates, what the user watched, image versions,
//! whether a file plays), read from the store's columns: nothing is decoded from the
//! item's JSON. `app::catalog` applies its rules to the few rows a shelf reads.
//!
//! A query with a limit reads the first `limit` rows in its order, then every row tied
//! with the last one ([`Ranked`]): the catalog's own order breaks those ties (names
//! without case or accents, the copy's order), so a shelf of the rows read is the
//! shelf of every title.

use std::collections::BTreeMap;

use super::Mirror;
use crate::error::{Error, Result};

/// A movies library's movies or a shows library's series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TitleTable {
    Movies,
    Series,
}

/// What a title must be ([`TitleQuery::conditions`], all of them).
#[derive(Debug, Clone, PartialEq)]
pub enum TitleCondition {
    /// Watched: a movie with a `watched` date past 0; a show whose regular episodes
    /// aired by `now` (or without an air date) are all watched, with one at least.
    Finished { now: i64 },
    /// Not [`TitleCondition::Finished`].
    Unfinished { now: i64 },
    /// A movie started: not watched, a position past 0 and short of its end (95.1 %
    /// of its length, or any when its length is unknown: the catalog checks its own
    /// 95 % after), changed at `since` or later, or at an unknown time.
    Resumed { since: i64 },
    /// A movie released in digital between `from` and `to`, both included.
    Digital { from: Option<i64>, to: Option<i64> },
    /// With an IMDb rating past 0.
    Rated,
    /// With a background or a card (`backgroundv` or `cardv` past 0).
    Backdrop,
    /// A file plays: a movie with a video media, a show with an episode's.
    Available,
    /// With one of these tags at least.
    Tagged(Vec<String>),
    /// One of these ids.
    Ids(Vec<String>),
}

/// The order of a query's rows. Ties keep the copy's order: names without case
/// (SQLite's `NOCASE`, ASCII letters only), then ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TitleOrder {
    /// The copy's order.
    Name,
    /// The last added first.
    Added,
    /// The latest year first (without one last), then a movie's air date, the latest
    /// first.
    Released,
    /// The best IMDb rating first (without one last).
    Rating,
    /// The last resumed first: a movie's `progress_modified`, else its `modified`.
    Resumed,
    /// The soonest digital release first.
    DigitalFirst,
    /// The latest digital release first.
    DigitalLast,
}

/// The titles a home's shelf or a grid reads.
#[derive(Debug, Clone, PartialEq)]
pub struct TitleQuery {
    pub table: TitleTable,
    pub conditions: Vec<TitleCondition>,
    pub order: TitleOrder,
    /// The first `limit` rows, then every row tied with the last one (by the order's
    /// first key; IMDb ratings within [`RATING_TIE`]); every row when `None`.
    pub limit: Option<usize>,
}

impl TitleQuery {
    pub fn new(table: TitleTable, order: TitleOrder) -> TitleQuery {
        TitleQuery {
            table,
            conditions: Vec::new(),
            order,
            limit: None,
        }
    }

    pub fn with(mut self, condition: TitleCondition) -> TitleQuery {
        self.conditions.push(condition);
        self
    }

    pub fn limit(mut self, limit: usize) -> TitleQuery {
        self.limit = Some(limit);
        self
    }
}

/// IMDb ratings this close to the last one read count as tied with it: the catalog
/// compares them as `f32` hundredths, which may join two ratings stored apart.
pub const RATING_TIE: f64 = 0.05;

/// A movie or a show as a tile shows it, read from the store's columns.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TitleRow {
    pub id: String,
    /// As stored: still encrypted in an encrypted library.
    pub name: String,
    pub year: Option<u16>,
    pub added: u64,
    pub modified: u64,
    pub imdb_rating: Option<f32>,
    /// A movie's; `None` for a show.
    pub watched: Option<i64>,
    pub progress: Option<u64>,
    pub progress_modified: Option<u64>,
    /// A movie's length in minutes.
    pub duration: Option<u32>,
    pub airdate: Option<i64>,
    pub digitalairdate: Option<i64>,
    pub posterv: u64,
    pub backgroundv: u64,
    pub cardv: u64,
    /// A file plays: a movie with a video media, a show with an episode's.
    pub available: bool,
}

/// What an All grid sorts a movie or a show by, and nothing more: the rows of a page
/// are read after ([`TitleCondition::Ids`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TitleKey {
    pub id: String,
    /// As stored: still encrypted in an encrypted library.
    pub name: String,
    pub added: u64,
    pub year: Option<u16>,
    /// A movie's; `None` for a show.
    pub airdate: Option<i64>,
    pub imdb_rating: Option<f32>,
}

/// An episode as a card shows it, read from the store's columns.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EpisodeRow {
    pub serie: String,
    pub season: u32,
    pub number: u32,
    pub name: Option<String>,
    pub airdate: Option<i64>,
    /// Minutes.
    pub duration: Option<u64>,
    pub imdb_rating: Option<f32>,
    pub watched: Option<i64>,
    pub progress: Option<u64>,
    pub progress_modified: Option<u64>,
    pub modified: u64,
    /// A video media is its file, alone or with other episodes.
    pub available: bool,
}

/// Episodes a shows library's home reads, one per show at most for the first two.
#[derive(Debug, Clone, PartialEq)]
pub enum EpisodeQuery {
    /// Each show's first regular episode (season past 0) not watched that aired by
    /// `now` (a known air date), the last aired first.
    OnDeck { now: i64, limit: usize },
    /// Each show's next episode to air (at `now` or later, any season, watched or
    /// not; the first by season and number of several the same day), the soonest
    /// first.
    ComingNext { now: i64, limit: usize },
    /// Every episode of these shows, by show, season and number.
    Of(Vec<String>),
}

/// Which next episodes a shows library's Up Next keeps, and how it ranks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NextUpRule {
    /// A library's own home: aired by `now` or without an air date, with a file,
    /// ranked by the latest of when the show was last watched, when the episode was
    /// resumed and its air date (each 0 when unknown).
    AiredWithFile,
    /// A combined home: aired by `now` (a known air date), ranked by the latest of when
    /// the show was last watched, when its latest unwatched aired episode aired and
    /// when the episode was resumed (0 when none is known).
    OnAir,
}

/// The next episode of a show the user started (a regular episode watched or with a
/// position): the one started and not watched, else the first not watched after the
/// last watched (by date; of several watched together, the last in order).
#[derive(Debug, Clone, PartialEq)]
pub struct NextUp {
    pub episode: EpisodeRow,
    /// When a regular episode of the show was last watched.
    pub last_watched: Option<i64>,
    /// When its latest regular episode not watched aired, by `now` (a known air date).
    pub latest_aired: Option<i64>,
}

/// How many titles carry a tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagCount {
    pub tag: String,
    /// Each title once.
    pub titles: u64,
    /// Each time a title lists it (a title may list a tag twice).
    pub uses: u64,
}

/// The rows of a query with a limit, and whether they are all the rows it matches.
#[derive(Debug, Clone, PartialEq)]
pub struct Ranked<T> {
    pub rows: Vec<T>,
    /// No row matching the query was left out.
    pub complete: bool,
}

impl<T> Default for Ranked<T> {
    fn default() -> Self {
        Ranked {
            rows: Vec::new(),
            complete: true,
        }
    }
}

/// A store without these queries (one an app gives that predates them): the catalog
/// reads the whole library instead.
fn unsupported() -> Error {
    Error::storage("local copy: this store has no title queries")
}

impl Mirror {
    /// Whether the store answers the title queries ([`MirrorStore::title_rows`](super::MirrorStore::title_rows)...).
    pub async fn has_title_queries(&self, library: &str) -> Result<bool> {
        let probe = TitleQuery::new(TitleTable::Movies, TitleOrder::Name).limit(0);
        Ok(self.inner.store.title_rows(library, probe).await?.is_some())
    }

    /// The titles of a library a query keeps, in its order. Names stay as stored.
    pub async fn title_rows(&self, library: &str, query: TitleQuery) -> Result<Ranked<TitleRow>> {
        (self.inner.store.title_rows(library, query).await?).ok_or_else(unsupported)
    }

    /// The sort keys of every title of `table` the conditions keep, in no order.
    pub async fn title_keys(
        &self,
        library: &str,
        table: TitleTable,
        conditions: Vec<TitleCondition>,
    ) -> Result<Vec<TitleKey>> {
        (self
            .inner
            .store
            .title_keys(library, table, conditions)
            .await?)
            .ok_or_else(unsupported)
    }

    /// The episodes of a library a query keeps, in its order.
    pub async fn episode_rows(
        &self,
        library: &str,
        query: EpisodeQuery,
    ) -> Result<Ranked<EpisodeRow>> {
        (self.inner.store.episode_rows(library, query).await?).ok_or_else(unsupported)
    }

    /// The next episodes of the shows started, ranked by `rule`, the latest first: the
    /// first `limit`, then those tied with the last.
    pub async fn next_up(
        &self,
        library: &str,
        now: i64,
        rule: NextUpRule,
        limit: usize,
    ) -> Result<Ranked<NextUp>> {
        (self.inner.store.next_up(library, now, rule, limit).await?).ok_or_else(unsupported)
    }

    /// How many titles of a library carry each tag (tags no title carries left out).
    pub async fn tag_counts(
        &self,
        library: &str,
        table: TitleTable,
    ) -> Result<BTreeMap<String, TagCount>> {
        let counts =
            (self.inner.store.tag_counts(library, table).await?).ok_or_else(unsupported)?;
        Ok((counts.into_iter())
            .map(|count| (count.tag.clone(), count))
            .collect())
    }

    /// How many titles of a library carry one of `tags` at least.
    pub async fn tagged_count(
        &self,
        library: &str,
        table: TitleTable,
        tags: Vec<String>,
    ) -> Result<u64> {
        (self.inner.store.tagged_count(library, table, tags).await?).ok_or_else(unsupported)
    }

    /// Movies or series by id, whole (with their relations), in the order of `ids`.
    pub async fn titles_by_id<T: serde::de::DeserializeOwned>(
        &self,
        library: &str,
        table: TitleTable,
        ids: Vec<String>,
    ) -> Result<Vec<T>> {
        let kind = match table {
            TitleTable::Movies => super::SyncKind::Movies,
            TitleTable::Series => super::SyncKind::Series,
        };
        self.items_by_id(library, kind, ids).await
    }
}
