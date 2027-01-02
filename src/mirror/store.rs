//! What the mirror stores, behind [`MirrorStore`]: SQLite (`SqliteStore`, feature `sqlite`) on
//! native targets; another backend (IndexedDB) can implement the same trait.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use redseat_crypto::v2::KnownKeyring;
use serde::{Deserialize, Serialize};

use super::actions::QueuedAction;
use super::photos::{
    BackupCounts, BackupPhoto, DevicePhoto, KnownPhoto, MediaOrigin, PhotoBackupLibrary,
    PhotoFilter, PhotoScan,
};
use super::titles::{
    EpisodeQuery, EpisodeRow, NextUp, Ranked, TagCount, TitleCondition, TitleKey, TitleQuery,
    TitleRow, TitleTable,
};
use crate::error::{Error, Result};
use crate::library::MediaItem;
use crate::types::ItemWithRelations;
use crate::types::book::Book;
use crate::types::channel::Channel;
use crate::types::element_type::ElementType;
use crate::types::episode::Episode;
use crate::types::library::ServerLibraryForRead;
use crate::types::media::{MediaGeoCell, MediaQuery, RsSort};
use crate::types::media_rating::RsMediaRating;
use crate::types::movie::Movie;
use crate::types::person::Person;
use crate::types::serie::Serie;
use crate::types::tag::Tag;

/// Most cells [`MirrorStore::media_geo`] returns, the most crowded first, as the server.
pub const MEDIA_GEO_MAX_CELLS: usize = 10_000;

/// A kind of item the mirror keeps for each library and syncs on its own, plus the
/// deletions list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "camelCase")]
pub enum SyncKind {
    Tags,
    People,
    Series,
    Movies,
    Episodes,
    Books,
    Medias,
    /// The user's ratings of the library's movies, shows and books
    /// ([`TitleRating`]; `GET /libraries/:id/ratings`). A media's own is a field of
    /// the media.
    Ratings,
    /// The channels of a live TV library (`GET /libraries/:id/channels`), with their
    /// streams and groups. The server lists them with no `after` and keeps no deletions
    /// of them: every sync reads them all again.
    Channels,
    /// The deletions list (`GET /libraries/:id/deleted`).
    Deleted,
}

impl SyncKind {
    /// Every kind, in the order a library is synced: what medias refer to first, the
    /// deletions last.
    pub const ALL: [SyncKind; 10] = [
        SyncKind::Tags,
        SyncKind::People,
        SyncKind::Series,
        SyncKind::Movies,
        SyncKind::Episodes,
        SyncKind::Books,
        SyncKind::Medias,
        SyncKind::Ratings,
        SyncKind::Channels,
        SyncKind::Deleted,
    ];

    /// The kind's name, as in JSON.
    pub fn name(self) -> &'static str {
        match self {
            SyncKind::Tags => "tags",
            SyncKind::People => "people",
            SyncKind::Series => "series",
            SyncKind::Movies => "movies",
            SyncKind::Episodes => "episodes",
            SyncKind::Books => "books",
            SyncKind::Medias => "medias",
            SyncKind::Ratings => "ratings",
            SyncKind::Channels => "channels",
            SyncKind::Deleted => "deleted",
        }
    }
}

/// The user's rating of a movie, a show or a book, as the copy keeps it (the server's
/// `RsMediaRating`, under its [`TitleRating::key`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TitleRating {
    /// Its key in the copy: [`TitleRating::key`].
    pub id: String,
    /// `Movie`, `Serie` or `Book`.
    pub kind: ElementType,
    /// The movie's, the show's or the book's id.
    pub title: String,
    /// 0 to 10.
    pub rating: f64,
    /// When the server last changed it (Unix ms); 0 for one it does not have yet.
    pub modified: i64,
}

impl TitleRating {
    /// Its key in the copy: `movie:<id>`, `serie:<id>` or `book:<id>`.
    pub fn key(kind: &ElementType, title: &str) -> String {
        format!("{kind}:{title}")
    }

    /// The kind of item rated: `Movies`, `Series` or `Books`; `None` for another kind
    /// (a media's rating is a field of the media).
    pub fn title_kind(kind: &ElementType) -> Option<SyncKind> {
        match kind {
            ElementType::Movie => Some(SyncKind::Movies),
            ElementType::Serie => Some(SyncKind::Series),
            ElementType::Book => Some(SyncKind::Books),
            _ => None,
        }
    }

    /// From the server's, when it is of a movie, a show or a book.
    pub fn from_server(rating: RsMediaRating) -> Option<TitleRating> {
        TitleRating::title_kind(&rating.kind)?;
        Some(TitleRating {
            id: TitleRating::key(&rating.kind, &rating.ref_id),
            kind: rating.kind,
            title: rating.ref_id,
            rating: rating.rating,
            modified: rating.modified,
        })
    }

    /// The kind and id of the item a key names: `(Movies, id)` for `movie:<id>`.
    pub fn parse_key(key: &str) -> Option<(SyncKind, &str)> {
        let (kind, title) = key.split_once(':')?;
        let kind: ElementType = kind.parse().ok()?;
        Some((TitleRating::title_kind(&kind)?, title))
    }
}

/// Where a media was taken, read in its record ([`MirrorStore::set_hidden_places`]).
#[derive(Debug, Clone, PartialEq)]
pub struct HiddenPlace {
    /// The media's id.
    pub media: String,
    pub lat: f64,
    pub long: f64,
}

/// Where the sync of one library stands. Saved after each step; a missing or
/// unreadable one makes the next sync a full repair.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncState {
    /// Stamp of every row written since the state was created. A full sync of a kind
    /// removes the rows of that kind with an older stamp: those the server no longer has.
    pub generation: i64,
    /// Per kind, the largest `modified` (the deletion `date` for [`SyncKind::Deleted`])
    /// applied, in Unix milliseconds. A kind without one is synced in full.
    pub watermarks: BTreeMap<SyncKind, i64>,
    /// The media page a full media sync that was interrupted resumes from.
    #[serde(default)]
    pub media_resume: Option<String>,
    /// The latest change of a media's rating read from the server's list of them (Unix
    /// milliseconds): changing one leaves the media's `modified` alone. `None` reads
    /// them all.
    #[serde(default)]
    pub ratings_read: Option<i64>,
    /// The same of the progress of medias.
    #[serde(default)]
    pub progress_read: Option<i64>,
    /// [`ServerLibraryForRead::database_restored`] as the library was read with: another
    /// one makes the next sync read it all again.
    #[serde(default)]
    pub database_restored: Option<i64>,
}

/// Whether the `field` of an item (as JSON) is `value`, or has it when it is a list,
/// details after a `|` aside ([`MirrorStore::ids_with`]).
pub(super) fn has_value(item: &serde_json::Value, field: &str, value: &str) -> bool {
    let is = |found: &serde_json::Value| {
        (found.as_str())
            .and_then(|text| text.strip_prefix(value))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('|'))
    };
    match &item[field] {
        serde_json::Value::Array(values) => values.iter().any(is),
        found => is(found),
    }
}

/// Items to write in one library, in one transaction.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Changes {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub medias: Vec<MediaItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Tag>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub people: Vec<Person>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<ItemWithRelations<Serie>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub movies: Vec<ItemWithRelations<Movie>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub episodes: Vec<Episode>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub books: Vec<ItemWithRelations<Book>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ratings: Vec<TitleRating>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<Channel>,
    /// Tags of the copy whose path follows another's: written without a new stamp, as
    /// the server didn't send them (not kept in JSON).
    #[serde(skip)]
    pub moved_tags: Vec<Tag>,
    /// Items to remove (not kept in JSON).
    #[serde(skip)]
    pub removed: Vec<Removal>,
}

/// An item to remove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    pub kind: SyncKind,
    /// For episodes, [`Episode::id`].
    pub id: String,
    /// When the server deleted it, from the deletions list: an item modified after
    /// it came back since and is kept. `None` (a live event): removed anyway.
    pub date: Option<i64>,
}

impl Changes {
    /// One movie to write.
    pub fn movie(movie: ItemWithRelations<Movie>) -> Changes {
        Changes {
            movies: vec![movie],
            ..Default::default()
        }
    }

    /// One episode to write.
    pub fn episode(episode: Episode) -> Changes {
        Changes {
            episodes: vec![episode],
            ..Default::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.medias.is_empty()
            && self.tags.is_empty()
            && self.people.is_empty()
            && self.series.is_empty()
            && self.movies.is_empty()
            && self.episodes.is_empty()
            && self.books.is_empty()
            && self.ratings.is_empty()
            && self.channels.is_empty()
            && self.moved_tags.is_empty()
            && self.removed.is_empty()
    }

    /// The kinds these changes touch.
    pub fn kinds(&self) -> Vec<SyncKind> {
        let mut kinds = Vec::new();
        let mut add = |kind: SyncKind, present: bool| {
            if present && !kinds.contains(&kind) {
                kinds.push(kind);
            }
        };
        add(
            SyncKind::Tags,
            !self.tags.is_empty() || !self.moved_tags.is_empty(),
        );
        add(SyncKind::People, !self.people.is_empty());
        add(SyncKind::Series, !self.series.is_empty());
        add(SyncKind::Movies, !self.movies.is_empty());
        add(SyncKind::Episodes, !self.episodes.is_empty());
        add(SyncKind::Books, !self.books.is_empty());
        add(SyncKind::Medias, !self.medias.is_empty());
        add(SyncKind::Ratings, !self.ratings.is_empty());
        add(SyncKind::Channels, !self.channels.is_empty());
        for removal in &self.removed {
            add(removal.kind, true);
        }
        kinds
    }
}

/// The ids of one kind that a write changed: added, updated (written again: another
/// field, a newer version, or the same one synced again) and removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemIds {
    pub added: BTreeSet<String>,
    pub updated: BTreeSet<String>,
    pub removed: BTreeSet<String>,
}

impl ItemIds {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.updated.is_empty() && self.removed.is_empty()
    }

    /// How many ids, all three sets together.
    pub fn len(&self) -> usize {
        self.added.len() + self.updated.len() + self.removed.len()
    }

    /// Adds what a `later` write changed: the net change of both, each id in one set
    /// at most. Added then removed is nothing; removed then added again is updated.
    pub fn merge(&mut self, later: ItemIds) {
        for id in later.added {
            if self.removed.remove(&id) || self.updated.contains(&id) {
                self.updated.insert(id);
            } else {
                self.added.insert(id);
            }
        }
        for id in later.updated {
            if !self.added.contains(&id) {
                self.removed.remove(&id);
                self.updated.insert(id);
            }
        }
        for id in later.removed {
            if !self.added.remove(&id) {
                self.updated.remove(&id);
                self.removed.insert(id);
            }
        }
    }
}

/// Codecs as [`MirrorStore::video_codecs`] gives them: in lower case, no blank one.
pub(crate) fn codecs_of<'a>(codecs: impl Iterator<Item = &'a str>) -> impl Iterator<Item = String> {
    (codecs.map(|codec| codec.trim().to_ascii_lowercase())).filter(|codec| !codec.is_empty())
}

/// What a write changed, by kind: only the kinds it changed. Removals count under their
/// own kind, never under [`SyncKind::Deleted`].
pub type Written = BTreeMap<SyncKind, ItemIds>;

/// A thumbnail in the disk cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbRecord {
    pub library: String,
    /// Its key: a media's id, or an item image's key (`person.<id>`...).
    pub media: String,
    /// Bytes on disk.
    pub size: u64,
    /// The media's thumbnail version when it was fetched: a different one means the
    /// server made a new thumbnail.
    pub version: String,
}

/// What a library's medias are the files of: which movies and episodes can be played,
/// and the files of each book.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileLinks {
    /// The movies with at least one media.
    pub movies: HashSet<String>,
    /// For each series, the episodes of its medias: one span per media and season.
    pub episodes: HashMap<String, Vec<EpisodeSpan>>,
    /// For each book with a file, its files (any kind of media).
    pub books: HashMap<String, Vec<BookFile>>,
}

/// A media that is a book's file, with how far the user read it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BookFile {
    pub media: String,
    /// Where the user stopped: a page, or a place the reader app chose.
    pub progress: Option<u64>,
    /// Its number of pages, when known.
    pub pages: Option<u64>,
    /// When the media last changed (Unix ms).
    pub modified: i64,
}

/// The episodes of one media: `first` to `last` of `season` (one episode when equal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EpisodeSpan {
    pub season: u32,
    pub first: u32,
    pub last: u32,
}

impl FileLinks {
    /// Whether a media is the file of this episode, alone or with others.
    pub fn has_episode(&self, serie: &str, season: u32, number: u32) -> bool {
        (self.episodes.get(serie).into_iter().flatten())
            .any(|span| span.season == season && (span.first..=span.last).contains(&number))
    }
}

fn no_photos() -> Error {
    Error::storage("this copy keeps no photo backup")
}

/// Storage of a mirror: one server's libraries. Every call is one transaction.
///
/// Items are kept as the shared types, so new server fields need no change here.
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
pub trait MirrorStore: crate::transport::MaybeSend {
    /// The libraries, in the server's order.
    async fn libraries(&self) -> Result<Vec<ServerLibraryForRead>>;
    /// Replaces the library list. The data of libraries no longer in it is removed;
    /// their ids are returned.
    async fn set_libraries(&self, libraries: Vec<ServerLibraryForRead>) -> Result<Vec<String>>;
    /// Adds or replaces one library, keeping its data.
    async fn put_library(&self, library: ServerLibraryForRead) -> Result<()>;
    /// Removes a library and its data. From then on, `set_sync_state`, `apply` and
    /// `put_thumb` for it write nothing (checked atomically with the write), so a sync
    /// still running when its library was removed cannot bring its data back.
    async fn remove_library(&self, library: &str) -> Result<()>;

    /// The sync state of a library. `None` when missing or unreadable.
    async fn sync_state(&self, library: &str) -> Result<Option<SyncState>>;
    async fn set_sync_state(&self, library: &str, state: SyncState) -> Result<()>;

    /// Writes items, stamped with `generation`. An item older (by `modified`) than the
    /// stored one only gets the stamp: a live event may have brought a newer version.
    /// Not when the stored one has an older stamp: read before the library was to be read
    /// again in full, it may come from a database newer than the one restored since.
    /// A stamp never goes down: a write that read an older generation (a refresh that
    /// started before a full sync) must not leave a row for that sync to sweep.
    /// Returns the ids written and removed (not the ones only stamped).
    async fn apply(&self, library: &str, generation: i64, changes: Changes) -> Result<Written>;
    /// Removes the items of `kind` stamped before `generation`, after a full sync of
    /// that kind. Returns their ids.
    async fn sweep(&self, library: &str, kind: SyncKind, generation: i64) -> Result<Vec<String>>;

    /// Medias matching `query`, skipping `offset` of them.
    async fn medias(
        &self,
        library: &str,
        query: MediaQuery,
        offset: usize,
    ) -> Result<Vec<MediaItem>>;
    /// The number of medias matching `query` (without its page key and limit).
    async fn count_medias(&self, library: &str, query: MediaQuery) -> Result<u64>;
    /// How many medias of a library each person is in, by the person's id; those in none
    /// are left out. By default, a count for each person.
    async fn people_media_counts(&self, library: &str) -> Result<BTreeMap<String, u64>> {
        let mut counts = BTreeMap::new();
        for person in self.items(library, SyncKind::People, None).await? {
            let Some(id) = person["id"].as_str() else {
                continue;
            };
            let query = MediaQuery {
                people: vec![id.to_owned()],
                ..Default::default()
            };
            let count = self.count_medias(library, query).await?;
            if count > 0 {
                counts.insert(id.to_owned(), count);
            }
        }
        Ok(counts)
    }
    /// The medias matching `query` (without its page key and limit) that have a
    /// position, grouped into the cells of a world grid of `cell` degrees from latitude
    /// -90 and longitude -180, as the server's `GET .../medias/geo`: each cell's average
    /// position, number of medias and most recent media (by `created`, else `added`),
    /// the most crowded first, at most [`MEDIA_GEO_MAX_CELLS`].
    async fn media_geo(
        &self,
        library: &str,
        query: MediaQuery,
        cell: f64,
    ) -> Result<Vec<MediaGeoCell>>;
    /// The date the medias matching `query` (without its page key and limit) are sorted
    /// by, one for each, in its order: those without a date are where the order puts
    /// them. Asked for the sorts by a date only. By default, every media is read.
    async fn media_dates(&self, library: &str, query: MediaQuery) -> Result<Vec<Option<i64>>> {
        let sort = query.sort.clone();
        let medias = self.medias(library, query, 0).await?;
        Ok((medias.iter())
            .map(|media| match sort {
                RsSort::Added => media.item.added,
                RsSort::Modified => media.item.modified,
                _ => media.item.created,
            })
            .collect())
    }
    /// The shape ([`media_shape`](crate::library::media_shape)) of the medias matching
    /// `query` (without its page key and limit), one for each, in its order. By default,
    /// every media is read.
    async fn media_shapes(&self, library: &str, query: MediaQuery) -> Result<Vec<f32>> {
        let query = MediaQuery {
            page_key: None,
            limit: None,
            ..query
        };
        let medias = self.medias(library, query, 0).await?;
        let shapes = medias.iter().map(|m| crate::library::media_shape(&m.item));
        Ok(shapes.collect())
    }
    /// The video codecs of a library's medias, each once, in lower case. By default,
    /// every media is read.
    async fn video_codecs(&self, library: &str) -> Result<BTreeSet<String>> {
        let medias = self.medias(library, MediaQuery::default(), 0).await?;
        let lists = medias.iter().filter_map(|m| m.item.vcodecs.as_ref());
        Ok(codecs_of(lists.flatten().map(String::as_str)).collect())
    }
    /// Where media `id` is among the medias matching `query` (without its page key and
    /// limit), in its order: `None` when it does not match.
    async fn media_position(
        &self,
        library: &str,
        query: MediaQuery,
        id: &str,
    ) -> Result<Option<u64>>;
    /// Those of `ids` that match `query` (without its page key and limit), in no
    /// particular order. `ids` has no duplicates ([`Mirror::medias_matching`] drops
    /// them). By default, each one's position.
    async fn medias_matching(
        &self,
        library: &str,
        query: MediaQuery,
        ids: Vec<String>,
    ) -> Result<Vec<String>> {
        let mut found = Vec::new();
        for id in ids {
            if self
                .media_position(library, query.clone(), &id)
                .await?
                .is_some()
            {
                found.push(id);
            }
        }
        Ok(found)
    }
    async fn media(&self, library: &str, id: &str) -> Result<Option<MediaItem>>;
    /// The items of a kind other than medias, as JSON of their shared type. Episodes
    /// only of `serie` when given.
    async fn items(
        &self,
        library: &str,
        kind: SyncKind,
        serie: Option<String>,
    ) -> Result<Vec<serde_json::Value>>;
    /// The items of a kind (medias included) whose ids are in `ids`, as JSON of their
    /// shared type, in the order of `ids`. An id the copy does not have is left out.
    async fn items_by_id(
        &self,
        library: &str,
        kind: SyncKind,
        ids: Vec<String>,
    ) -> Result<Vec<serde_json::Value>>;
    /// The `ids` of a kind stored with a stamp older than `generation`: what the server
    /// sends for them is taken whatever its date ([`Self::apply`]).
    async fn stamped_before(
        &self,
        library: &str,
        kind: SyncKind,
        ids: Vec<String>,
        generation: i64,
    ) -> Result<HashSet<String>>;
    /// The ids of the items of a kind (medias aside) whose `field` (its JSON name) is
    /// `value`; for a field that is a list, has it, details after a `|` aside. By
    /// default, every item is read.
    async fn ids_with(
        &self,
        library: &str,
        kind: SyncKind,
        field: &'static str,
        value: String,
    ) -> Result<Vec<String>> {
        let items = self.items(library, kind, None).await?;
        Ok((items.iter())
            .filter(|item| has_value(item, field, &value))
            .filter_map(|item| item["id"].as_str().map(str::to_owned))
            .collect())
    }
    /// The number of items of a kind.
    async fn count(&self, library: &str, kind: SyncKind) -> Result<u64>;
    /// What the medias of a library are the files of (their movies and episodes).
    async fn file_links(&self, library: &str) -> Result<FileLinks>;

    /// The queued actions of every library, in queue order (by id). An action this
    /// crate cannot read (written by a newer one) is left out.
    async fn actions(&self) -> Result<Vec<QueuedAction>>;
    /// Queues actions of one library: inserts `actions` in order, each given a new id
    /// larger than any before (returned in the same order; their own `id` is ignored),
    /// removes the actions `replaced`, and writes `changes` as [`Self::apply`] does, in
    /// one transaction. A [`QueuedAction`] stored as `Sending` reads back as `Pending`.
    /// Fails when the library is not stored.
    async fn queue_actions(
        &self,
        library: &str,
        generation: i64,
        actions: Vec<QueuedAction>,
        replaced: Vec<i64>,
        changes: Changes,
    ) -> Result<(Vec<i64>, Written)>;
    /// Saves the status, attempts, last attempt, error and undo of actions.
    async fn update_actions(&self, actions: Vec<QueuedAction>) -> Result<()>;
    /// Removes actions (sent, or discarded) and writes `changes` as [`Self::apply`]
    /// does (the server's answer, or what discarding puts back), in one transaction.
    async fn remove_actions(
        &self,
        library: &str,
        generation: i64,
        ids: Vec<i64>,
        changes: Changes,
    ) -> Result<Written>;

    /// A cached thumbnail, marked as just used.
    async fn thumb(&self, library: &str, media: &str) -> Result<Option<ThumbRecord>>;
    /// The cached thumbnails of a library among `medias` (keys), in any order; with
    /// `used`, marked as just used. One query, for a page of a grid.
    async fn thumbs(
        &self,
        library: &str,
        medias: Vec<String>,
        used: bool,
    ) -> Result<Vec<ThumbRecord>>;
    async fn put_thumb(&self, record: ThumbRecord) -> Result<()>;
    async fn remove_thumbs(&self, library: &str, medias: Vec<String>) -> Result<()>;
    /// Removes the record of every cached thumbnail.
    async fn clear_thumbs(&self) -> Result<()>;
    /// Removes the record of every cached thumbnail of a library. By default, of those
    /// with an image: one saying an item has none stays.
    async fn clear_library_thumbs(&self, library: &str) -> Result<()> {
        let all = self.thumbs_over(0).await?;
        let keys = (all.into_iter())
            .filter(|record| record.library == library)
            .map(|record| record.media)
            .collect();
        self.remove_thumbs(library, keys).await
    }
    /// The total size of the cached thumbnails.
    async fn thumbs_size(&self) -> Result<u64>;
    /// The least recently used thumbnails to remove so the total fits in `limit`.
    /// Never an empty entry (an item without an image): it frees nothing.
    async fn thumbs_over(&self, limit: u64) -> Result<Vec<ThumbRecord>>;

    /// The titles of a library a query keeps, in its order, as light rows (see
    /// [`super::titles`]). `None` when the store has no such queries (the default): the
    /// catalog then reads the whole library.
    async fn title_rows(
        &self,
        _library: &str,
        _query: TitleQuery,
    ) -> Result<Option<Ranked<TitleRow>>> {
        Ok(None)
    }
    /// The sort keys of every title of `table` the conditions keep, in no order. `None`
    /// as for [`Self::title_rows`].
    async fn title_keys(
        &self,
        _library: &str,
        _table: TitleTable,
        _conditions: Vec<TitleCondition>,
    ) -> Result<Option<Vec<TitleKey>>> {
        Ok(None)
    }
    /// The episodes of a library a query keeps, in its order. `None` as for
    /// [`Self::title_rows`].
    async fn episode_rows(
        &self,
        _library: &str,
        _query: EpisodeQuery,
    ) -> Result<Option<Ranked<EpisodeRow>>> {
        Ok(None)
    }
    /// The next episode of every show started in a library (see [`NextUp`]), once aired
    /// by `now`, ranked as [`Mirror::next_up`](super::Mirror::next_up) says, the latest
    /// first: the first `limit`, then those tied with the last. `None` as for
    /// [`Self::title_rows`].
    async fn next_up(
        &self,
        _library: &str,
        _now: i64,
        _limit: usize,
    ) -> Result<Option<Ranked<NextUp>>> {
        Ok(None)
    }
    /// How many movies or series of a library carry each tag. `None` as for
    /// [`Self::title_rows`].
    async fn tag_counts(
        &self,
        _library: &str,
        _table: TitleTable,
    ) -> Result<Option<Vec<TagCount>>> {
        Ok(None)
    }
    /// How many movies or series of a library carry one of `tags` at least. `None` as
    /// for [`Self::title_rows`].
    async fn tagged_count(
        &self,
        _library: &str,
        _table: TitleTable,
        _tags: Vec<String>,
    ) -> Result<Option<u64>> {
        Ok(None)
    }

    // --- The photo backup (`super::photos`). The defaults keep nothing: a store without
    // these backs up no photo.

    /// The libraries whose photo backup was turned on once.
    async fn photo_backups(&self) -> Result<Vec<PhotoBackupLibrary>> {
        Ok(Vec::new())
    }
    /// Turns the photo backup of a stored library on (everything is scanned again) or
    /// off, which forgets its photos not done and gives those that were
    /// [`super::photos::PhotoState::Sending`]. Both in one transaction with the setting.
    async fn set_photo_backup(&self, _library: &str, _enabled: bool) -> Result<Vec<BackupPhoto>> {
        Err(no_photos())
    }
    /// A pass begins with this library: it is the last begun
    /// ([`PhotoBackupLibrary::begun`]).
    async fn begin_photo_backup(&self, _library: &str) -> Result<()> {
        Err(no_photos())
    }
    /// Asks a full scan of every library ([`PhotoBackupLibrary::asked`]).
    async fn ask_photo_scan(&self) -> Result<()> {
        Err(no_photos())
    }
    /// Adds the photos of a scan's page to a library's queue, leaving those it has as
    /// they are, and saves where the scan is, in one transaction. Nothing, and false,
    /// when the library's backup is off. A photo whose name and date both changed is
    /// another one with a reused id: it is to send.
    async fn add_photos(
        &self,
        _library: &str,
        _photos: Vec<DevicePhoto>,
        _scan: PhotoScan,
    ) -> Result<bool> {
        Err(no_photos())
    }
    /// Keeps what another version of the app knows of its photos in a stored library: a
    /// photo already here and not only waiting stays as it is. False without the library.
    async fn known_photos(&self, _library: &str, _photos: Vec<KnownPhoto>) -> Result<bool> {
        Err(no_photos())
    }
    /// The photos `filter` keeps.
    async fn photos(&self, _filter: PhotoFilter) -> Result<Vec<BackupPhoto>> {
        Ok(Vec::new())
    }
    /// Saves where photos stand: each as it was read, and as it is now. A row that
    /// changed since (its state, its run, or its name or date: another photo with its
    /// id) is left as it is, and one no longer stored is not added again; false when none
    /// is saved.
    async fn update_photos(&self, _photos: Vec<(BackupPhoto, BackupPhoto)>) -> Result<bool> {
        Err(no_photos())
    }
    /// Makes the photos refused, or waiting for a next try, due now: those of `ids`, or
    /// all; in a library, or in every one.
    async fn retry_photos(
        &self,
        _library: Option<String>,
        _ids: Option<Vec<String>>,
    ) -> Result<()> {
        Err(no_photos())
    }
    /// Forgets photos no longer on the device, in every library.
    async fn forget_photos(&self, _ids: Vec<String>) -> Result<()> {
        Err(no_photos())
    }
    /// The user keeps these photos whose media was deleted
    /// ([`PhotoFilter::ToDelete`]): not asked again.
    async fn keep_photos(&self, _ids: Vec<String>) -> Result<()> {
        Err(no_photos())
    }
    async fn photo_counts(&self, _library: &str) -> Result<BackupCounts> {
        Ok(BackupCounts::default())
    }
    /// The server deleted `medias`: the photos done with one of them that the copy no
    /// longer has become [`super::photos::PhotoState::Deleted`], to ask the user about.
    /// Whether there was any.
    async fn photo_medias_deleted(&self, _library: &str, _medias: Vec<String>) -> Result<bool> {
        Ok(false)
    }
    // --- The encrypted libraries.

    /// What this device remembers of the keyring of a library, for an older one never to
    /// be given back to it ([`crate::crypto::v2::KnownKeyring`]). It stays when the library
    /// is removed.
    async fn known_keyring(&self, library: &str) -> Result<Option<KnownKeyring>>;
    async fn set_known_keyring(&self, library: &str, known: KnownKeyring) -> Result<()>;
    /// The medias of a library that have a record, with it
    /// ([`Media::record`](crate::types::media::Media::record)). By default, every media is
    /// read.
    async fn media_records(&self, library: &str) -> Result<Vec<(String, String)>> {
        let medias = self.medias(library, MediaQuery::default(), 0).await?;
        Ok((medias.into_iter())
            .filter_map(|media| Some((media.item.id, media.item.record?)))
            .collect())
    }
    /// Where the medias of a library whose place is in their record were taken, in place of
    /// those given before: [`Self::media_geo`] and `gps_square` count them, but one the copy
    /// has a position of. Never written to the disk. By default, they are left out.
    fn set_hidden_places(&self, _library: &str, _places: Vec<HiddenPlace>) {}

    /// The medias of a library whose origin has the id `id`. By default, every media is
    /// read.
    async fn medias_of_origin(&self, library: &str, id: &str) -> Result<Vec<MediaOrigin>> {
        let medias = self.medias(library, MediaQuery::default(), 0).await?;
        Ok((medias.into_iter())
            .filter_map(|media| {
                let origin = media.item.origin.filter(|origin| origin.id == id)?;
                Some(MediaOrigin::of(media.item.id, &origin))
            })
            .collect())
    }

    /// Closes the store ([`super::Mirror::close`]): once it returns, no write is under
    /// way (one started before, even by a caller that stopped waiting for it, ended)
    /// and every later write fails with [`crate::Error::Storage`]. Reads may fail too.
    /// Called again, it does nothing. The default does nothing: a store with writes
    /// that outlive their caller (a blocking thread) implements it.
    async fn close(&self) {}
}
