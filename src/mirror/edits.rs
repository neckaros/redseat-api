//! What the update actions change: the values of a movie, a show, a book, a person or a
//! tag an edit form sets ([`MovieChange`], [`SerieChange`], [`BookChange`],
//! [`PersonChange`], [`TagChange`]), how they change the item in the copy, and how that
//! is undone: value by value, so another change made meanwhile stays.

use redseat_crypto::v2::ItemType;
use serde::{Deserialize, Serialize};

use crate::library_keys::LibraryKeys;
use crate::types::book::{Book, BookForUpdate, BookType};
use crate::types::movie::{Movie, MovieForUpdate, MovieStatus};
use crate::types::other_ids::OtherIds;
use crate::types::person::{Person, PersonForUpdate, PersonType};
use crate::types::serie::{Serie, SerieForUpdate, SerieStatus, SerieType};
use crate::types::tag::{Tag, TagForUpdate};
use rs_plugin_common_interfaces::Gender;
use rs_plugin_common_interfaces::url::RsLink;

/// A value an update sets: puts back in `to` the value `from` has.
pub(super) trait Field<T>: Copy + PartialEq {
    fn copy(self, from: &T, to: &mut T);
}

/// What discarding an update puts back: the values it set, as they were (`before`, the
/// item before it: only its `values` are put back, so another change meanwhile never
/// comes back through it).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ValuesUndo<T, F> {
    before: Box<T>,
    values: Vec<F>,
}

impl<T: Clone, F: Field<T>> ValuesUndo<T, F> {
    fn new(before: &T, values: Vec<F>) -> Self {
        ValuesUndo {
            before: Box::new(before.clone()),
            values,
        }
    }

    pub(super) fn undo(self, item: &mut T) {
        for field in self.values {
            field.copy(&self.before, item);
        }
    }
}

/// The values of a change, each a field of the same name of its item: their names
/// (`$field`, kept in the queue), which ones it sets, setting them, putting one back.
macro_rules! values {
    ($change:ident of $item:ident, $field:ident { $($name:ident => $variant:ident),* $(,)? }) => {
        /// A value the update sets.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub(super) enum $field {
            $($variant),*
        }

        impl Field<$item> for $field {
            fn copy(self, from: &$item, to: &mut $item) {
                match self {
                    $($field::$variant => to.$name = from.$name.clone()),*
                }
            }
        }

        impl $change {
            /// Whether it changes nothing.
            pub fn is_empty(&self) -> bool {
                *self == $change::default()
            }

            /// The values it sets.
            fn fields(&self) -> Vec<$field> {
                let mut fields = Vec::new();
                $(if self.$name.is_some() {
                    fields.push($field::$variant);
                })*
                fields
            }

            /// Whether it sets each value `older` sets.
            fn covers(&self, older: &$change) -> bool {
                let fields = self.fields();
                older.fields().iter().all(|field| fields.contains(field))
            }

            /// Sets its values.
            fn set(&self, item: &mut $item) {
                $(if let Some(value) = &self.$name {
                    item.$name = value.clone().into();
                })*
            }
        }
    };
}

/// What an [`Action::MovieUpdate`](super::Action::MovieUpdate) changes: the fields of
/// the server's [`MovieForUpdate`] the apps edit, under the phone app's names in JSON.
/// Only the set fields change: the server cannot clear one (an empty text is how one
/// goes). Its tags and collections have actions of their own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovieChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The server keeps it as any JSON value; the apps write a text.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<MovieStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// Its original title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Unix ms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub airdate: Option<i64>,
    /// Unix ms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digitalairdate: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<u32>,
    /// 0 to 10.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imdb_rating: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imdb_votes: Option<u64>,
    /// 0 to 10.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trakt_rating: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trakt_votes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imdb: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmdb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trakt: Option<u64>,
}

values!(MovieChange of Movie, MovieField {
    name => Name,
    kind => Type,
    status => Status,
    year => Year,
    overview => Overview,
    lang => Lang,
    original => Original,
    country => Country,
    airdate => Airdate,
    digitalairdate => Digitalairdate,
    duration => Duration,
    imdb_rating => ImdbRating,
    imdb_votes => ImdbVotes,
    trakt_rating => TraktRating,
    trakt_votes => TraktVotes,
    imdb => Imdb,
    slug => Slug,
    tmdb => Tmdb,
    trakt => Trakt,
});

pub(super) type MovieUndo = ValuesUndo<Movie, MovieField>;

impl MovieChange {
    /// Whether it replaces `older`, waiting for the same movie: it sets each value
    /// `older` sets.
    pub(super) fn replaces(&self, older: &MovieChange) -> bool {
        self.covers(older)
    }

    /// The server's update with these fields.
    pub fn update(&self) -> MovieForUpdate {
        MovieForUpdate {
            name: self.name.clone(),
            kind: self.kind.clone(),
            status: self.status.clone(),
            year: self.year.map(u32::from),
            overview: self.overview.clone(),
            lang: self.lang.clone(),
            original: self.original.clone(),
            country: self.country.clone(),
            airdate: self.airdate,
            digitalairdate: self.digitalairdate,
            duration: self.duration,
            imdb_rating: self.imdb_rating,
            imdb_votes: self.imdb_votes,
            trakt_rating: self.trakt_rating,
            trakt_votes: self.trakt_votes,
            imdb: self.imdb.clone(),
            slug: self.slug.clone(),
            tmdb: self.tmdb,
            trakt: self.trakt,
            ..Default::default()
        }
    }

    /// Changes a movie as the server does, and says how to undo it.
    pub(super) fn apply(&self, movie: &mut Movie) -> MovieUndo {
        let undo = ValuesUndo::new(movie, self.fields());
        self.set(movie);
        undo
    }
}

/// What an [`Action::SerieUpdate`](super::Action::SerieUpdate) changes: the fields of
/// the server's [`SerieForUpdate`] the apps edit, under the phone app's names in JSON.
/// Only the set fields change, as for a movie ([`MovieChange`]). Its tags have actions
/// of their own.
///
/// In an encrypted library its name and its other names are kept as typed in the copy
/// and encrypted when sent, like a person's.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SerieChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// All its other names, replacing those it has.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt: Option<Vec<String>>,
    /// All its ids in other sources (`source:id`), replacing those it has.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub otherids: Option<OtherIds>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<SerieType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<SerieStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    /// The address of its trailer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trailer: Option<String>,
    /// 0 to 10.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imdb_rating: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imdb_votes: Option<u64>,
    /// 0 to 10.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trakt_rating: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trakt_votes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imdb: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmdb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trakt: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tvdb: Option<u64>,
}

values!(SerieChange of Serie, SerieField {
    name => Name,
    alt => Alt,
    otherids => Otherids,
    kind => Type,
    status => Status,
    year => Year,
    trailer => Trailer,
    imdb_rating => ImdbRating,
    imdb_votes => ImdbVotes,
    trakt_rating => TraktRating,
    trakt_votes => TraktVotes,
    imdb => Imdb,
    slug => Slug,
    tmdb => Tmdb,
    trakt => Trakt,
    tvdb => Tvdb,
});

pub(super) type SerieUndo = ValuesUndo<Serie, SerieField>;

impl SerieChange {
    /// Whether it replaces `older`, waiting for the same show: it sets each value
    /// `older` sets.
    pub(super) fn replaces(&self, older: &SerieChange) -> bool {
        self.covers(older)
    }

    /// The server's update with these fields, as typed (see [`Self`] for an encrypted
    /// library). The server takes the other ids as the JSON text of their list.
    pub fn update(&self) -> SerieForUpdate {
        SerieForUpdate {
            name: self.name.clone(),
            alt: self.alt.clone(),
            otherids: (self.otherids.as_ref())
                .map(|ids| serde_json::Value::from(ids.as_slice().to_vec()).to_string()),
            kind: self.kind.clone().map(String::from),
            status: self.status.clone(),
            year: self.year,
            trailer: self.trailer.clone(),
            imdb_rating: self.imdb_rating,
            imdb_votes: self.imdb_votes,
            trakt_rating: self.trakt_rating,
            trakt_votes: self.trakt_votes,
            imdb: self.imdb.clone(),
            slug: self.slug.clone(),
            tmdb: self.tmdb,
            trakt: self.trakt,
            tvdb: self.tvdb,
            ..Default::default()
        }
    }

    /// Changes a show as the server does, and says how to undo it.
    pub(super) fn apply(&self, serie: &mut Serie) -> SerieUndo {
        let undo = ValuesUndo::new(serie, self.fields());
        self.set(serie);
        undo
    }
}

/// What an [`Action::BookUpdate`](super::Action::BookUpdate) changes: the fields of the
/// server's [`BookForUpdate`] the apps edit, under the same names in JSON. Only the set
/// fields change: the server cannot clear one (an empty description or language is how
/// one goes). Its series is [`Action::BookSerie`](super::Action::BookSerie)'s.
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
    /// When it was published, in Unix ms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub airdate: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// Its original title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isbn13: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openlibrary_edition_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openlibrary_work_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub google_books_volume_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asin: Option<String>,
    /// All its ids in other sources (`source:id`), replacing those it has.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub otherids: Option<OtherIds>,
}

values!(BookChange of Book, BookField {
    name => Name,
    kind => Type,
    volume => Volume,
    chapter => Chapter,
    year => Year,
    airdate => Airdate,
    overview => Overview,
    pages => Pages,
    lang => Lang,
    original => Original,
    isbn13 => Isbn13,
    openlibrary_edition_id => OpenlibraryEditionId,
    openlibrary_work_id => OpenlibraryWorkId,
    google_books_volume_id => GoogleBooksVolumeId,
    asin => Asin,
    otherids => Otherids,
});

pub(super) type BookUndo = ValuesUndo<Book, BookField>;

impl BookChange {
    /// Whether it replaces `older`, waiting for the same book: it sets each value
    /// `older` sets.
    pub(super) fn replaces(&self, older: &BookChange) -> bool {
        self.covers(older)
    }

    /// The server's update with these fields.
    pub fn update(&self) -> BookForUpdate {
        BookForUpdate {
            name: self.name.clone(),
            kind: self.kind.clone(),
            volume: self.volume,
            chapter: self.chapter,
            year: self.year,
            airdate: self.airdate,
            overview: self.overview.clone(),
            pages: self.pages,
            lang: self.lang.clone(),
            original: self.original.clone(),
            isbn13: self.isbn13.clone(),
            openlibrary_edition_id: self.openlibrary_edition_id.clone(),
            openlibrary_work_id: self.openlibrary_work_id.clone(),
            google_books_volume_id: self.google_books_volume_id.clone(),
            asin: self.asin.clone(),
            otherids: self.otherids.clone(),
            ..Default::default()
        }
    }

    /// Changes a book as the server does, and says how to undo it.
    pub(super) fn apply(&self, book: &mut Book) -> BookUndo {
        let undo = ValuesUndo::new(book, self.fields());
        self.set(book);
        undo
    }
}

/// What an [`Action::PersonUpdate`](super::Action::PersonUpdate) changes: the fields of
/// the server's [`PersonForUpdate`] the apps edit, under the same names in JSON. Only
/// the set fields change. The server applies `alt` (all the other names), then
/// `add_alts`, then `remove_alts`; `add_socials`, then `remove_socials` (a link matches
/// when it is the same in every field).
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
///
/// `add_tags`, then `remove_tags`: ids of the library's tags the person has. The medias
/// they are on are found by them, and are not changed.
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
    pub imdb: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmdb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trakt: Option<u64>,
    /// All its ids in other sources (`source:id`), replacing those it has.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub otherids: Option<OtherIds>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_socials: Option<Vec<RsLink>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_socials: Option<Vec<RsLink>>,
    /// A URL the server's plugins read into a link to add.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_social_url: Option<String>,
    /// Tag ids.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_tags: Option<Vec<String>>,
    /// Tag ids.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_tags: Option<Vec<String>>,
}

values!(PersonChange of Person, PersonField {
    name => Name,
    alt => Alt,
    kind => Type,
    bio => Bio,
    birthday => Birthday,
    death => Death,
    gender => Gender,
    country => Country,
    imdb => Imdb,
    slug => Slug,
    tmdb => Tmdb,
    trakt => Trakt,
    otherids => Otherids,
});

impl PersonChange {
    /// Whether it adds or removes other names, links or tags (or reads a URL into a link):
    /// changes that apply to what the person has, kept in order.
    fn changes_lists(&self) -> bool {
        self.add_alts.is_some()
            || self.remove_alts.is_some()
            || self.add_socials.is_some()
            || self.remove_socials.is_some()
            || self.add_social_url.is_some()
            || self.add_tags.is_some()
            || self.remove_tags.is_some()
    }

    /// Whether it replaces `older`, waiting for the same person: `older` only sets
    /// values (no other names, links or tags added or removed), and this sets each of them
    /// too. A newer `alt` replaces every other name, so it also covers an older one.
    pub(super) fn replaces(&self, older: &PersonChange) -> bool {
        !older.changes_lists() && self.covers(older)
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
            imdb: self.imdb.clone(),
            slug: self.slug.clone(),
            tmdb: self.tmdb,
            trakt: self.trakt,
            otherids: self.otherids.clone(),
            add_socials: self.add_socials.clone(),
            remove_socials: self.remove_socials.clone(),
            add_social_url: self.add_social_url.clone(),
            add_tags: self.add_tags.clone(),
            remove_tags: self.remove_tags.clone(),
            ..Default::default()
        }
    }

    /// Changes a person as the server does (a pasted URL aside: only the server reads
    /// it), and says how to undo it. With `keys` (an encrypted library), a name or a
    /// link removed or added matches the copy's encrypted ones by their text.
    pub(super) fn apply(&self, person: &mut Person, keys: Option<&LibraryKeys>) -> PersonUndo {
        let before = Box::new(person.clone());
        self.set(person);
        let text =
            |stored: &String, wanted: &String| same_text(keys, ItemType::Person, stored, wanted);
        let link = |stored: &RsLink, wanted: &RsLink| same_link(keys, stored, wanted);
        let id = |stored: &String, wanted: &String| stored == wanted;
        PersonUndo {
            values: self.fields(),
            added_alts: add(&mut person.alt, &self.add_alts, text),
            removed_alts: remove(&mut person.alt, &self.remove_alts, text),
            added_socials: add(&mut person.socials, &self.add_socials, link),
            removed_socials: remove(&mut person.socials, &self.remove_socials, link),
            added_tags: add(&mut person.tags, &self.add_tags, id),
            removed_tags: remove(&mut person.tags, &self.remove_tags, id),
            before,
        }
    }
}

/// What discarding a person's update puts back, like a media's: the values it set,
/// as they were (`before`, the person before it: only its `values` are put back), and
/// the other names, links and tags it really added or removed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PersonUndo {
    before: Box<Person>,
    values: Vec<PersonField>,
    pub(super) added_alts: Vec<String>,
    removed_alts: Vec<String>,
    pub(super) added_socials: Vec<RsLink>,
    removed_socials: Vec<RsLink>,
    /// The tags: not in an undo an older version of the app kept.
    #[serde(default)]
    added_tags: Vec<String>,
    #[serde(default)]
    removed_tags: Vec<String>,
}

impl PersonUndo {
    /// Puts back what the update changed, in the reverse of its order.
    pub(super) fn undo(self, person: &mut Person) {
        let (socials, alt) = (self.before.socials.is_some(), self.before.alt.is_some());
        put_back(
            &mut person.socials,
            self.removed_socials,
            &self.added_socials,
            socials,
        );
        put_back(&mut person.alt, self.removed_alts, &self.added_alts, alt);
        let tags = self.before.tags.is_some();
        put_back(&mut person.tags, self.removed_tags, &self.added_tags, tags);
        for field in self.values {
            field.copy(&self.before, person);
        }
    }
}

/// What an [`Action::TagUpdate`](super::Action::TagUpdate) changes: the fields of the
/// server's [`TagForUpdate`] the apps edit, under the same names in JSON. Only the set
/// fields change; names and ids are added, then removed.
///
/// In an encrypted library its name and its other names are kept as typed in the copy
/// and encrypted when sent, like a person's.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The tag to put it under; empty: at the root. Its descendants move with it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_alts: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_alts: Option<Vec<String>>,
    /// Ids in other sources (`source:id`) to add.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_otherids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_otherids: Option<Vec<String>>,
}

values!(TagChange of Tag, TagField {
    name => Name,
    parent => Parent,
});

impl TagChange {
    /// Whether it adds or removes other names or ids: changes that apply to what the
    /// tag has, kept in order.
    fn changes_lists(&self) -> bool {
        self.add_alts.is_some()
            || self.remove_alts.is_some()
            || self.add_otherids.is_some()
            || self.remove_otherids.is_some()
    }

    /// Whether it only renames.
    pub(super) fn renames_only(&self) -> bool {
        self.name.is_some() && self.parent.is_none() && !self.changes_lists()
    }

    /// Whether it replaces `older`, waiting for the same tag, like a person's update.
    pub(super) fn replaces(&self, older: &TagChange) -> bool {
        !older.changes_lists() && self.covers(older)
    }

    /// The server's update with these fields, as typed (see [`Self`] for an encrypted
    /// library).
    pub fn update(&self) -> TagForUpdate {
        TagForUpdate {
            name: self.name.clone(),
            parent: self.parent.clone(),
            add_alts: self.add_alts.clone(),
            remove_alts: self.remove_alts.clone(),
            add_otherids: self.add_otherids.clone(),
            remove_otherids: self.remove_otherids.clone(),
            ..Default::default()
        }
    }

    /// Changes a tag as the server does (its path aside, which follows its parent:
    /// [`super::items::repath`]), and says how to undo it. With `keys` (an encrypted
    /// library), other names match the copy's encrypted ones by their text.
    pub(super) fn apply(&self, tag: &mut Tag, keys: Option<&LibraryKeys>) -> TagUndo {
        let before = Box::new(tag.clone());
        self.set(tag);
        tag.parent = tag.parent.take().filter(|parent| !parent.is_empty());
        let text =
            |stored: &String, wanted: &String| same_text(keys, ItemType::Tag, stored, wanted);
        let same = |stored: &String, wanted: &String| stored == wanted;
        let mut ids = tag.otherids.take().map(OtherIds::into_vec);
        let undo = TagUndo {
            values: self.fields(),
            added_alts: add(&mut tag.alt, &self.add_alts, text),
            removed_alts: remove(&mut tag.alt, &self.remove_alts, text),
            added_otherids: add(&mut ids, &self.add_otherids, same),
            removed_otherids: remove(&mut ids, &self.remove_otherids, same),
            before,
        };
        tag.otherids = ids.map(OtherIds);
        undo
    }
}

/// What discarding a tag's update puts back, like a person's ([`PersonUndo`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TagUndo {
    before: Box<Tag>,
    values: Vec<TagField>,
    pub(super) added_alts: Vec<String>,
    removed_alts: Vec<String>,
    added_otherids: Vec<String>,
    removed_otherids: Vec<String>,
}

impl TagUndo {
    /// Puts back what the update changed, in the reverse of its order (the path of the
    /// tag and of its descendants aside, see [`TagChange::apply`]).
    pub(super) fn undo(self, tag: &mut Tag) {
        let (otherids, alt) = (self.before.otherids.is_some(), self.before.alt.is_some());
        let mut ids = tag.otherids.take().map(OtherIds::into_vec);
        put_back(
            &mut ids,
            self.removed_otherids,
            &self.added_otherids,
            otherids,
        );
        tag.otherids = ids.map(OtherIds);
        put_back(&mut tag.alt, self.removed_alts, &self.added_alts, alt);
        for field in self.values {
            field.copy(&self.before, tag);
        }
    }
}

/// Adds to a list what it does not have (`same`); returns what it added.
pub(super) fn add<T: Clone>(
    list: &mut Option<Vec<T>>,
    added: &Option<Vec<T>>,
    same: impl Fn(&T, &T) -> bool,
) -> Vec<T> {
    let mut done = Vec::new();
    let Some(added) = added else {
        return done;
    };
    let list = list.get_or_insert_with(Vec::new);
    for value in added {
        if !list.iter().any(|stored| same(stored, value)) {
            list.push(value.clone());
            done.push(value.clone());
        }
    }
    done
}

/// Removes from a list what is in `removed` (`same`); returns what it removed.
pub(super) fn remove<T>(
    list: &mut Option<Vec<T>>,
    removed: &Option<Vec<T>>,
    same: impl Fn(&T, &T) -> bool,
) -> Vec<T> {
    let (Some(removed), Some(list)) = (removed, list.as_mut()) else {
        return Vec::new();
    };
    let (gone, kept) = (std::mem::take(list).into_iter())
        .partition(|stored| removed.iter().any(|value| same(stored, value)));
    *list = kept;
    gone
}

/// Undoes [`add`] and [`remove`]: puts back what was `removed`, takes out what was
/// `added`. A list left empty that was not there (`had`) goes.
pub(super) fn put_back<T: PartialEq>(
    list: &mut Option<Vec<T>>,
    removed: Vec<T>,
    added: &[T],
    had: bool,
) {
    if !removed.is_empty() || !added.is_empty() {
        let list = list.get_or_insert_with(Vec::new);
        for value in removed {
            if !list.contains(&value) {
                list.push(value);
            }
        }
        list.retain(|value| !added.contains(value));
    }
    if !had && list.as_ref().is_some_and(Vec::is_empty) {
        *list = None;
    }
}

/// Whether `stored` (as the copy keeps it: encrypted in an encrypted library, unless
/// typed here) is the text `wanted`.
fn same_text(keys: Option<&LibraryKeys>, of: ItemType, stored: &str, wanted: &str) -> bool {
    stored == wanted
        || keys
            .and_then(|keys| keys.read_text(of, stored))
            .is_some_and(|clear| clear == wanted)
}

/// Whether `stored` is the link `wanted` of a person, its platform and id compared as texts
/// ([`same_text`]).
fn same_link(keys: Option<&LibraryKeys>, stored: &RsLink, wanted: &RsLink) -> bool {
    stored == wanted
        || (stored.kind == wanted.kind
            && stored.file == wanted.file
            && stored.user == wanted.user
            && stored.plugin == wanted.plugin
            && same_text(keys, ItemType::Person, &stored.platform, &wanted.platform)
            && same_text(keys, ItemType::Person, &stored.id, &wanted.id))
}
