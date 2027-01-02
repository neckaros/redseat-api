//! The user's changes kept until the server has them: what each one is, what it changes
//! in the copy, and what discarding it puts back. Port of the phone app's action queue
//! (`redseat-gallery` `packages/core/src/types/action-queue.ts` and
//! `src/services/action-queue.ts`). The queue itself (storage, sending) is in `queue.rs`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::edits::{
    BookChange, BookUndo, MovieChange, MovieUndo, PersonChange, PersonUndo, SerieChange, SerieUndo,
    TagChange, TagUndo, add, put_back, remove,
};
use super::items::{Item, Listed, Title, TitleUndo, of_kind, take};
use super::store::{Changes, SyncKind, TitleRating};
use crate::library::MediaItem;
use crate::library_keys::LibraryKeys;
use crate::types::book::{Book, BookForUpdate};
use crate::types::channel::Channel;
use crate::types::element_type::ElementType;
use crate::types::episode::Episode;
use crate::types::media::{FileEpisode, MediaForUpdate, MediaItemReference};
use crate::types::movie::{Movie, MovieForUpdate};
use crate::types::person::{Person, PersonWithRoles};
use crate::types::serie::{Serie, SerieForUpdate};
use crate::types::tag::Tag;
use crate::types::{ItemWithRelations, Relations};

/// A change of the user's, applied to the copy at once and sent to the server when it
/// can be reached ([`crate::Mirror::queue`]). Its JSON names (`type`) are the phone
/// app's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
#[non_exhaustive]
pub enum Action {
    /// Removes a media, with its file.
    #[serde(rename = "media.delete")]
    MediaDelete { media: String },
    #[serde(rename = "media.addTags")]
    MediaAddTags {
        media: String,
        tags: Vec<MediaItemReference>,
    },
    /// Tag ids.
    #[serde(rename = "media.removeTags")]
    MediaRemoveTags { media: String, tags: Vec<String> },
    #[serde(rename = "media.addPeople")]
    MediaAddPeople {
        media: String,
        people: Vec<MediaItemReference>,
    },
    /// Person ids.
    #[serde(rename = "media.removePeople")]
    MediaRemovePeople { media: String, people: Vec<String> },
    /// Adds a media to series (albums), or makes it the file of episodes.
    #[serde(rename = "media.addSeries")]
    MediaAddSeries {
        media: String,
        series: Vec<FileEpisode>,
    },
    /// Removes a media from series: each entry matches by id, and by season and
    /// episode when given.
    #[serde(rename = "media.removeSeries")]
    MediaRemoveSeries {
        media: String,
        series: Vec<FileEpisode>,
    },
    /// Renames a media. In an encrypted library the name is kept as typed and
    /// encrypted when sent.
    #[serde(rename = "media.rename")]
    MediaRename { media: String, name: String },
    /// Changes a media's description. In an encrypted library it is kept as typed and
    /// encrypted when sent, like a name.
    #[serde(rename = "media.description")]
    MediaDescription { media: String, description: String },
    /// Changes when a media was made (a photo taken), in Unix ms.
    #[serde(rename = "media.created")]
    MediaCreated { media: String, created: i64 },
    /// Changes where a media was made, in degrees.
    #[serde(rename = "media.location")]
    MediaLocation { media: String, lat: f64, long: f64 },
    /// Makes a media a file of a movie (it has one movie at most).
    #[serde(rename = "media.movie")]
    MediaMovie { media: String, movie: String },
    /// Takes a media from its movie, if it is this one (servers with `removeMovie`).
    #[serde(rename = "media.removeMovie")]
    MediaRemoveMovie { media: String, movie: String },
    /// Makes a media a file of a book (it has one book at most).
    #[serde(rename = "media.book")]
    MediaBook { media: String, book: String },
    /// Takes a media from its book, if it is this one (servers with `removeBook`).
    #[serde(rename = "media.removeBook")]
    MediaRemoveBook { media: String, book: String },
    /// The user's rating, 0 to 10.
    #[serde(rename = "media.rating")]
    MediaRating { media: String, rating: u16 },
    /// How far the user is in a media (a position in a video, a page of a book...).
    #[serde(rename = "media.progress")]
    MediaProgress { media: String, progress: u64 },
    /// Watched at `date` (Unix ms), or not watched (`None`).
    #[serde(rename = "movie.watched")]
    MovieWatched { movie: String, date: Option<i64> },
    /// Where the user stopped, in milliseconds.
    #[serde(rename = "movie.progress")]
    MovieProgress { movie: String, progress: u64 },
    #[serde(rename = "episode.watched")]
    EpisodeWatched {
        serie: String,
        season: u32,
        number: u32,
        date: Option<i64>,
    },
    #[serde(rename = "episode.progress")]
    EpisodeProgress {
        serie: String,
        season: u32,
        number: u32,
        progress: u64,
    },
    /// Read at `date` (Unix ms), or not read (`None`).
    #[serde(rename = "book.watched")]
    BookWatched { book: String, date: Option<i64> },
    #[serde(rename = "book.addTags")]
    BookAddTags {
        book: String,
        tags: Vec<MediaItemReference>,
    },
    /// Tag ids.
    #[serde(rename = "book.removeTags")]
    BookRemoveTags { book: String, tags: Vec<String> },
    #[serde(rename = "book.addPeople")]
    BookAddPeople {
        book: String,
        people: Vec<MediaItemReference>,
    },
    /// Person ids.
    #[serde(rename = "book.removePeople")]
    BookRemovePeople { book: String, people: Vec<String> },
    /// Puts a book in a series, at `volume` (`None` keeps its volume), or takes it out
    /// of its series (`serie` `None`: its volume and chapter go too).
    #[serde(rename = "book.serie")]
    BookSerie {
        book: String,
        serie: Option<String>,
        volume: Option<f64>,
    },
    /// The user's rating of a movie, a show or a book (`kind` `Movie`, `Serie` or
    /// `Book`), 0 to 10. A media's is [`Action::MediaRating`].
    #[serde(rename = "title.rating")]
    TitleRating {
        kind: ElementType,
        id: String,
        rating: u16,
    },
    /// Changes a person: its name, other names, type, bio, dates, gender, country, tags and
    /// links ([`PersonChange`]), sent as the server's person update (`PATCH`, the
    /// admin role). `data`, as the phone app's payload.
    #[serde(rename = "person.update")]
    PersonUpdate {
        person: String,
        data: Box<PersonChange>,
    },
    /// Changes a book: its name, type, place in its series, dates, description,
    /// language and ids ([`BookChange`]), sent as the server's book update (`PATCH`,
    /// the admin role).
    #[serde(rename = "book.update")]
    BookUpdate { book: String, data: Box<BookChange> },
    /// Changes a movie: its name, type, status, dates, description, ratings and ids
    /// ([`MovieChange`]), sent as the server's movie update (`PATCH`).
    #[serde(rename = "movie.update")]
    MovieUpdate {
        movie: String,
        data: Box<MovieChange>,
    },
    #[serde(rename = "movie.addTags")]
    MovieAddTags {
        movie: String,
        tags: Vec<MediaItemReference>,
    },
    /// Tag ids.
    #[serde(rename = "movie.removeTags")]
    MovieRemoveTags { movie: String, tags: Vec<String> },
    /// Adds a movie to series (collections).
    #[serde(rename = "movie.addSeries")]
    MovieAddSeries {
        movie: String,
        series: Vec<FileEpisode>,
    },
    /// Removes a movie from series: each entry matches by id, season and episode, as
    /// the movie has them.
    #[serde(rename = "movie.removeSeries")]
    MovieRemoveSeries {
        movie: String,
        series: Vec<FileEpisode>,
    },
    /// Changes a show: its name and other names, type, status, year, trailer, ratings
    /// and ids ([`SerieChange`]), sent as the server's series update (`PATCH`).
    #[serde(rename = "series.update")]
    SerieUpdate {
        serie: String,
        data: Box<SerieChange>,
    },
    #[serde(rename = "series.addTags")]
    SerieAddTags {
        serie: String,
        tags: Vec<MediaItemReference>,
    },
    /// Tag ids.
    #[serde(rename = "series.removeTags")]
    SerieRemoveTags { serie: String, tags: Vec<String> },
    /// Changes a tag: its name, parent, other names and other ids ([`TagChange`]), sent
    /// as the server's tag update (`PATCH`). Its descendants' paths follow at once.
    #[serde(rename = "tag.update")]
    TagUpdate { tag: String, data: Box<TagChange> },
    /// Removes a movie, with the medias that are its files (`delete_medias`, the admin
    /// role) or only their link to it.
    #[serde(rename = "movie.delete")]
    MovieDelete {
        movie: String,
        #[serde(rename = "deleteMedias", default)]
        delete_medias: bool,
    },
    /// Removes a show and its episodes, with its medias (`delete_medias`, the admin
    /// role) or only their link to it. Its movies and books stay, out of it.
    #[serde(rename = "series.delete")]
    SerieDelete {
        serie: String,
        #[serde(rename = "deleteMedias", default)]
        delete_medias: bool,
    },
    /// Removes a book, with the medias that are its files (`delete_medias`, the admin
    /// role) or only their link to it.
    #[serde(rename = "book.delete")]
    BookDelete {
        book: String,
        #[serde(rename = "deleteMedias", default)]
        delete_medias: bool,
    },
    /// Adds tags (ids) to a channel of a live TV library.
    #[serde(rename = "channel.addTags")]
    ChannelAddTags { channel: String, tags: Vec<String> },
    /// Removes tags (ids) from a channel.
    #[serde(rename = "channel.removeTags")]
    ChannelRemoveTags { channel: String, tags: Vec<String> },
}

/// Where an action stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActionStatus {
    /// Waiting to be sent.
    Pending,
    /// Being sent now (never stored: a pending one after a restart).
    Sending,
    /// Refused by the server, or failed [`MAX_ATTEMPTS`] times. Still applied to the
    /// copy, and tried again at the next connection, by [`crate::Mirror::retry`], or
    /// undone by [`crate::Mirror::discard`].
    Failed,
}

/// Server errors (5xx, unreadable answers) an action may meet before it is failed. A
/// lost connection does not count.
pub const MAX_ATTEMPTS: u32 = 5;

/// An action in the queue.
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedAction {
    /// Its place in the queue: actions are sent in this order. Given by the store.
    pub id: i64,
    pub library: String,
    pub action: Action,
    pub status: ActionStatus,
    /// Server errors met so far.
    pub attempts: u32,
    /// When it was queued, in Unix ms.
    pub created: i64,
    /// When it was last sent, in Unix ms.
    pub attempted: Option<i64>,
    /// The last error.
    pub error: Option<String>,
    /// What discarding it puts back in the copy, as JSON the mirror reads. `None`
    /// when the copy did not have its item.
    pub undo: Option<serde_json::Value>,
}

/// How many actions wait, and how many failed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActionCounts {
    /// Waiting or being sent.
    pub pending: usize,
    pub failed: usize,
}

impl ActionCounts {
    pub fn total(&self) -> usize {
        self.pending + self.failed
    }
}

/// An episode's id in the copy ([`Episode::id`]).
fn episode_id(serie: &str, season: u32, number: u32) -> String {
    format!("{serie}x{season}x{number}")
}

/// Takes a media's movie or book if it is `id`, and gives what it was.
fn take_if_has(ids: &mut Option<Vec<String>>, id: &str) -> Option<Vec<String>> {
    let had = ids.clone();
    if had.as_ref().is_some_and(|ids| ids.iter().any(|i| i == id)) {
        *ids = None;
    }
    had
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

impl Action {
    /// Its type, as the phone app names it (`media.delete`, `movie.watched`...).
    pub fn name(&self) -> &'static str {
        match self {
            Action::MediaDelete { .. } => "media.delete",
            Action::MediaAddTags { .. } => "media.addTags",
            Action::MediaRemoveTags { .. } => "media.removeTags",
            Action::MediaAddPeople { .. } => "media.addPeople",
            Action::MediaRemovePeople { .. } => "media.removePeople",
            Action::MediaAddSeries { .. } => "media.addSeries",
            Action::MediaRemoveSeries { .. } => "media.removeSeries",
            Action::MediaRename { .. } => "media.rename",
            Action::MediaDescription { .. } => "media.description",
            Action::MediaCreated { .. } => "media.created",
            Action::MediaLocation { .. } => "media.location",
            Action::MediaMovie { .. } => "media.movie",
            Action::MediaRemoveMovie { .. } => "media.removeMovie",
            Action::MediaBook { .. } => "media.book",
            Action::MediaRemoveBook { .. } => "media.removeBook",
            Action::MediaRating { .. } => "media.rating",
            Action::MediaProgress { .. } => "media.progress",
            Action::MovieWatched { .. } => "movie.watched",
            Action::MovieProgress { .. } => "movie.progress",
            Action::EpisodeWatched { .. } => "episode.watched",
            Action::EpisodeProgress { .. } => "episode.progress",
            Action::BookWatched { .. } => "book.watched",
            Action::BookAddTags { .. } => "book.addTags",
            Action::BookRemoveTags { .. } => "book.removeTags",
            Action::BookAddPeople { .. } => "book.addPeople",
            Action::BookRemovePeople { .. } => "book.removePeople",
            Action::BookSerie { .. } => "book.serie",
            Action::TitleRating { .. } => "title.rating",
            Action::PersonUpdate { .. } => "person.update",
            Action::BookUpdate { .. } => "book.update",
            Action::MovieUpdate { .. } => "movie.update",
            Action::MovieAddTags { .. } => "movie.addTags",
            Action::MovieRemoveTags { .. } => "movie.removeTags",
            Action::MovieAddSeries { .. } => "movie.addSeries",
            Action::MovieRemoveSeries { .. } => "movie.removeSeries",
            Action::SerieUpdate { .. } => "series.update",
            Action::SerieAddTags { .. } => "series.addTags",
            Action::SerieRemoveTags { .. } => "series.removeTags",
            Action::TagUpdate { .. } => "tag.update",
            Action::MovieDelete { .. } => "movie.delete",
            Action::SerieDelete { .. } => "series.delete",
            Action::BookDelete { .. } => "book.delete",
            Action::ChannelAddTags { .. } => "channel.addTags",
            Action::ChannelRemoveTags { .. } => "channel.removeTags",
        }
    }

    /// The item it changes: its kind and its id in the copy (an episode's is
    /// [`Episode::id`]).
    pub fn target(&self) -> (SyncKind, String) {
        match self {
            Action::MediaDelete { media }
            | Action::MediaAddTags { media, .. }
            | Action::MediaRemoveTags { media, .. }
            | Action::MediaAddPeople { media, .. }
            | Action::MediaRemovePeople { media, .. }
            | Action::MediaAddSeries { media, .. }
            | Action::MediaRemoveSeries { media, .. }
            | Action::MediaRename { media, .. }
            | Action::MediaDescription { media, .. }
            | Action::MediaCreated { media, .. }
            | Action::MediaLocation { media, .. }
            | Action::MediaMovie { media, .. }
            | Action::MediaRemoveMovie { media, .. }
            | Action::MediaBook { media, .. }
            | Action::MediaRemoveBook { media, .. }
            | Action::MediaRating { media, .. }
            | Action::MediaProgress { media, .. } => (SyncKind::Medias, media.clone()),
            Action::MovieWatched { movie, .. }
            | Action::MovieProgress { movie, .. }
            | Action::MovieUpdate { movie, .. }
            | Action::MovieAddTags { movie, .. }
            | Action::MovieRemoveTags { movie, .. }
            | Action::MovieAddSeries { movie, .. }
            | Action::MovieRemoveSeries { movie, .. }
            | Action::MovieDelete { movie, .. } => (SyncKind::Movies, movie.clone()),
            Action::SerieUpdate { serie, .. }
            | Action::SerieAddTags { serie, .. }
            | Action::SerieRemoveTags { serie, .. }
            | Action::SerieDelete { serie, .. } => (SyncKind::Series, serie.clone()),
            Action::TagUpdate { tag, .. } => (SyncKind::Tags, tag.clone()),
            Action::ChannelAddTags { channel, .. } | Action::ChannelRemoveTags { channel, .. } => {
                (SyncKind::Channels, channel.clone())
            }
            Action::EpisodeWatched {
                serie,
                season,
                number,
                ..
            }
            | Action::EpisodeProgress {
                serie,
                season,
                number,
                ..
            } => (SyncKind::Episodes, episode_id(serie, *season, *number)),
            Action::BookWatched { book, .. }
            | Action::BookAddTags { book, .. }
            | Action::BookRemoveTags { book, .. }
            | Action::BookAddPeople { book, .. }
            | Action::BookRemovePeople { book, .. }
            | Action::BookSerie { book, .. }
            | Action::BookUpdate { book, .. }
            | Action::BookDelete { book, .. } => (SyncKind::Books, book.clone()),
            Action::TitleRating { kind, id, .. } => (SyncKind::Ratings, TitleRating::key(kind, id)),
            Action::PersonUpdate { person, .. } => (SyncKind::People, person.clone()),
        }
    }

    /// What the user sees in the list of changes waiting (the phone app's wording).
    pub fn describe(&self) -> String {
        match self {
            Action::MediaDelete { .. } => "Delete media".to_owned(),
            Action::MediaAddTags { tags, .. } => {
                format!("Add {} to media", plural(tags.len(), "tag", "tags"))
            }
            Action::MediaRemoveTags { tags, .. } => {
                format!("Remove {} from media", plural(tags.len(), "tag", "tags"))
            }
            Action::MediaAddPeople { people, .. } => {
                format!("Add {} to media", plural(people.len(), "person", "people"))
            }
            Action::MediaRemovePeople { people, .. } => format!(
                "Remove {} from media",
                plural(people.len(), "person", "people")
            ),
            Action::MediaAddSeries { series, .. } => {
                format!("Add media to {}", plural(series.len(), "album", "albums"))
            }
            Action::MediaRemoveSeries { series, .. } => format!(
                "Remove media from {}",
                plural(series.len(), "album", "albums")
            ),
            Action::MediaRename { .. } => "Rename media".to_owned(),
            Action::MediaDescription { .. } => "Change media description".to_owned(),
            Action::MediaCreated { .. } => "Change media date".to_owned(),
            Action::MediaLocation { .. } => "Change media location".to_owned(),
            Action::MediaMovie { .. } => "Set media movie".to_owned(),
            Action::MediaRemoveMovie { .. } => "Remove media from its movie".to_owned(),
            Action::MediaBook { .. } => "Set media book".to_owned(),
            Action::MediaRemoveBook { .. } => "Remove media from its book".to_owned(),
            Action::MediaRating { rating, .. } => format!("Rate media {rating}/10"),
            Action::MediaProgress { .. } => "Update media progress".to_owned(),
            Action::MovieWatched { date, .. } => if date.is_some() {
                "Mark movie as watched"
            } else {
                "Mark movie as unwatched"
            }
            .to_owned(),
            Action::MovieProgress { .. } => "Update movie progress".to_owned(),
            Action::EpisodeWatched { date, .. } => if date.is_some() {
                "Mark episode as watched"
            } else {
                "Mark episode as unwatched"
            }
            .to_owned(),
            Action::EpisodeProgress { .. } => "Update episode progress".to_owned(),
            Action::BookWatched { date, .. } => if date.is_some() {
                "Mark book as read"
            } else {
                "Mark book as unread"
            }
            .to_owned(),
            Action::BookAddTags { tags, .. } => {
                format!("Add {} to book", plural(tags.len(), "tag", "tags"))
            }
            Action::BookRemoveTags { tags, .. } => {
                format!("Remove {} from book", plural(tags.len(), "tag", "tags"))
            }
            Action::BookAddPeople { people, .. } => {
                format!("Add {} to book", plural(people.len(), "person", "people"))
            }
            Action::BookRemovePeople { people, .. } => format!(
                "Remove {} from book",
                plural(people.len(), "person", "people")
            ),
            Action::BookSerie { serie, .. } => if serie.is_some() {
                "Set book series"
            } else {
                "Remove book from its series"
            }
            .to_owned(),
            Action::TitleRating { kind, rating, .. } => {
                let title = match kind {
                    ElementType::Movie => "movie",
                    ElementType::Serie => "show",
                    ElementType::Book => "book",
                    _ => "item",
                };
                format!("Rate {title} {rating}/10")
            }
            Action::PersonUpdate { .. } => "Update person".to_owned(),
            Action::BookUpdate { .. } => "Update book".to_owned(),
            Action::MovieUpdate { .. } => "Update movie".to_owned(),
            Action::MovieAddTags { tags, .. } => {
                format!("Add {} to movie", plural(tags.len(), "tag", "tags"))
            }
            Action::MovieRemoveTags { tags, .. } => {
                format!("Remove {} from movie", plural(tags.len(), "tag", "tags"))
            }
            Action::MovieAddSeries { series, .. } => format!(
                "Add movie to {}",
                plural(series.len(), "collection", "collections")
            ),
            Action::MovieRemoveSeries { series, .. } => format!(
                "Remove movie from {}",
                plural(series.len(), "collection", "collections")
            ),
            Action::SerieUpdate { .. } => "Update series".to_owned(),
            Action::SerieAddTags { tags, .. } => {
                format!("Add {} to series", plural(tags.len(), "tag", "tags"))
            }
            Action::SerieRemoveTags { tags, .. } => {
                format!("Remove {} from series", plural(tags.len(), "tag", "tags"))
            }
            Action::TagUpdate { data, .. } => match &data.name {
                Some(name) if data.renames_only() => format!("Rename tag to \"{name}\""),
                _ => "Update tag details".to_owned(),
            },
            Action::MovieDelete { .. } => "Delete movie".to_owned(),
            Action::SerieDelete { .. } => "Delete series".to_owned(),
            Action::BookDelete { .. } => "Delete book".to_owned(),
            Action::ChannelAddTags { tags, .. } => {
                format!("Add {} to channel", plural(tags.len(), "tag", "tags"))
            }
            Action::ChannelRemoveTags { tags, .. } => {
                format!("Remove {} from channel", plural(tags.len(), "tag", "tags"))
            }
        }
    }

    /// Whether queuing `self` removes `older`, not sent yet: a newer value of the same
    /// field of the same item (setting a media's movie, or its book, replaces a removal
    /// of it), or anything on a media or a title `self` deletes (the title's rating and
    /// a show's episodes too; its medias deleted with it are the queue's to find, see
    /// [`crate::Mirror::queue`]). Additions and removals of
    /// relations are kept, in order, and so is a removal of a movie or a book: it
    /// applies only to the media's one, which a set waiting before it may be (set B,
    /// then remove B: alone, the removal would leave the movie the server has). A
    /// book's series replaces an older one only when it changes all it did
    /// ([`book_serie_replaces`]). An update of an item's values replaces an older one
    /// that only sets values it sets too ([`PersonChange`]): other names and links added
    /// or removed stay, in order.
    pub fn replaces(&self, older: &Action) -> bool {
        if let Some(title) = self.deleted_title() {
            return match older {
                Action::EpisodeWatched { serie, .. } | Action::EpisodeProgress { serie, .. } => {
                    title.is(SyncKind::Series, serie)
                }
                Action::TitleRating { kind, id, .. } => {
                    TitleRating::title_kind(kind).is_some_and(|kind| title.is(kind, id))
                }
                _ => {
                    let (kind, id) = older.target();
                    title.is(kind, &id)
                }
            };
        }
        if self.target() != older.target() {
            return false;
        }
        match self {
            Action::PersonUpdate { data, .. } => match older {
                Action::PersonUpdate { data: older, .. } => data.replaces(older),
                _ => false,
            },
            Action::BookUpdate { data, .. } => match older {
                Action::BookUpdate { data: older, .. } => data.replaces(older),
                _ => false,
            },
            Action::MovieUpdate { data, .. } => match older {
                Action::MovieUpdate { data: older, .. } => data.replaces(older),
                _ => false,
            },
            Action::SerieUpdate { data, .. } => match older {
                Action::SerieUpdate { data: older, .. } => data.replaces(older),
                _ => false,
            },
            Action::TagUpdate { data, .. } => match older {
                Action::TagUpdate { data: older, .. } => data.replaces(older),
                _ => false,
            },
            Action::BookSerie { serie, volume, .. } => match older {
                Action::BookSerie {
                    serie: older_serie,
                    volume: older_volume,
                    ..
                } => book_serie_replaces(
                    serie.is_some(),
                    volume.is_some(),
                    older_serie.is_some(),
                    older_volume.is_some(),
                ),
                _ => false,
            },
            Action::MediaDelete { .. } => true,
            Action::MediaRename { .. }
            | Action::MediaDescription { .. }
            | Action::MediaCreated { .. }
            | Action::MediaLocation { .. }
            | Action::MediaMovie { .. }
            | Action::MediaBook { .. }
            | Action::MediaRating { .. }
            | Action::MediaProgress { .. }
            | Action::MovieWatched { .. }
            | Action::MovieProgress { .. }
            | Action::EpisodeWatched { .. }
            | Action::EpisodeProgress { .. }
            | Action::BookWatched { .. }
            | Action::TitleRating { .. } => self.field() == older.field(),
            _ => false,
        }
    }

    /// The field it sets: its [`Self::name`], a removal of a movie or a book naming
    /// the setting of it.
    fn field(&self) -> &'static str {
        match self {
            Action::MediaRemoveMovie { .. } => "media.movie",
            Action::MediaRemoveBook { .. } => "media.book",
            _ => self.name(),
        }
    }

    /// The movie, show or book it deletes.
    pub(super) fn deleted_title(&self) -> Option<Title<'_>> {
        let (kind, id, medias) = match self {
            Action::MovieDelete {
                movie,
                delete_medias,
            } => (SyncKind::Movies, movie, delete_medias),
            Action::SerieDelete {
                serie,
                delete_medias,
            } => (SyncKind::Series, serie, delete_medias),
            Action::BookDelete {
                book,
                delete_medias,
            } => (SyncKind::Books, book, delete_medias),
            _ => return None,
        };
        Some(Title {
            kind,
            id,
            medias: *medias,
        })
    }

    /// Whether it changes which movie, series or book an item belongs to: what a
    /// title's deletion takes with it depends on it.
    pub(super) fn changes_links(&self) -> bool {
        matches!(
            self,
            Action::MediaAddSeries { .. }
                | Action::MediaRemoveSeries { .. }
                | Action::MediaMovie { .. }
                | Action::MediaRemoveMovie { .. }
                | Action::MediaBook { .. }
                | Action::MediaRemoveBook { .. }
                | Action::MovieAddSeries { .. }
                | Action::MovieRemoveSeries { .. }
                | Action::BookSerie { .. }
        )
    }

    /// Whether it puts a tag under another one, or at the root.
    pub(super) fn moves_tag(&self) -> bool {
        matches!(self, Action::TagUpdate { data, .. } if data.parent.is_some())
    }

    /// Whether it changes what the user watched (a media's progress or rating, a
    /// movie's, an episode's or a book's per-user fields).
    pub(super) fn is_viewing(&self) -> bool {
        matches!(
            self,
            Action::MediaProgress { .. }
                | Action::MediaRating { .. }
                | Action::MovieWatched { .. }
                | Action::MovieProgress { .. }
                | Action::EpisodeWatched { .. }
                | Action::EpisodeProgress { .. }
                | Action::BookWatched { .. }
        )
    }

    /// The change of a media sent with the server's update of medias: several medias
    /// with the same one go in one request. `None` for the actions sent otherwise.
    pub(super) fn media_update(&self) -> Option<MediaForUpdate> {
        let update = match self {
            Action::MediaAddTags { tags, .. } => MediaForUpdate {
                add_tags: Some(tags.clone()),
                ..Default::default()
            },
            Action::MediaRemoveTags { tags, .. } => MediaForUpdate {
                remove_tags: Some(tags.clone()),
                ..Default::default()
            },
            Action::MediaAddPeople { people, .. } => MediaForUpdate {
                add_people: Some(people.clone()),
                ..Default::default()
            },
            Action::MediaRemovePeople { people, .. } => MediaForUpdate {
                remove_people: Some(people.clone()),
                ..Default::default()
            },
            Action::MediaAddSeries { series, .. } => MediaForUpdate {
                add_series: Some(series.clone()),
                ..Default::default()
            },
            Action::MediaRemoveSeries { series, .. } => MediaForUpdate {
                remove_series: Some(series.clone()),
                ..Default::default()
            },
            Action::MediaRename { name, .. } => MediaForUpdate {
                name: Some(name.clone()),
                ..Default::default()
            },
            Action::MediaDescription { description, .. } => MediaForUpdate {
                description: Some(description.clone()),
                ..Default::default()
            },
            Action::MediaCreated { created, .. } => MediaForUpdate {
                created: Some(*created),
                ..Default::default()
            },
            // The server also reads `gps` ("lat, long"), into the same two fields.
            Action::MediaLocation { lat, long, .. } => MediaForUpdate {
                lat: Some(*lat),
                long: Some(*long),
                ..Default::default()
            },
            Action::MediaMovie { movie, .. } => MediaForUpdate {
                movie: Some(movie.clone()),
                ..Default::default()
            },
            Action::MediaRemoveMovie { movie, .. } => MediaForUpdate {
                remove_movie: Some(movie.clone()),
                ..Default::default()
            },
            Action::MediaBook { book, .. } => MediaForUpdate {
                book: Some(book.clone()),
                ..Default::default()
            },
            Action::MediaRemoveBook { book, .. } => MediaForUpdate {
                remove_book: Some(book.clone()),
                ..Default::default()
            },
            Action::MediaRating { rating, .. } => MediaForUpdate {
                rating: Some(*rating),
                ..Default::default()
            },
            _ => return None,
        };
        Some(update)
    }

    /// The change of a book sent with the server's update of a book (`PATCH`). `None`
    /// for the actions sent otherwise. Leaving a series is sent as an empty one.
    pub(super) fn book_update(&self) -> Option<BookForUpdate> {
        let update = match self {
            Action::BookAddTags { tags, .. } => BookForUpdate {
                add_tags: Some(tags.clone()),
                ..Default::default()
            },
            Action::BookRemoveTags { tags, .. } => BookForUpdate {
                remove_tags: Some(tags.clone()),
                ..Default::default()
            },
            Action::BookAddPeople { people, .. } => BookForUpdate {
                add_people: Some(people.clone()),
                ..Default::default()
            },
            Action::BookRemovePeople { people, .. } => BookForUpdate {
                remove_people: Some(people.clone()),
                ..Default::default()
            },
            Action::BookSerie { serie, volume, .. } => BookForUpdate {
                serie_ref: Some(serie.clone().unwrap_or_default()),
                volume: *volume,
                ..Default::default()
            },
            Action::BookUpdate { data, .. } => data.update(),
            _ => return None,
        };
        Some(update)
    }

    /// The change of a movie sent with the server's update of a movie (`PATCH`). `None`
    /// for the actions sent otherwise.
    pub(super) fn movie_update(&self) -> Option<MovieForUpdate> {
        Some(match self {
            Action::MovieUpdate { data, .. } => data.update(),
            Action::MovieAddTags { tags, .. } => MovieForUpdate {
                add_tags: Some(tags.clone()),
                ..Default::default()
            },
            Action::MovieRemoveTags { tags, .. } => MovieForUpdate {
                remove_tags: Some(tags.clone()),
                ..Default::default()
            },
            Action::MovieAddSeries { series, .. } => MovieForUpdate {
                add_series: Some(series.clone()),
                ..Default::default()
            },
            Action::MovieRemoveSeries { series, .. } => MovieForUpdate {
                remove_series: Some(series.clone()),
                ..Default::default()
            },
            _ => return None,
        })
    }

    /// The change of a show sent with the server's update of a series (`PATCH`), as
    /// typed. `None` for the actions sent otherwise.
    pub(super) fn serie_update(&self) -> Option<SerieForUpdate> {
        Some(match self {
            Action::SerieUpdate { data, .. } => data.update(),
            Action::SerieAddTags { tags, .. } => SerieForUpdate {
                add_tags: Some(tags.clone()),
                ..Default::default()
            },
            Action::SerieRemoveTags { tags, .. } => SerieForUpdate {
                remove_tags: Some(tags.clone()),
                ..Default::default()
            },
            _ => return None,
        })
    }

    /// Changes a media as the action does, and says how to undo it. Changing again
    /// what is already changed changes nothing: the server's version may have it.
    pub(super) fn apply_media(&self, media: &mut MediaItem) -> Option<Undo> {
        let relations = || -> Undo { Undo::Relations(RelationsUndo::default()) };
        let mut undo = match self {
            Action::MediaRename { name, .. } => {
                Undo::Name(std::mem::replace(&mut media.item.name, name.clone()))
            }
            Action::MediaDescription { description, .. } => {
                Undo::Description(media.item.description.replace(description.clone()))
            }
            Action::MediaCreated { created, .. } => {
                Undo::Created(media.item.created.replace(*created))
            }
            Action::MediaLocation { lat, long, .. } => Undo::Location {
                lat: media.item.lat.replace(*lat),
                long: media.item.long.replace(*long),
            },
            Action::MediaMovie { movie, .. } => {
                let relations = media.relations.get_or_insert_with(Default::default);
                Undo::Movies(relations.movies.replace(vec![movie.clone()]))
            }
            Action::MediaRemoveMovie { movie, .. } => {
                let relations = media.relations.get_or_insert_with(Default::default);
                Undo::Movies(take_if_has(&mut relations.movies, movie))
            }
            Action::MediaBook { book, .. } => {
                let relations = media.relations.get_or_insert_with(Default::default);
                Undo::Books(relations.books.replace(vec![book.clone()]))
            }
            Action::MediaRemoveBook { book, .. } => {
                let relations = media.relations.get_or_insert_with(Default::default);
                Undo::Books(take_if_has(&mut relations.books, book))
            }
            Action::MediaRating { rating, .. } => {
                Undo::Rating(media.item.rating.replace(f32::from(*rating)))
            }
            Action::MediaProgress { progress, .. } => Undo::MediaProgress(
                (media.item.progress).replace(usize::try_from(*progress).unwrap_or(usize::MAX)),
            ),
            Action::MediaAddTags { .. }
            | Action::MediaRemoveTags { .. }
            | Action::MediaAddPeople { .. }
            | Action::MediaRemovePeople { .. }
            | Action::MediaAddSeries { .. }
            | Action::MediaRemoveSeries { .. } => relations(),
            _ => return None,
        };
        if let Undo::Relations(undo) = &mut undo {
            let relations = media.relations.get_or_insert_with(Default::default);
            self.change_references(relations, undo);
            match self {
                Action::MediaAddSeries { series, .. } => add_series(relations, series, undo),
                Action::MediaRemoveSeries { series, .. } => {
                    remove_series(relations, undo, |stored| {
                        series.iter().any(|wanted| episode_matches(wanted, stored))
                    });
                }
                _ => {}
            }
        }
        Some(undo)
    }

    /// Adds or removes the tags or people of an item's relations, and notes in `undo`
    /// what it really did.
    fn change_references(&self, relations: &mut Relations, undo: &mut RelationsUndo) {
        match self {
            Action::MediaAddTags { tags, .. }
            | Action::BookAddTags { tags, .. }
            | Action::MovieAddTags { tags, .. }
            | Action::SerieAddTags { tags, .. } => {
                (undo.remove_tags, undo.restore_tags) = add_references(&mut relations.tags, tags);
            }
            Action::MediaRemoveTags { tags, .. }
            | Action::BookRemoveTags { tags, .. }
            | Action::MovieRemoveTags { tags, .. }
            | Action::SerieRemoveTags { tags, .. } => {
                undo.add_tags = remove_references(&mut relations.tags, tags);
            }
            Action::MediaAddPeople { people, .. } | Action::BookAddPeople { people, .. } => {
                (undo.remove_people, _) = add_references(&mut relations.people, people);
            }
            Action::MediaRemovePeople { people, .. } | Action::BookRemovePeople { people, .. } => {
                undo.add_people = remove_references(&mut relations.people, people);
                // A book's credits name its people too (with their roles): kept to put
                // back.
                if let Some(credits) = relations.people_details.as_mut() {
                    let (removed, kept) = (std::mem::take(credits).into_iter())
                        .partition(|credit| people.contains(&credit.person.id));
                    *credits = kept;
                    undo.add_credits = removed;
                }
            }
            _ => {}
        }
    }

    /// Changes a movie as the action does (at `at`, Unix ms: the progress's date), and
    /// says how to undo it.
    pub(super) fn apply_movie(
        &self,
        movie: &mut ItemWithRelations<Movie>,
        at: i64,
    ) -> Option<Undo> {
        let item = &mut movie.item;
        match self {
            Action::MovieWatched { date, .. } => {
                Some(Undo::Watched(std::mem::replace(&mut item.watched, *date)))
            }
            Action::MovieProgress { progress, .. } => Some(Undo::Progress {
                progress: item.progress.replace(*progress),
                modified: item.progress_modified.replace(at.max(0) as u64),
            }),
            Action::MovieUpdate { data, .. } => Some(Undo::Movie(data.apply(item))),
            Action::MovieAddTags { .. }
            | Action::MovieRemoveTags { .. }
            | Action::MovieAddSeries { .. }
            | Action::MovieRemoveSeries { .. } => {
                let mut undo = RelationsUndo::default();
                let relations = movie.relations.get_or_insert_with(Default::default);
                self.change_references(relations, &mut undo);
                match self {
                    Action::MovieAddSeries { series, .. } => {
                        add_series(relations, series, &mut undo);
                    }
                    // As the server removes them: the same season and episode.
                    Action::MovieRemoveSeries { series, .. } => {
                        remove_series(relations, &mut undo, |stored| {
                            series.iter().any(|wanted| {
                                (&wanted.id, wanted.season, wanted.episode)
                                    == (&stored.id, stored.season, stored.episode)
                            })
                        });
                    }
                    _ => {}
                }
                Some(Undo::Relations(undo))
            }
            _ => None,
        }
    }

    /// Changes a show as the action does, like [`Self::apply_movie`].
    pub(super) fn apply_serie(&self, serie: &mut ItemWithRelations<Serie>) -> Option<Undo> {
        match self {
            Action::SerieUpdate { data, .. } => Some(Undo::Show(data.apply(&mut serie.item))),
            Action::SerieAddTags { .. } | Action::SerieRemoveTags { .. } => {
                let mut undo = RelationsUndo::default();
                let relations = serie.relations.get_or_insert_with(Default::default);
                self.change_references(relations, &mut undo);
                Some(Undo::Relations(undo))
            }
            _ => None,
        }
    }

    /// Changes a tag as the action does, like [`Self::apply_person`]: its path, and its
    /// descendants', follow apart ([`super::items::repath`]).
    pub(super) fn apply_tag(&self, tag: &mut Tag, keys: Option<&LibraryKeys>) -> Option<Undo> {
        match self {
            Action::TagUpdate { data, .. } => Some(Undo::Tag(data.apply(tag, keys))),
            _ => None,
        }
    }

    /// Changes a channel as the action does, like [`Self::apply_movie`].
    pub(super) fn apply_channel(&self, channel: &mut Channel) -> Option<Undo> {
        let same = |stored: &String, wanted: &String| stored == wanted;
        let (mut added, mut removed) = (Vec::new(), Vec::new());
        match self {
            Action::ChannelAddTags { tags, .. } => {
                added = add(&mut channel.tags, &Some(tags.clone()), same);
            }
            Action::ChannelRemoveTags { tags, .. } => {
                removed = remove(&mut channel.tags, &Some(tags.clone()), same);
            }
            _ => return None,
        }
        Some(Undo::Channel { added, removed })
    }

    /// Changes a book as the action does, like [`Self::apply_movie`]. Its series is
    /// the book's own field (`serie_ref`, the copy's relations follow it at the next
    /// read from the server).
    pub(super) fn apply_book(&self, book: &mut ItemWithRelations<Book>) -> Option<Undo> {
        match self {
            Action::BookWatched { date, .. } => Some(Undo::Watched(std::mem::replace(
                &mut book.item.watched,
                *date,
            ))),
            Action::BookSerie { serie, volume, .. } => {
                let undo = Undo::Serie {
                    serie: book.item.serie_ref.clone(),
                    volume: book.item.volume,
                    chapter: book.item.chapter,
                };
                book.item.serie_ref = serie.clone();
                if serie.is_none() {
                    book.item.volume = None;
                    book.item.chapter = None;
                } else if volume.is_some() {
                    book.item.volume = *volume;
                }
                Some(undo)
            }
            Action::BookUpdate { data, .. } => Some(Undo::Book(data.apply(&mut book.item))),
            Action::BookAddTags { .. }
            | Action::BookRemoveTags { .. }
            | Action::BookAddPeople { .. }
            | Action::BookRemovePeople { .. } => {
                let mut undo = RelationsUndo::default();
                let relations = book.relations.get_or_insert_with(Default::default);
                self.change_references(relations, &mut undo);
                Some(Undo::Relations(undo))
            }
            _ => None,
        }
    }

    /// Sets a title's rating as the action does, like [`Self::apply_movie`].
    pub(super) fn apply_rating(&self, stored: &mut TitleRating) -> Option<Undo> {
        match self {
            Action::TitleRating { rating, .. } => Some(Undo::Rating(Some(std::mem::replace(
                &mut stored.rating,
                f64::from(*rating),
            ) as f32))),
            _ => None,
        }
    }

    /// The rating a [`Action::TitleRating`] makes, for a title the copy has none of
    /// (the server has none, or the copy has not read it yet): undone, it goes
    /// ([`Undo::Rating`] `None`).
    pub(super) fn new_rating(&self) -> Option<TitleRating> {
        match self {
            Action::TitleRating { kind, id, rating } => Some(TitleRating {
                id: TitleRating::key(kind, id),
                kind: kind.clone(),
                title: id.clone(),
                rating: f64::from(*rating),
                modified: 0,
            }),
            _ => None,
        }
    }

    /// Changes a person as the action does, like [`Self::apply_movie`]; `keys` are an
    /// encrypted library's, when unlocked ([`PersonChange::apply`]).
    pub(super) fn apply_person(
        &self,
        person: &mut Person,
        keys: Option<&LibraryKeys>,
    ) -> Option<Undo> {
        match self {
            Action::PersonUpdate { data, .. } => Some(Undo::Person(data.apply(person, keys))),
            _ => None,
        }
    }

    /// Changes an episode as the action does, like [`Self::apply_movie`].
    pub(super) fn apply_episode(&self, episode: &mut Episode, at: i64) -> Option<Undo> {
        match self {
            Action::EpisodeWatched { date, .. } => Some(Undo::Watched(std::mem::replace(
                &mut episode.watched,
                *date,
            ))),
            Action::EpisodeProgress { progress, .. } => Some(Undo::Progress {
                progress: episode.progress.replace(*progress),
                modified: episode.progress_modified.replace(at.max(0) as u64),
            }),
            _ => None,
        }
    }
}

/// Whether `wanted` (an entry of a removal) names `stored`: the same series, and the
/// same season and episode when it gives them.
fn episode_matches(wanted: &FileEpisode, stored: &FileEpisode) -> bool {
    wanted.id == stored.id
        && (wanted.season.is_none() || wanted.season == stored.season)
        && (wanted.episode.is_none() || wanted.episode == stored.episode)
}

/// Adds a media or a movie to `series`, but those it is in; notes them in `undo`.
fn add_series(relations: &mut Relations, series: &[FileEpisode], undo: &mut RelationsUndo) {
    let list = relations.series.get_or_insert_with(Vec::new);
    for serie in series {
        if !list.contains(serie) {
            list.push(serie.clone());
            undo.remove_series.push(serie.clone());
        }
    }
}

/// Removes a media or a movie from the series `removed` picks; notes them in `undo`.
fn remove_series(
    relations: &mut Relations,
    undo: &mut RelationsUndo,
    removed: impl Fn(&FileEpisode) -> bool,
) {
    let list = relations.series.get_or_insert_with(Vec::new);
    (undo.add_series, *list) = std::mem::take(list).into_iter().partition(removed);
}

/// Adds the references not there yet, and makes a person's the one a model scored (a
/// model's score validated: the reference added has no model); returns the ids
/// added and the model's references replaced.
fn add_references(
    list: &mut Option<Vec<MediaItemReference>>,
    added: &[MediaItemReference],
) -> (Vec<String>, Vec<MediaItemReference>) {
    if added.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let list = list.get_or_insert_with(Vec::new);
    let (mut ids, mut replaced) = (Vec::new(), Vec::new());
    for reference in added {
        match list.iter_mut().find(|r| r.id == reference.id) {
            None => {
                list.push(reference.clone());
                ids.push(reference.id.clone());
            }
            Some(stored) if stored.model.is_some() && reference.model.is_none() => {
                replaced.push(std::mem::replace(stored, reference.clone()));
            }
            Some(_) => {}
        }
    }
    (ids, replaced)
}

/// Puts back the references `replaced` (by [`add_references`]) in place of those with
/// their ids.
fn restore_references(list: &mut Option<Vec<MediaItemReference>>, replaced: &[MediaItemReference]) {
    let Some(list) = list else {
        return;
    };
    for reference in replaced {
        if let Some(stored) = list.iter_mut().find(|r| r.id == reference.id) {
            *stored = reference.clone();
        }
    }
}

/// Removes the references with these ids; returns those removed.
fn remove_references(
    list: &mut Option<Vec<MediaItemReference>>,
    ids: &[String],
) -> Vec<MediaItemReference> {
    let Some(list) = list else {
        return Vec::new();
    };
    let (removed, kept) = std::mem::take(list)
        .into_iter()
        .partition(|r| ids.contains(&r.id));
    *list = kept;
    removed
}

/// What discarding an action puts back: the media it deleted, or the values it
/// replaced (the relations it really added or removed).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "camelCase")]
pub(super) enum Undo {
    Media {
        media: Box<MediaItem>,
    },
    Relations(RelationsUndo),
    Name(String),
    Description(Option<String>),
    Created(Option<i64>),
    Location {
        lat: Option<f64>,
        long: Option<f64>,
    },
    Movies(Option<Vec<String>>),
    Books(Option<Vec<String>>),
    Rating(Option<f32>),
    MediaProgress(Option<usize>),
    Watched(Option<i64>),
    Progress {
        progress: Option<u64>,
        modified: Option<u64>,
    },
    /// A book's series and its place in it.
    Serie {
        serie: Option<String>,
        volume: Option<f64>,
        chapter: Option<f64>,
    },
    /// A person's values and other names and links as they were.
    Person(PersonUndo),
    /// A book's values as they were.
    Book(BookUndo),
    /// A movie's values as they were.
    Movie(MovieUndo),
    /// A show's values as they were.
    Show(SerieUndo),
    /// A tag's name, parent, other names and other ids as they were.
    Tag(TagUndo),
    /// The tags really added to a channel, or removed from it.
    Channel {
        added: Vec<String>,
        removed: Vec<String>,
    },
    /// What a title's deletion took or unlinked.
    Title(Box<TitleUndo>),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct RelationsUndo {
    add_tags: Vec<MediaItemReference>,
    remove_tags: Vec<String>,
    /// A model's scores the tags added replaced (validated): put back as they were.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    restore_tags: Vec<MediaItemReference>,
    add_people: Vec<MediaItemReference>,
    remove_people: Vec<String>,
    add_series: Vec<FileEpisode>,
    remove_series: Vec<FileEpisode>,
    /// A book's credits removed with their people.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    add_credits: Vec<PersonWithRoles>,
}

/// Whether a book's series action (setting one, with a volume or not, or removing it)
/// replaces an older one waiting: only when it changes all the older one did. A
/// removal clears everything; a series set keeps the volume without one, and never
/// clears the chapter, so it does not replace a removal (removed, then set to B: B
/// alone would leave the old volume and chapter on the server) nor a set volume.
fn book_serie_replaces(
    sets: bool,
    with_volume: bool,
    older_sets: bool,
    older_volume: bool,
) -> bool {
    !sets || (older_sets && (with_volume || !older_volume))
}

impl RelationsUndo {
    /// Puts back the tags, people and series.
    fn undo(self, relations: &mut Relations) {
        if !self.add_series.is_empty() || !self.remove_series.is_empty() {
            let series = relations.series.get_or_insert_with(Vec::new);
            for serie in &self.add_series {
                if !series.contains(serie) {
                    series.push(serie.clone());
                }
            }
            series.retain(|s| !self.remove_series.contains(s));
        }
        add_references(&mut relations.tags, &self.add_tags);
        remove_references(&mut relations.tags, &self.remove_tags);
        restore_references(&mut relations.tags, &self.restore_tags);
        add_references(&mut relations.people, &self.add_people);
        remove_references(&mut relations.people, &self.remove_people);
        if !self.add_credits.is_empty() {
            let credits = relations.people_details.get_or_insert_with(Vec::new);
            for credit in &self.add_credits {
                if !credits.iter().any(|c| c.person.id == credit.person.id) {
                    credits.push(credit.clone());
                }
            }
        }
    }
}

impl Undo {
    pub(super) fn to_json(&self) -> Option<serde_json::Value> {
        serde_json::to_value(self).ok()
    }

    pub(super) fn from_json(value: &serde_json::Value) -> Option<Undo> {
        serde_json::from_value(value.clone()).ok()
    }

    /// Whether it is of what the user watched (or a media's rating): a field the server
    /// keeps per user.
    pub(super) fn is_viewing(&self) -> bool {
        matches!(
            self,
            Undo::MediaProgress(_) | Undo::Rating(_) | Undo::Watched(_) | Undo::Progress { .. }
        )
    }

    /// Whether it is of the relations of an item of `kind` (a title's deletion also
    /// takes a book out of its series, a field of its own).
    pub(super) fn is_relations(&self, kind: SyncKind) -> bool {
        match self {
            Undo::Relations(_) | Undo::Movies(_) | Undo::Books(_) => true,
            Undo::Title(_) => kind != SyncKind::Books,
            _ => false,
        }
    }

    /// What a title's deletion keeps.
    pub(super) fn title(value: Option<&serde_json::Value>) -> Option<TitleUndo> {
        match Undo::from_json(value?)? {
            Undo::Title(undo) => Some(*undo),
            _ => None,
        }
    }

    /// Puts back in a media what an action changed (not a deleted media: see
    /// [`Undo::Media`]).
    pub(super) fn undo_media(self, media: &mut MediaItem) {
        match self {
            Undo::Name(name) => media.item.name = name,
            Undo::Description(description) => media.item.description = description,
            Undo::Created(created) => media.item.created = created,
            Undo::Location { lat, long } => {
                media.item.lat = lat;
                media.item.long = long;
            }
            Undo::Movies(movies) => {
                media.relations.get_or_insert_with(Default::default).movies = movies;
            }
            Undo::Books(books) => {
                media.relations.get_or_insert_with(Default::default).books = books;
            }
            Undo::Rating(rating) => media.item.rating = rating,
            Undo::MediaProgress(progress) => media.item.progress = progress,
            Undo::Relations(undo) => {
                undo.undo(media.relations.get_or_insert_with(Default::default));
            }
            _ => {}
        }
    }

    pub(super) fn undo_movie(self, movie: &mut ItemWithRelations<Movie>) {
        match self {
            Undo::Watched(date) => movie.item.watched = date,
            Undo::Progress { progress, modified } => {
                movie.item.progress = progress;
                movie.item.progress_modified = modified;
            }
            Undo::Movie(undo) => undo.undo(&mut movie.item),
            Undo::Relations(undo) => {
                undo.undo(movie.relations.get_or_insert_with(Default::default));
            }
            _ => {}
        }
    }

    pub(super) fn undo_serie(self, serie: &mut ItemWithRelations<Serie>) {
        match self {
            Undo::Show(undo) => undo.undo(&mut serie.item),
            Undo::Relations(undo) => {
                undo.undo(serie.relations.get_or_insert_with(Default::default));
            }
            _ => {}
        }
    }

    pub(super) fn undo_tag(self, tag: &mut Tag) {
        if let Undo::Tag(undo) = self {
            undo.undo(tag);
        }
    }

    pub(super) fn undo_channel(self, channel: &mut Channel) {
        if let Undo::Channel { added, removed } = self {
            put_back(&mut channel.tags, removed, &added, true);
        }
    }

    pub(super) fn undo_book(self, book: &mut ItemWithRelations<Book>) {
        match self {
            Undo::Watched(date) => book.item.watched = date,
            Undo::Serie {
                serie,
                volume,
                chapter,
            } => {
                book.item.serie_ref = serie;
                book.item.volume = volume;
                book.item.chapter = chapter;
            }
            Undo::Relations(undo) => {
                undo.undo(book.relations.get_or_insert_with(Default::default));
            }
            Undo::Book(undo) => undo.undo(&mut book.item),
            _ => {}
        }
    }

    pub(super) fn undo_person(self, person: &mut Person) {
        if let Undo::Person(undo) = self {
            undo.undo(person);
        }
    }

    pub(super) fn undo_episode(self, episode: &mut Episode) {
        match self {
            Undo::Watched(date) => episode.watched = date,
            Undo::Progress { progress, modified } => {
                episode.progress = progress;
                episode.progress_modified = modified;
            }
            _ => {}
        }
    }
}

/// What [`rebase`] found: the medias left out for a deletion waiting, with its id, and
/// each other action's undo against what the server sent (to keep once written).
#[derive(Default)]
pub(super) struct Rebased {
    pub(super) left_out: Vec<(i64, MediaItem)>,
    /// What each title's deletion waiting took of it whole: the title, its episodes, the
    /// medias deleted with it.
    pub(super) taken: Vec<(i64, Changes)>,
    pub(super) undos: Vec<RebasedUndo>,
}

/// An action's undo against what the server sent: its id, its item, the undo.
pub(super) type RebasedUndo = (i64, SyncKind, String, Undo);

/// Applies the actions waiting in `library` (in queue order) to what the server sent,
/// which does not have them yet: a media whose deletion waits is left out, the other
/// changes are made again. Waiting and failed actions both count. Returns the medias
/// left out, with the id of their deletion (what discarding it would put back), what the
/// titles' deletions took, and the actions' undo against what the server sent. The
/// paths of tags are left to [`super::items::repath`].
pub(super) fn rebase<'a>(
    actions: impl IntoIterator<Item = &'a QueuedAction>,
    library: &str,
    changes: &mut Changes,
    keys: Option<&LibraryKeys>,
) -> Rebased {
    let actions: Vec<&QueuedAction> = (actions.into_iter())
        .filter(|a| a.library == library)
        .collect();
    let mut rebased = Rebased::default();
    if actions.is_empty() {
        return rebased;
    }
    let deleted: HashMap<&str, i64> = (actions.iter())
        .filter_map(|a| match &a.action {
            Action::MediaDelete { media } => Some((media.as_str(), a.id)),
            _ => None,
        })
        .collect();
    for media in std::mem::take(&mut changes.medias) {
        match deleted.get(media.item.id.as_str()) {
            Some(id) => rebased.left_out.push((*id, media)),
            None => changes.medias.push(media),
        }
    }
    for queued in actions {
        if let Some(title) = queued.action.deleted_title() {
            let sent = changes.keys();
            let taken = take(changes, &title);
            // An item it held that is not the title's any more: held no longer.
            let held = Undo::title(queued.undo.as_ref()).unwrap_or_default();
            let mut undos: HashMap<_, _> = (held.keys().into_iter())
                .filter(|key| sent.contains(key))
                .map(|key| (key, TitleUndo::default()))
                .collect();
            for key in taken.gone.keys() {
                undos.remove(&key);
            }
            undos.extend((taken.unlinked.split().into_iter()).map(|(key, unlinked)| {
                let gone = Changes::default();
                (key, TitleUndo { gone, unlinked })
            }));
            rebased.taken.push((queued.id, taken.gone));
            for ((kind, id), undo) in undos {
                (rebased.undos).push((queued.id, kind, id, Undo::Title(Box::new(undo))));
            }
            continue;
        }
        let (kind, id) = queued.action.target();
        let undo = of_kind!(kind, T => (T::list_mut(changes).iter_mut())
            .find(|item| item.key() == id)
            .and_then(|item| item.apply(&queued.action, queued.created, keys)));
        if let Some(undo) = undo {
            rebased.undos.push((queued.id, kind, id, undo));
        }
    }
    rebased
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ItemWithRelations;
    use crate::types::Relations;
    use crate::types::media::Media;
    use crate::types::person::PersonType;
    use rs_plugin_common_interfaces::url::RsLink;

    fn media(id: &str, tags: &[&str]) -> MediaItem {
        ItemWithRelations {
            item: Media {
                id: id.into(),
                name: format!("{id}.jpg"),
                ..Default::default()
            },
            relations: Some(Relations {
                tags: Some(
                    (tags.iter())
                        .map(|t| MediaItemReference {
                            id: (*t).into(),
                            conf: None,
                            model: None,
                        })
                        .collect(),
                ),
                ..Default::default()
            }),
        }
    }

    fn tag_ids(media: &MediaItem) -> Vec<&str> {
        let relations = media.relations.as_ref().unwrap();
        (relations.tags.iter().flatten())
            .map(|t| t.id.as_str())
            .collect()
    }

    fn queued(id: i64, action: Action) -> QueuedAction {
        QueuedAction {
            id,
            library: "lib".into(),
            action,
            status: ActionStatus::Pending,
            attempts: 0,
            created: 1000,
            attempted: None,
            error: None,
            undo: None,
        }
    }

    fn reference(id: &str) -> MediaItemReference {
        MediaItemReference {
            id: id.into(),
            conf: None,
            model: None,
        }
    }

    #[test]
    fn keeps_the_phone_apps_names_in_json() {
        let action = Action::EpisodeWatched {
            serie: "show".into(),
            season: 1,
            number: 2,
            date: Some(5),
        };
        let json = serde_json::to_value(&action).unwrap();
        assert_eq!(json["type"], "episode.watched");
        assert_eq!(json["type"], action.name());
        assert_eq!(serde_json::from_value::<Action>(json).unwrap(), action);
        assert_eq!(action.target(), (SyncKind::Episodes, "showx1x2".into()));
    }

    #[test]
    fn a_change_and_its_undo_leave_a_media_as_it_was() {
        let before = media("m1", &["a", "b"]);
        let actions = [
            Action::MediaAddTags {
                media: "m1".into(),
                tags: vec![reference("b"), reference("c")],
            },
            Action::MediaRemoveTags {
                media: "m1".into(),
                tags: vec!["a".into(), "z".into()],
            },
            Action::MediaRename {
                media: "m1".into(),
                name: "new".into(),
            },
            Action::MediaRating {
                media: "m1".into(),
                rating: 8,
            },
            Action::MediaDescription {
                media: "m1".into(),
                description: "At the beach".into(),
            },
            Action::MediaCreated {
                media: "m1".into(),
                created: 1_700_000_000_000,
            },
            Action::MediaLocation {
                media: "m1".into(),
                lat: 48.8566,
                long: 2.3522,
            },
            Action::MediaMovie {
                media: "m1".into(),
                movie: "film".into(),
            },
            Action::MediaBook {
                media: "m1".into(),
                book: "novel".into(),
            },
            Action::MediaAddSeries {
                media: "m1".into(),
                series: vec![FileEpisode {
                    id: "album".into(),
                    season: None,
                    episode: None,
                    episode_to: None,
                }],
            },
        ];
        for action in actions {
            let mut media = before.clone();
            let undo = action.apply_media(&mut media).unwrap();
            assert_ne!(media, before, "{action:?} changes the media");
            // Applied again (the server's version has it): nothing more.
            let again = media.clone();
            action.apply_media(&mut media);
            assert_eq!(media, again);
            Undo::from_json(&undo.to_json().unwrap())
                .unwrap()
                .undo_media(&mut media);
            // A list made empty is the list that was not there; a tag put back comes
            // last.
            let relations = media.relations.as_mut().unwrap();
            relations.series = relations.series.take().filter(|s| !s.is_empty());
            if let Some(tags) = relations.tags.as_mut() {
                tags.sort_by(|a, b| a.id.cmp(&b.id));
            }
            assert_eq!(media, before, "{action:?} undone");
        }
    }

    #[test]
    fn removes_the_media_s_movie_or_book_only() {
        let mut media = media("m1", &[]);
        let relations = media.relations.get_or_insert_with(Default::default);
        relations.movies = Some(vec!["film".into()]);
        relations.books = Some(vec!["novel".into()]);
        let before = media.clone();

        // Another movie: nothing changes.
        Action::MediaRemoveMovie {
            media: "m1".into(),
            movie: "other".into(),
        }
        .apply_media(&mut media);
        assert_eq!(media, before);

        let undo_movie = Action::MediaRemoveMovie {
            media: "m1".into(),
            movie: "film".into(),
        }
        .apply_media(&mut media)
        .unwrap();
        let undo_book = Action::MediaRemoveBook {
            media: "m1".into(),
            book: "novel".into(),
        }
        .apply_media(&mut media)
        .unwrap();
        let relations = media.relations.as_ref().unwrap();
        assert_eq!((&relations.movies, &relations.books), (&None, &None));

        Undo::from_json(&undo_book.to_json().unwrap())
            .unwrap()
            .undo_media(&mut media);
        undo_movie.undo_media(&mut media);
        assert_eq!(media, before);
    }

    #[test]
    fn adding_and_removing_tags_keeps_the_others() {
        let mut media = media("m1", &["a"]);
        Action::MediaAddTags {
            media: "m1".into(),
            tags: vec![reference("b")],
        }
        .apply_media(&mut media);
        assert_eq!(tag_ids(&media), ["a", "b"]);
        let undo = Action::MediaRemoveTags {
            media: "m1".into(),
            tags: vec!["a".into()],
        }
        .apply_media(&mut media)
        .unwrap();
        assert_eq!(tag_ids(&media), ["b"]);
        undo.undo_media(&mut media);
        assert_eq!(tag_ids(&media), ["b", "a"]);
    }

    #[test]
    fn replaces_a_newer_value_of_the_same_field_only() {
        let rename = |name: &str| Action::MediaRename {
            media: "m1".into(),
            name: name.into(),
        };
        let tags = Action::MediaAddTags {
            media: "m1".into(),
            tags: vec![reference("a")],
        };
        assert!(rename("b").replaces(&rename("a")));
        let movie = |movie: &str| Action::MediaMovie {
            media: "m1".into(),
            movie: movie.into(),
        };
        assert!(movie("b").replaces(&movie("a")));
        assert!(!movie("b").replaces(&rename("a")));
        // Setting a movie replaces its removal; a removal, applying to the media's
        // movie only, waits after the set it may undo.
        let no_movie = Action::MediaRemoveMovie {
            media: "m1".into(),
            movie: "a".into(),
        };
        assert!(movie("b").replaces(&no_movie) && !no_movie.replaces(&movie("a")));
        assert!(!no_movie.replaces(&no_movie));
        let place = Action::MediaLocation {
            media: "m1".into(),
            lat: 1.,
            long: 2.,
        };
        assert!(place.replaces(&place) && !place.replaces(&movie("a")));
        assert!(!rename("b").replaces(&tags));
        assert!(!tags.replaces(&tags));
        let delete = Action::MediaDelete { media: "m1".into() };
        assert!(delete.replaces(&tags) && delete.replaces(&rename("a")));
        let other = Action::MediaDelete { media: "m2".into() };
        assert!(!other.replaces(&tags));
    }

    #[test]
    fn rebase_drops_deleted_medias_and_makes_the_changes_again() {
        let mut changes = Changes {
            medias: vec![media("m1", &["a"]), media("m2", &[])],
            movies: vec![ItemWithRelations {
                item: Movie {
                    id: "film".into(),
                    watched: Some(1),
                    ..Default::default()
                },
                relations: None,
            }],
            ..Default::default()
        };
        let mut other_library = queued(9, Action::MediaDelete { media: "m2".into() });
        other_library.library = "other".into();
        let actions = [
            queued(1, Action::MediaDelete { media: "m1".into() }),
            queued(
                2,
                Action::MediaAddTags {
                    media: "m2".into(),
                    tags: vec![reference("b")],
                },
            ),
            queued(
                3,
                Action::MovieWatched {
                    movie: "film".into(),
                    date: None,
                },
            ),
            other_library,
        ];
        let rebased = rebase(&actions, "lib", &mut changes, None);
        let left_out = rebased.left_out;
        let undone: Vec<i64> = rebased.undos.iter().map(|u| u.0).collect();
        assert_eq!(undone, [2, 3]);
        assert_eq!(left_out.len(), 1);
        assert_eq!((left_out[0].0, left_out[0].1.item.id.as_str()), (1, "m1"));
        assert_eq!(changes.medias.len(), 1);
        assert_eq!(tag_ids(&changes.medias[0]), ["b"]);
        assert_eq!(changes.movies[0].item.watched, None);
    }

    fn person_update(data: PersonChange) -> Action {
        Action::PersonUpdate {
            person: "alice".into(),
            data: Box::new(data),
        }
    }

    fn link(platform: &str, id: &str) -> RsLink {
        RsLink {
            platform: platform.into(),
            id: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_person_s_update_keeps_the_phone_apps_payload() {
        let action = person_update(PersonChange {
            name: Some("Alicia".into()),
            add_alts: Some(vec!["Al".into()]),
            kind: Some(PersonType::Actor),
            add_social_url: Some("https://example.com/alice".into()),
            ..Default::default()
        });
        let json = serde_json::to_value(&action).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"type": "person.update", "person": "alice", "data": {
                "name": "Alicia", "addAlts": ["Al"], "type": "Actor",
                "addSocialUrl": "https://example.com/alice"}})
        );
        assert_eq!(serde_json::from_value::<Action>(json).unwrap(), action);
        assert_eq!(action.target(), (SyncKind::People, "alice".into()));
        assert_eq!(action.describe(), "Update person");
        // The server's update reads the same names.
        let Action::PersonUpdate { data, .. } = &action else {
            unreachable!()
        };
        let sent = serde_json::to_value(data.update()).unwrap();
        assert_eq!(sent["addAlts"], serde_json::json!(["Al"]));
        assert_eq!(sent["addSocialUrl"], "https://example.com/alice");
    }

    #[test]
    fn a_person_s_update_and_its_undo_leave_the_person_as_it_was() {
        let before = Person {
            id: "alice".into(),
            name: "Alice".into(),
            alt: Some(vec!["Ally".into(), "A.".into()]),
            socials: Some(vec![link("instagram", "alice")]),
            tags: Some(vec!["family".into(), "work".into()]),
            ..Default::default()
        };
        let mut person = before.clone();
        let action = person_update(PersonChange {
            name: Some("Alicia".into()),
            add_alts: Some(vec!["Al".into(), "Ally".into()]),
            remove_alts: Some(vec!["A.".into()]),
            bio: Some("An actress.".into()),
            birthday: Some(1_000),
            country: Some("FR".into()),
            add_socials: Some(vec![link("x", "alicia")]),
            remove_socials: Some(vec![link("instagram", "alice")]),
            // Only the server reads it.
            add_social_url: Some("https://example.com".into()),
            add_tags: Some(vec!["family".into(), "friends".into()]),
            remove_tags: Some(vec!["work".into(), "nobody-s".into()]),
            ..Default::default()
        });
        let undo = action.apply_person(&mut person, None).unwrap();
        assert_eq!(person.tags, Some(vec!["family".into(), "friends".into()]));
        assert_eq!(person.name, "Alicia");
        assert_eq!(person.alt, Some(vec!["Ally".into(), "Al".into()]));
        assert_eq!(person.socials, Some(vec![link("x", "alicia")]));
        assert_eq!(
            (person.birthday, person.country.as_deref()),
            (Some(1_000), Some("FR"))
        );
        // Applied again (the server's version has it): nothing more.
        let again = person.clone();
        action.apply_person(&mut person, None);
        assert_eq!(person, again);
        Undo::from_json(&undo.to_json().unwrap())
            .unwrap()
            .undo_person(&mut person);
        assert_eq!(person, before);

        // All its other names replaced, then one added.
        let replace = person_update(PersonChange {
            alt: Some(vec!["B".into()]),
            add_alts: Some(vec!["C".into()]),
            ..Default::default()
        });
        replace.apply_person(&mut person, None);
        assert_eq!(person.alt, Some(vec!["B".into(), "C".into()]));
    }

    #[test]
    fn a_person_s_tags_go_as_ids_and_wait_in_order() {
        let tag = |add: &[&str], remove: &[&str]| {
            let list = |ids: &[&str]| {
                (!ids.is_empty()).then(|| ids.iter().map(|id| (*id).to_owned()).collect())
            };
            person_update(PersonChange {
                add_tags: list(add),
                remove_tags: list(remove),
                ..Default::default()
            })
        };
        let add = tag(&["family"], &[]);
        assert_eq!(
            serde_json::to_value(&add).unwrap(),
            serde_json::json!({"type": "person.update", "person": "alice",
                "data": {"addTags": ["family"]}})
        );
        let remove = tag(&[], &["family"]);
        let Action::PersonUpdate { data, .. } = &remove else {
            panic!("an update");
        };
        assert_eq!(data.update().remove_tags, Some(vec!["family".to_owned()]));
        // A tag taken off never drops the one waiting that gives it.
        assert!(!remove.replaces(&add));
        assert!(!tag(&["work"], &[]).replaces(&add));

        // An undo an older version of the app kept says nothing of tags.
        let mut person = Person {
            id: "alice".into(),
            tags: Some(vec!["family".into()]),
            ..Default::default()
        };
        let undo = person_update(PersonChange {
            bio: Some("New".into()),
            ..Default::default()
        })
        .apply_person(&mut person, None)
        .unwrap();
        let mut old = undo.to_json().unwrap();
        let kept = old["value"].as_object_mut().unwrap();
        for tags in ["addedTags", "removedTags"] {
            assert!(kept.remove(tags).is_some(), "{kept:?}");
        }
        Undo::from_json(&old).unwrap().undo_person(&mut person);
        assert_eq!(
            (person.bio, person.tags),
            (None, Some(vec!["family".into()]))
        );
    }

    #[test]
    fn an_encrypted_person_s_names_and_links_match_by_their_text() {
        let keys = LibraryKeys::of_passphrase("lib", "secret");
        let encrypt = |text: &str| keys.write_first_text(text).unwrap();
        let mut person = Person {
            id: "alice".into(),
            alt: Some(vec![encrypt("Al"), encrypt("Ally")]),
            socials: Some(vec![link(&encrypt("instagram"), &encrypt("alice"))]),
            ..Default::default()
        };
        person_update(PersonChange {
            add_alts: Some(vec!["Al".into()]),
            remove_alts: Some(vec!["Ally".into()]),
            remove_socials: Some(vec![link("instagram", "alice")]),
            ..Default::default()
        })
        .apply_person(&mut person, Some(&keys));
        let alts = person.alt.unwrap();
        assert_eq!(alts.len(), 1, "added once, removed by its text");
        assert_eq!(keys.read_first_text(&alts[0]).as_deref(), Some("Al"));
        assert_eq!(person.socials, Some(Vec::new()));
    }

    #[test]
    fn a_person_s_update_replaces_an_older_one_of_values_it_sets_too() {
        let values = |name: Option<&str>, bio: Option<&str>| {
            person_update(PersonChange {
                name: name.map(Into::into),
                bio: bio.map(Into::into),
                ..Default::default()
            })
        };
        assert!(values(Some("B"), None).replaces(&values(Some("A"), None)));
        assert!(values(Some("B"), Some("b")).replaces(&values(Some("A"), None)));
        // The older one's bio would be lost.
        assert!(!values(Some("B"), None).replaces(&values(Some("A"), Some("a"))));
        // Other names added or removed stay, in order.
        let add = person_update(PersonChange {
            add_alts: Some(vec!["Al".into()]),
            ..Default::default()
        });
        assert!(!add.replaces(&add));
        assert!(!values(Some("B"), None).replaces(&add));
        assert!(add.replaces(&values(None, None)));
        let pasted = person_update(PersonChange {
            name: Some("B".into()),
            add_social_url: Some("https://example.com".into()),
            ..Default::default()
        });
        assert!(!values(Some("C"), None).replaces(&pasted));
        // Another person, or another action: kept.
        let other = Action::PersonUpdate {
            person: "bob".into(),
            data: Box::new(PersonChange {
                name: Some("C".into()),
                ..Default::default()
            }),
        };
        assert!(!other.replaces(&values(Some("A"), None)));
    }
}
