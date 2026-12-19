//! The user's changes kept until the server has them: what each one is, what it changes
//! in the copy, and what discarding it puts back. Port of the phone app's action queue
//! (`redseat-gallery` `packages/core/src/types/action-queue.ts` and
//! `src/services/action-queue.ts`). The queue itself (storage, sending) is in `queue.rs`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::store::{Changes, SyncKind, TitleRating};
use crate::crypto::Key;
use crate::library::MediaItem;
use crate::types::book::{Book, BookForUpdate, BookType};
use crate::types::element_type::ElementType;
use crate::types::episode::Episode;
use crate::types::media::{FileEpisode, MediaForUpdate, MediaItemReference};
use crate::types::movie::Movie;
use crate::types::person::{Person, PersonForUpdate, PersonType, PersonWithRoles};
use crate::types::{ItemWithRelations, Relations};
use rs_plugin_common_interfaces::Gender;
use rs_plugin_common_interfaces::url::RsLink;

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
    /// Changes a person: its name, other names, type, bio, dates, gender, country and
    /// links ([`PersonChange`]), sent as the server's person update (`PATCH`, the
    /// admin role). `data`, as the phone app's payload.
    #[serde(rename = "person.update")]
    PersonUpdate {
        person: String,
        data: Box<PersonChange>,
    },
    /// Changes a book: its name, type, place in its series, year, description,
    /// language and ISBN ([`BookChange`]), sent as the server's book update (`PATCH`,
    /// the admin role).
    #[serde(rename = "book.update")]
    BookUpdate { book: String, data: Box<BookChange> },
}

/// What an [`Action::BookUpdate`] changes: the fields of the server's
/// [`BookForUpdate`] the apps edit, under the same names in JSON. Only the set fields
/// change: the server cannot clear one (an empty description or language is how one
/// goes). Its series is [`Action::BookSerie`]'s.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<BookType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isbn13: Option<String>,
}

impl BookChange {
    /// Whether it changes nothing.
    pub fn is_empty(&self) -> bool {
        *self == BookChange::default()
    }

    /// The values it sets, in the order of [`BookField::ALL`].
    fn values(&self) -> [bool; 8] {
        [
            self.name.is_some(),
            self.kind.is_some(),
            self.volume.is_some(),
            self.chapter.is_some(),
            self.year.is_some(),
            self.overview.is_some(),
            self.lang.is_some(),
            self.isbn13.is_some(),
        ]
    }

    /// Whether it replaces `older`, waiting for the same book: it sets each value
    /// `older` sets.
    fn replaces(&self, older: &BookChange) -> bool {
        (older.values().iter().zip(self.values())).all(|(older, newer)| !older || newer)
    }

    /// The server's update with these fields.
    pub fn update(&self) -> BookForUpdate {
        BookForUpdate {
            name: self.name.clone(),
            kind: self.kind.clone(),
            volume: self.volume,
            chapter: self.chapter,
            year: self.year,
            overview: self.overview.clone(),
            lang: self.lang.clone(),
            isbn13: self.isbn13.clone(),
            ..Default::default()
        }
    }

    /// Changes a book as the server does, and says how to undo it: the values it
    /// set, as they were.
    fn apply(&self, book: &mut Book) -> BookUndo {
        let undo = BookUndo {
            before: Box::new(book.clone()),
            values: (BookField::ALL.into_iter())
                .zip(self.values())
                .filter_map(|(field, set)| set.then_some(field))
                .collect(),
        };
        if let Some(name) = &self.name {
            book.name = name.clone();
        }
        if let Some(kind) = &self.kind {
            book.kind = Some(kind.clone());
        }
        if let Some(volume) = self.volume {
            book.volume = Some(volume);
        }
        if let Some(chapter) = self.chapter {
            book.chapter = Some(chapter);
        }
        if let Some(year) = self.year {
            book.year = Some(year);
        }
        if let Some(overview) = &self.overview {
            book.overview = Some(overview.clone());
        }
        if let Some(lang) = &self.lang {
            book.lang = Some(lang.clone());
        }
        if let Some(isbn13) = &self.isbn13 {
            book.isbn13 = Some(isbn13.clone());
        }
        undo
    }
}

/// A value a book's update sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum BookField {
    Name,
    Type,
    Volume,
    Chapter,
    Year,
    Overview,
    Lang,
    Isbn13,
}

impl BookField {
    /// In the order of [`BookChange::values`].
    const ALL: [BookField; 8] = [
        BookField::Name,
        BookField::Type,
        BookField::Volume,
        BookField::Chapter,
        BookField::Year,
        BookField::Overview,
        BookField::Lang,
        BookField::Isbn13,
    ];

    /// Puts `from`'s value of this field in `to`.
    fn copy(self, from: &Book, to: &mut Book) {
        match self {
            BookField::Name => to.name = from.name.clone(),
            BookField::Type => to.kind = from.kind.clone(),
            BookField::Volume => to.volume = from.volume,
            BookField::Chapter => to.chapter = from.chapter,
            BookField::Year => to.year = from.year,
            BookField::Overview => to.overview = from.overview.clone(),
            BookField::Lang => to.lang = from.lang.clone(),
            BookField::Isbn13 => to.isbn13 = from.isbn13.clone(),
        }
    }
}

/// What discarding a book's update puts back: the values it set, as they were
/// (`before`, the book before it: only its `values` are put back, so another change
/// meanwhile never comes back through it).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct BookUndo {
    before: Box<Book>,
    values: Vec<BookField>,
}

/// What an [`Action::PersonUpdate`] changes: the fields of the server's
/// [`PersonForUpdate`] the apps edit, under the same names in JSON. Only the set fields
/// change. The server applies `alt` (all the other names), then `add_alts`, then
/// `remove_alts`; `add_socials`, then `remove_socials` (a link matches when it is the
/// same in every field).
///
/// `add_social_url` is a URL pasted by the user: the server's URL plugins read it into
/// a link, so the copy cannot show it before the server answers (its answer, or its
/// event, brings the link). A date of 0 is how the phone app clears one: the server
/// cannot clear a field.
///
/// In an encrypted library the names (`name`, the other names) and the links' platform
/// and id are kept as typed in the copy and encrypted when sent, like a media's name;
/// one to remove is sent as the server keeps it, and one the person has already is not
/// added again. A pasted URL is read by the server first, then its link is encrypted
/// and added. The bio is sent as typed: the web app keeps it in clear.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// All its other names, replacing those it has.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_alts: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_alts: Option<Vec<String>>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<PersonType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bio: Option<String>,
    /// Unix ms; 0 clears it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub birthday: Option<i64>,
    /// Unix ms; 0 clears it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub death: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gender: Option<Gender>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_socials: Option<Vec<RsLink>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_socials: Option<Vec<RsLink>>,
    /// A URL the server's plugins read into a link to add.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_social_url: Option<String>,
}

impl PersonChange {
    /// Whether it changes nothing.
    pub fn is_empty(&self) -> bool {
        *self == PersonChange::default()
    }

    /// Whether it adds or removes other names or links (or reads a URL into one):
    /// changes that apply to what the person has, kept in order.
    fn changes_lists(&self) -> bool {
        self.add_alts.is_some()
            || self.remove_alts.is_some()
            || self.add_socials.is_some()
            || self.remove_socials.is_some()
            || self.add_social_url.is_some()
    }

    /// The values it sets, by field.
    fn values(&self) -> [bool; 8] {
        [
            self.name.is_some(),
            self.alt.is_some(),
            self.kind.is_some(),
            self.bio.is_some(),
            self.birthday.is_some(),
            self.death.is_some(),
            self.gender.is_some(),
            self.country.is_some(),
        ]
    }

    /// Whether it replaces `older`, waiting for the same person: `older` only sets
    /// values (no other names or links added or removed), and this sets each of them
    /// too. A newer `alt` replaces every other name, so it also covers an older one.
    fn replaces(&self, older: &PersonChange) -> bool {
        !older.changes_lists()
            && (older.values().iter().zip(self.values())).all(|(older, newer)| !older || newer)
    }

    /// The server's update with these fields, as typed (see [`Self`] for an encrypted
    /// library).
    pub fn update(&self) -> PersonForUpdate {
        PersonForUpdate {
            name: self.name.clone(),
            alt: self.alt.clone(),
            add_alts: self.add_alts.clone(),
            remove_alts: self.remove_alts.clone(),
            kind: self.kind.clone(),
            bio: self.bio.clone(),
            birthday: self.birthday,
            death: self.death,
            gender: self.gender.clone(),
            country: self.country.clone(),
            add_socials: self.add_socials.clone(),
            remove_socials: self.remove_socials.clone(),
            add_social_url: self.add_social_url.clone(),
            ..Default::default()
        }
    }

    /// The fields whose value it sets.
    fn fields(&self) -> Vec<PersonField> {
        (PersonField::ALL.into_iter())
            .zip(self.values())
            .filter_map(|(field, set)| set.then_some(field))
            .collect()
    }

    /// Changes a person as the server does (a pasted URL aside: only the server reads
    /// it), and says how to undo it. With `key` (an encrypted library), a name or a
    /// link removed or added matches the copy's encrypted ones by their text.
    pub(super) fn apply(&self, person: &mut Person, key: Option<&Key>) -> PersonUndo {
        let mut undo = PersonUndo {
            before: Box::new(person.clone()),
            values: self.fields(),
            ..Default::default()
        };
        if let Some(name) = &self.name {
            person.name = name.clone();
        }
        if let Some(kind) = &self.kind {
            person.kind = Some(kind.clone());
        }
        if let Some(bio) = &self.bio {
            person.bio = Some(bio.clone());
        }
        if let Some(birthday) = self.birthday {
            person.birthday = Some(birthday);
        }
        if let Some(death) = self.death {
            person.death = Some(death);
        }
        if let Some(gender) = &self.gender {
            person.gender = Some(gender.clone());
        }
        if let Some(country) = &self.country {
            person.country = Some(country.clone());
        }
        if let Some(alt) = &self.alt {
            person.alt = Some(alt.clone());
        }
        if let Some(added) = &self.add_alts {
            let alts = person.alt.get_or_insert_with(Vec::new);
            for alt in added {
                if !alts.iter().any(|stored| same_text(key, stored, alt)) {
                    alts.push(alt.clone());
                    undo.added_alts.push(alt.clone());
                }
            }
        }
        if let (Some(removed), Some(alts)) = (&self.remove_alts, person.alt.as_mut()) {
            let (gone, kept) = (std::mem::take(alts).into_iter())
                .partition(|stored| removed.iter().any(|alt| same_text(key, stored, alt)));
            *alts = kept;
            undo.removed_alts = gone;
        }
        if let Some(added) = &self.add_socials {
            let socials = person.socials.get_or_insert_with(Vec::new);
            for link in added {
                if !socials.iter().any(|stored| same_link(key, stored, link)) {
                    socials.push(link.clone());
                    undo.added_socials.push(link.clone());
                }
            }
        }
        if let (Some(removed), Some(socials)) = (&self.remove_socials, person.socials.as_mut()) {
            let (gone, kept) = (std::mem::take(socials).into_iter())
                .partition(|stored| removed.iter().any(|link| same_link(key, stored, link)));
            *socials = kept;
            undo.removed_socials = gone;
        }
        undo
    }
}

/// A value a person's update sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum PersonField {
    Name,
    Alt,
    Type,
    Bio,
    Birthday,
    Death,
    Gender,
    Country,
}

impl PersonField {
    /// In the order of [`PersonChange::values`].
    const ALL: [PersonField; 8] = [
        PersonField::Name,
        PersonField::Alt,
        PersonField::Type,
        PersonField::Bio,
        PersonField::Birthday,
        PersonField::Death,
        PersonField::Gender,
        PersonField::Country,
    ];

    /// Puts `from`'s value of this field in `to`.
    fn copy(self, from: &Person, to: &mut Person) {
        match self {
            PersonField::Name => to.name = from.name.clone(),
            PersonField::Alt => to.alt = from.alt.clone(),
            PersonField::Type => to.kind = from.kind.clone(),
            PersonField::Bio => to.bio = from.bio.clone(),
            PersonField::Birthday => to.birthday = from.birthday,
            PersonField::Death => to.death = from.death,
            PersonField::Gender => to.gender = from.gender.clone(),
            PersonField::Country => to.country = from.country.clone(),
        }
    }
}

/// What discarding a person's update puts back, like a media's: the values it set,
/// as they were (`before`, the person before it: only its `values` are put back, so
/// another update replaced meanwhile never comes back through it), and the other
/// names and links it really added or removed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct PersonUndo {
    before: Box<Person>,
    values: Vec<PersonField>,
    pub(super) added_alts: Vec<String>,
    removed_alts: Vec<String>,
    pub(super) added_socials: Vec<RsLink>,
    removed_socials: Vec<RsLink>,
}

impl PersonUndo {
    /// Puts back what the update changed, in the reverse of its order.
    fn undo(self, person: &mut Person) {
        if !self.removed_socials.is_empty() || !self.added_socials.is_empty() {
            let socials = person.socials.get_or_insert_with(Vec::new);
            for link in self.removed_socials {
                if !socials.contains(&link) {
                    socials.push(link);
                }
            }
            socials.retain(|link| !self.added_socials.contains(link));
        }
        if !self.removed_alts.is_empty() || !self.added_alts.is_empty() {
            let alts = person.alt.get_or_insert_with(Vec::new);
            for alt in self.removed_alts {
                if !alts.contains(&alt) {
                    alts.push(alt);
                }
            }
            alts.retain(|alt| !self.added_alts.contains(alt));
        }
        for field in self.values {
            field.copy(&self.before, person);
        }
        // A list it made, left empty: as it was.
        if self.before.alt.is_none() && person.alt.as_ref().is_some_and(Vec::is_empty) {
            person.alt = None;
        }
        if self.before.socials.is_none() && person.socials.as_ref().is_some_and(Vec::is_empty) {
            person.socials = None;
        }
    }

    /// Takes the values of an older update it replaces (one that only sets values):
    /// discarding it then gives what was before them both.
    pub(super) fn keep_older(&mut self, older: PersonUndo) {
        for field in older.values {
            field.copy(&older.before, &mut self.before);
            if !self.values.contains(&field) {
                self.values.push(field);
            }
        }
    }
}

/// Whether `stored` (as the copy keeps it: encrypted in an encrypted library, unless
/// typed here) is the text `wanted`.
pub(super) fn same_text(key: Option<&Key>, stored: &str, wanted: &str) -> bool {
    stored == wanted
        || key.is_some_and(|key| {
            redseat_crypto::decrypt_text(key, stored).is_ok_and(|clear| clear == wanted)
        })
}

/// Whether `stored` is the link `wanted`, its platform and id compared as texts
/// ([`same_text`]).
pub(super) fn same_link(key: Option<&Key>, stored: &RsLink, wanted: &RsLink) -> bool {
    stored == wanted
        || (stored.kind == wanted.kind
            && stored.file == wanted.file
            && stored.user == wanted.user
            && stored.plugin == wanted.plugin
            && same_text(key, &stored.platform, &wanted.platform)
            && same_text(key, &stored.id, &wanted.id))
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
            Action::MovieWatched { movie, .. } | Action::MovieProgress { movie, .. } => {
                (SyncKind::Movies, movie.clone())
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
            | Action::BookUpdate { book, .. } => (SyncKind::Books, book.clone()),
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
        }
    }

    /// Whether queuing `self` removes `older`, not sent yet: a newer value of the same
    /// field of the same item (setting a media's movie, or its book, replaces a removal
    /// of it), or anything on a media `self` deletes. Additions and removals of
    /// relations are kept, in order, and so is a removal of a movie or a book: it
    /// applies only to the media's one, which a set waiting before it may be (set B,
    /// then remove B: alone, the removal would leave the movie the server has). A
    /// book's series replaces an older one only when it changes all it did
    /// ([`book_serie_replaces`]). A person's update replaces an older one that only
    /// sets values it sets too ([`PersonChange`]): other names and links added or
    /// removed stay, in order.
    pub fn replaces(&self, older: &Action) -> bool {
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

    /// Whether it changes what the user watched (a media's progress, a movie's, an
    /// episode's or a book's per-user fields).
    pub(super) fn is_viewing(&self) -> bool {
        matches!(
            self,
            Action::MediaProgress { .. }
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
                Action::MediaAddSeries { series, .. } => {
                    let list = relations.series.get_or_insert_with(Vec::new);
                    for serie in series {
                        if !list.contains(serie) {
                            list.push(serie.clone());
                            undo.remove_series.push(serie.clone());
                        }
                    }
                }
                Action::MediaRemoveSeries { series, .. } => {
                    let list = relations.series.get_or_insert_with(Vec::new);
                    let (removed, kept) = (std::mem::take(list).into_iter())
                        .partition(|stored| series.iter().any(|s| episode_matches(s, stored)));
                    *list = kept;
                    undo.add_series = removed;
                }
                _ => {}
            }
        }
        Some(undo)
    }

    /// Adds or removes the tags or people of a media's or a book's relations, and
    /// notes in `undo` what it really did.
    fn change_references(&self, relations: &mut Relations, undo: &mut RelationsUndo) {
        match self {
            Action::MediaAddTags { tags, .. } | Action::BookAddTags { tags, .. } => {
                (undo.remove_tags, undo.restore_tags) = add_references(&mut relations.tags, tags);
            }
            Action::MediaRemoveTags { tags, .. } | Action::BookRemoveTags { tags, .. } => {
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
    pub(super) fn apply_movie(&self, movie: &mut Movie, at: i64) -> Option<Undo> {
        match self {
            Action::MovieWatched { date, .. } => {
                Some(Undo::Watched(std::mem::replace(&mut movie.watched, *date)))
            }
            Action::MovieProgress { progress, .. } => Some(Undo::Progress {
                progress: movie.progress.replace(*progress),
                modified: movie.progress_modified.replace(at.max(0) as u64),
            }),
            _ => None,
        }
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

    /// Changes a person as the action does, like [`Self::apply_movie`]; `key` is an
    /// encrypted library's text key, when set ([`PersonChange::apply`]).
    pub(super) fn apply_person(&self, person: &mut Person, key: Option<&Key>) -> Option<Undo> {
        match self {
            Action::PersonUpdate { data, .. } => Some(Undo::Person(data.apply(person, key))),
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// Puts back the tags and people.
    fn undo_references(&self, relations: &mut Relations) {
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
                let relations = media.relations.get_or_insert_with(Default::default);
                undo.undo_references(relations);
                if !undo.add_series.is_empty() || !undo.remove_series.is_empty() {
                    let series = relations.series.get_or_insert_with(Vec::new);
                    for serie in undo.add_series {
                        if !series.contains(&serie) {
                            series.push(serie);
                        }
                    }
                    series.retain(|s| !undo.remove_series.contains(s));
                }
            }
            _ => {}
        }
    }

    pub(super) fn undo_movie(self, movie: &mut Movie) {
        match self {
            Undo::Watched(date) => movie.watched = date,
            Undo::Progress { progress, modified } => {
                movie.progress = progress;
                movie.progress_modified = modified;
            }
            _ => {}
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
                undo.undo_references(book.relations.get_or_insert_with(Default::default));
            }
            Undo::Book(undo) => {
                for field in undo.values {
                    field.copy(&undo.before, &mut book.item);
                }
            }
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
    pub(super) undos: Vec<RebasedUndo>,
}

/// An action's undo against what the server sent: its id, its item, the undo.
pub(super) type RebasedUndo = (i64, SyncKind, String, Undo);

/// Applies the actions waiting in `library` (in queue order) to what the server sent,
/// which does not have them yet: a media whose deletion waits is left out, the other
/// changes are made again. Waiting and failed actions both count. Returns the medias
/// left out, with the id of their deletion (what discarding it would put back), and
/// the other actions' undo against what the server sent.
pub(super) fn rebase<'a>(
    actions: impl IntoIterator<Item = &'a QueuedAction>,
    library: &str,
    changes: &mut Changes,
    key: Option<&Key>,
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
        let (kind, id) = queued.action.target();
        let undo = match kind {
            SyncKind::Medias => (changes.medias.iter_mut())
                .find(|m| m.item.id == id)
                .and_then(|media| queued.action.apply_media(media)),
            SyncKind::Movies => (changes.movies.iter_mut())
                .find(|m| m.item.id == id)
                .and_then(|movie| queued.action.apply_movie(&mut movie.item, queued.created)),
            SyncKind::Episodes => (changes.episodes.iter_mut())
                .find(|e| e.id() == id)
                .and_then(|episode| queued.action.apply_episode(episode, queued.created)),
            SyncKind::Books => (changes.books.iter_mut())
                .find(|b| b.item.id == id)
                .and_then(|book| queued.action.apply_book(book)),
            SyncKind::Ratings => (changes.ratings.iter_mut())
                .find(|r| r.id == id)
                .and_then(|rating| queued.action.apply_rating(rating)),
            SyncKind::People => (changes.people.iter_mut())
                .find(|p| p.id == id)
                .and_then(|person| queued.action.apply_person(person, key)),
            _ => None,
        };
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
            ..Default::default()
        });
        let undo = action.apply_person(&mut person, None).unwrap();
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
    fn an_encrypted_person_s_names_and_links_match_by_their_text() {
        let key = redseat_crypto::derive_text_key("secret");
        let encrypt = |text: &str| redseat_crypto::encrypt_text(&key, text).unwrap();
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
        .apply_person(&mut person, Some(&key));
        let alts = person.alt.unwrap();
        assert_eq!(alts.len(), 1, "added once, removed by its text");
        assert_eq!(redseat_crypto::decrypt_text(&key, &alts[0]).unwrap(), "Al");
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
