//! The edit forms of a movie, a show and a tag ([`MovieForm`], [`SerieForm`],
//! [`TagForm`]): filled from the item read from the copy, they give the change of what
//! differs, for the copy's action queue ([`ServerCopy::update_movie`],
//! [`ServerCopy::update_serie`], [`ServerCopy::update_tag`], offline too). A book's and
//! a person's are in [`super::books`] and [`super::person`], and follow the same rules:
//!
//! - Numbers are texts as typed (`problem` says which one does not read), dates are
//!   Unix ms, a list is its values.
//! - The server cannot clear a field: an emptied name, type, status, number or date
//!   changes nothing; an emptied text goes as empty, an emptied list as an empty one.
//!
//! [`ServerCopy::remove_title`] deletes a movie, a show or a book.

use std::collections::HashSet;
use std::str::FromStr;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::mirror::{Action, MovieChange, SerieChange, TagChange};
use crate::types::element_type::ElementType;
use crate::types::movie::{Movie, MovieStatus};
use crate::types::other_ids::OtherIds;
use crate::types::serie::{Serie, SerieStatus, SerieType};
use crate::types::tag::Tag;

use super::ServerCopy;
use super::catalog::status_label;

/// A value a form offers, with its label.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice<T> {
    pub value: T,
    pub label: String,
}

/// The statuses a movie can be given, in the form's order. One from a plugin
/// ([`MovieStatus::Other`]) is not offered.
pub fn movie_status_choices() -> Vec<Choice<MovieStatus>> {
    [
        (MovieStatus::Returning, "Returning"),
        (MovieStatus::InProduction, "In production"),
        (MovieStatus::PostProduction, "Post-production"),
        (MovieStatus::Planned, "Planned"),
        (MovieStatus::Rumored, "Rumored"),
        (MovieStatus::Released, "Released"),
        (MovieStatus::Canceled, "Canceled"),
        (MovieStatus::Unknown, "Unknown"),
    ]
    .into_iter()
    .map(|(value, label)| Choice {
        value,
        label: label.to_owned(),
    })
    .collect()
}

/// A movie's status as its form offers it, a plugin's own as it wrote it; `None` when
/// unknown.
pub(super) fn movie_status_label(status: &MovieStatus) -> Option<String> {
    match status {
        MovieStatus::Unknown => None,
        MovieStatus::Other(other) => Some(other.clone()),
        status => (movie_status_choices().into_iter())
            .find(|choice| choice.value == *status)
            .map(|choice| choice.label),
    }
}

/// The types a show or a book's series can be given: the ones the server knows, those
/// of shows first. A type a plugin gave that is not among them stays allowed: the item's
/// own, `current`, is then the last choice.
pub fn serie_type_choices(current: Option<&SerieType>) -> Vec<Choice<SerieType>> {
    let known = [
        SerieType::Tv,
        SerieType::TvShort,
        SerieType::TvSpecial,
        SerieType::Anime,
        SerieType::Movie,
        SerieType::Special,
        SerieType::Ova,
        SerieType::Ona,
        SerieType::Music,
        SerieType::Cm,
        SerieType::Pv,
        SerieType::Book,
        SerieType::Novel,
        SerieType::LightNovel,
        SerieType::Manga,
        SerieType::Manhwa,
        SerieType::Manhua,
        SerieType::OneShot,
        SerieType::Doujinshi,
        SerieType::Oel,
    ];
    let own = current.filter(|kind| !known.contains(kind)).cloned();
    (known.into_iter().chain(own))
        .map(|value| Choice {
            label: serie_type_label(&value),
            value,
        })
        .collect()
}

/// A show's type as shown: "TV", "Light novel"; a plugin's own as it wrote it.
pub fn serie_type_label(kind: &SerieType) -> String {
    match kind {
        SerieType::Tv => "TV",
        SerieType::TvShort => "TV short",
        SerieType::TvSpecial => "TV special",
        SerieType::Anime => "Anime",
        SerieType::Movie => "Movie",
        SerieType::Special => "Special",
        SerieType::Ova => "OVA",
        SerieType::Ona => "ONA",
        SerieType::Music => "Music",
        SerieType::Cm => "Commercial",
        SerieType::Pv => "Promotional video",
        SerieType::Book => "Book",
        SerieType::Novel => "Novel",
        SerieType::LightNovel => "Light novel",
        SerieType::Manga => "Manga",
        SerieType::Manhwa => "Manhwa",
        SerieType::Manhua => "Manhua",
        SerieType::OneShot => "One shot",
        SerieType::Doujinshi => "Doujinshi",
        SerieType::Oel => "OEL manga",
        SerieType::Custom(value) => value,
    }
    .to_owned()
}

/// The statuses a show can be given, in the form's order. One from a plugin
/// ([`SerieStatus::Other`]) is not offered.
pub fn serie_status_choices() -> Vec<Choice<SerieStatus>> {
    [
        SerieStatus::Returning,
        SerieStatus::InProduction,
        SerieStatus::PostProduction,
        SerieStatus::Planned,
        SerieStatus::Rumored,
        SerieStatus::Ended,
        SerieStatus::Released,
        SerieStatus::Canceled,
        SerieStatus::Pilot,
        SerieStatus::Unknown,
    ]
    .into_iter()
    .map(|value| Choice {
        label: status_label(&value).unwrap_or_else(|| "Unknown".to_owned()),
        value,
    })
    .collect()
}

/// The tags `tag` can be put under: all but itself and its descendants. The root is
/// `None` in [`TagForm::parent`].
pub fn tag_parent_choices<'a>(tag: &str, tags: &'a [Tag]) -> Vec<&'a Tag> {
    let mut inside = HashSet::from([tag]);
    let mut found = vec![tag];
    while let Some(parent) = found.pop() {
        for child in tags {
            if child.parent.as_deref() == Some(parent) && inside.insert(&child.id) {
                found.push(&child.id);
            }
        }
    }
    (tags.iter())
        .filter(|tag| !inside.contains(tag.id.as_str()))
        .collect()
}

/// The values of a movie's edit form, as the user types them ([`self`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MovieForm {
    pub name: String,
    pub kind: String,
    pub status: Option<MovieStatus>,
    pub year: String,
    pub overview: String,
    pub lang: String,
    /// Its original title.
    pub original: String,
    pub country: String,
    /// Its release date, Unix ms.
    pub airdate: Option<i64>,
    /// Its digital release date, Unix ms.
    pub digitalairdate: Option<i64>,
    /// In minutes.
    pub duration: String,
    pub imdb_rating: String,
    pub imdb_votes: String,
    pub trakt_rating: String,
    pub trakt_votes: String,
    pub imdb: String,
    pub slug: String,
    pub tmdb: String,
    pub trakt: String,
}

impl MovieForm {
    pub fn new(movie: &Movie) -> MovieForm {
        MovieForm {
            name: movie.name.clone(),
            kind: match &movie.kind {
                Some(Value::String(kind)) => kind.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            },
            status: movie.status.clone(),
            year: typed(movie.year.filter(|y| *y != 0)),
            overview: typed(movie.overview.as_ref()),
            lang: typed(movie.lang.as_ref()),
            original: typed(movie.original.as_ref()),
            country: typed(movie.country.as_ref()),
            airdate: movie.airdate,
            digitalairdate: movie.digitalairdate,
            duration: typed(movie.duration),
            imdb_rating: typed(movie.imdb_rating),
            imdb_votes: typed(movie.imdb_votes),
            trakt_rating: typed(movie.trakt_rating),
            trakt_votes: typed(movie.trakt_votes),
            imdb: typed(movie.imdb.as_ref()),
            slug: typed(movie.slug.as_ref()),
            tmdb: typed(movie.tmdb),
            trakt: typed(movie.trakt),
        }
    }

    /// What is wrong with a number typed: the field's message, else `None`.
    pub fn problem(&self) -> Option<&'static str> {
        problem([
            (is_whole::<u16>(&self.year), YEAR),
            (is_whole::<u32>(&self.duration), DURATION),
            (is_rating(&self.imdb_rating), IMDB_RATING),
            (is_whole::<u64>(&self.imdb_votes), IMDB_VOTES),
            (is_rating(&self.trakt_rating), TRAKT_RATING),
            (is_whole::<u32>(&self.trakt_votes), TRAKT_VOTES),
            (is_whole::<u64>(&self.tmdb), TMDB),
            (is_whole::<u64>(&self.trakt), TRAKT),
        ])
    }

    /// What it changes in `movie` (as read from the copy): the fields that differ
    /// ([`self`] says what an emptied one does). A number that does not read
    /// ([`Self::problem`]) changes nothing. Queue it with
    /// [`ServerCopy::update_movie`].
    pub fn change(&self, movie: &Movie) -> MovieChange {
        let before = MovieForm::new(movie);
        MovieChange {
            name: name(&self.name, &before.name),
            kind: name(&self.kind, &before.kind).map(Value::String),
            status: chosen(&self.status, &before.status),
            year: whole(&self.year, movie.year),
            overview: text(&self.overview, &before.overview),
            lang: text(&self.lang, &before.lang),
            original: text(&self.original, &before.original),
            country: text(&self.country, &before.country),
            airdate: chosen(&self.airdate, &before.airdate),
            digitalairdate: chosen(&self.digitalairdate, &before.digitalairdate),
            duration: whole(&self.duration, movie.duration),
            imdb_rating: rating(&self.imdb_rating, movie.imdb_rating),
            imdb_votes: whole(&self.imdb_votes, movie.imdb_votes),
            trakt_rating: rating(&self.trakt_rating, movie.trakt_rating),
            trakt_votes: whole(&self.trakt_votes, movie.trakt_votes),
            imdb: text(&self.imdb, &before.imdb),
            slug: text(&self.slug, &before.slug),
            tmdb: whole(&self.tmdb, movie.tmdb),
            trakt: whole(&self.trakt, movie.trakt),
        }
    }
}

/// The values of a show's edit form, as the user types them ([`self`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SerieForm {
    pub name: String,
    /// Its other names.
    pub alt: Vec<String>,
    /// Its ids in other sources, `source:id`.
    pub otherids: Vec<String>,
    pub kind: Option<SerieType>,
    pub status: Option<SerieStatus>,
    pub year: String,
    /// The address of its trailer.
    pub trailer: String,
    pub imdb_rating: String,
    pub imdb_votes: String,
    pub trakt_rating: String,
    pub trakt_votes: String,
    pub imdb: String,
    pub slug: String,
    pub tmdb: String,
    pub trakt: String,
    pub tvdb: String,
}

impl SerieForm {
    pub fn new(serie: &Serie) -> SerieForm {
        SerieForm {
            name: serie.name.clone(),
            alt: serie.alt.clone().unwrap_or_default(),
            otherids: ids(&serie.otherids),
            kind: serie.kind.clone(),
            status: serie.status.clone(),
            year: typed(serie.year.filter(|y| *y != 0)),
            trailer: typed(serie.trailer.as_ref()),
            imdb_rating: typed(serie.imdb_rating),
            imdb_votes: typed(serie.imdb_votes),
            trakt_rating: typed(serie.trakt_rating),
            trakt_votes: typed(serie.trakt_votes),
            imdb: typed(serie.imdb.as_ref()),
            slug: typed(serie.slug.as_ref()),
            tmdb: typed(serie.tmdb),
            trakt: typed(serie.trakt),
            tvdb: typed(serie.tvdb),
        }
    }

    /// What is wrong with a number typed: the field's message, else `None`.
    pub fn problem(&self) -> Option<&'static str> {
        problem([
            (is_whole::<u16>(&self.year), YEAR),
            (is_rating(&self.imdb_rating), IMDB_RATING),
            (is_whole::<u64>(&self.imdb_votes), IMDB_VOTES),
            (is_rating(&self.trakt_rating), TRAKT_RATING),
            (is_whole::<u64>(&self.trakt_votes), TRAKT_VOTES),
            (is_whole::<u64>(&self.tmdb), TMDB),
            (is_whole::<u64>(&self.trakt), TRAKT),
            (is_whole::<u64>(&self.tvdb), TVDB),
        ])
    }

    /// What it changes in `serie` (as read from the copy): the fields that differ, as
    /// [`MovieForm::change`]. Queue it with [`ServerCopy::update_serie`].
    pub fn change(&self, serie: &Serie) -> SerieChange {
        let before = SerieForm::new(serie);
        SerieChange {
            name: name(&self.name, &before.name),
            alt: list(&self.alt, &before.alt),
            otherids: list(&self.otherids, &before.otherids).map(OtherIds),
            kind: chosen(&self.kind, &before.kind),
            status: chosen(&self.status, &before.status),
            year: whole(&self.year, serie.year),
            trailer: text(&self.trailer, &before.trailer),
            imdb_rating: rating(&self.imdb_rating, serie.imdb_rating),
            imdb_votes: whole(&self.imdb_votes, serie.imdb_votes),
            trakt_rating: rating(&self.trakt_rating, serie.trakt_rating),
            trakt_votes: whole(&self.trakt_votes, serie.trakt_votes),
            imdb: text(&self.imdb, &before.imdb),
            slug: text(&self.slug, &before.slug),
            tmdb: whole(&self.tmdb, serie.tmdb),
            trakt: whole(&self.trakt, serie.trakt),
            tvdb: whole(&self.tvdb, serie.tvdb),
        }
    }
}

/// The values of a tag's edit form ([`self`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TagForm {
    pub name: String,
    /// The tag it is under ([`tag_parent_choices`]); `None` at the root.
    pub parent: Option<String>,
    /// Its other names, each once (without case), without its name.
    pub alt: Vec<String>,
    /// Its ids in other sources, `source:id`.
    pub otherids: Vec<String>,
}

impl TagForm {
    pub fn new(tag: &Tag) -> TagForm {
        TagForm {
            name: tag.name.clone(),
            parent: tag.parent.clone().filter(|parent| !parent.is_empty()),
            alt: other_names(&tag.name, &tag.alt),
            otherids: ids(&tag.otherids),
        }
    }

    /// What it changes in `tag` (as read from the copy): its name and its parent when
    /// they differ (an emptied name changes nothing), the other names and ids added
    /// and removed. Queue it with [`ServerCopy::update_tag`].
    pub fn change(&self, tag: &Tag) -> TagChange {
        let before = TagForm::new(tag);
        let parent = self.parent.clone().unwrap_or_default();
        let (add_alts, remove_alts) = names_changed(&self.alt, &before.alt, &tag.alt);
        let otherids = values(&self.otherids);
        TagChange {
            name: name(&self.name, &before.name),
            parent: (parent != before.parent.unwrap_or_default()).then_some(parent),
            add_alts,
            remove_alts,
            add_otherids: missing(&otherids, &before.otherids),
            remove_otherids: missing(&before.otherids, &otherids),
        }
    }
}

impl ServerCopy {
    /// Changes a movie: in the copy at once, on the server when it can be reached (the
    /// copy's action queue, offline too; the server's admin role). Nothing for an empty
    /// change. Make it with [`MovieForm::change`]. Its tags and its collections are
    /// [`Action::MovieAddTags`], [`Action::MovieAddSeries`] and their removals
    /// ([`Self::queue`]).
    pub async fn update_movie(
        &self,
        library: &str,
        movie: &str,
        change: MovieChange,
    ) -> Result<()> {
        if change.is_empty() {
            return Ok(());
        }
        let action = Action::MovieUpdate {
            movie: movie.to_owned(),
            data: Box::new(change),
        };
        self.queue(library, vec![action]).await
    }

    /// Changes a show, like [`Self::update_movie`]. Make the change with
    /// [`SerieForm::change`]; its tags are [`Action::SerieAddTags`] and
    /// [`Action::SerieRemoveTags`].
    pub async fn update_serie(
        &self,
        library: &str,
        serie: &str,
        change: SerieChange,
    ) -> Result<()> {
        if change.is_empty() {
            return Ok(());
        }
        let action = Action::SerieUpdate {
            serie: serie.to_owned(),
            data: Box::new(change),
        };
        self.queue(library, vec![action]).await
    }

    /// Renames a tag, moves it under another (its descendants follow), or changes its
    /// other names and ids, like [`Self::update_movie`]. Make the change with
    /// [`TagForm::change`]. An error when its new parent is itself, one of its
    /// descendants or not in the library.
    pub async fn update_tag(&self, library: &str, tag: &str, change: TagChange) -> Result<()> {
        if change.is_empty() {
            return Ok(());
        }
        let action = Action::TagUpdate {
            tag: tag.to_owned(),
            data: Box::new(change),
        };
        self.queue(library, vec![action]).await
    }

    /// Deletes a movie, a show (with its episodes) or a book (`kind` `Movie`, `Serie`
    /// or `Book`): gone from the copy at once, deleted on the server when it can be
    /// reached. Its medias are deleted with it (`delete_medias`, the server's admin
    /// role) or only leave it.
    pub async fn remove_title(
        &self,
        library: &str,
        kind: &ElementType,
        id: &str,
        delete_medias: bool,
    ) -> Result<()> {
        let id = id.to_owned();
        let action = match kind {
            ElementType::Movie => Action::MovieDelete {
                movie: id,
                delete_medias,
            },
            ElementType::Serie => Action::SerieDelete {
                serie: id,
                delete_medias,
            },
            ElementType::Book => Action::BookDelete {
                book: id,
                delete_medias,
            },
            _ => return Err(Error::transport("Only a movie, a show or a book.")),
        };
        self.queue(library, vec![action]).await
    }
}

// --- What the forms share

pub(super) const YEAR: &str = "The year is a number, like 1965.";
pub(super) const TMDB: &str = "The TMDB ID is a number, like 603.";
pub(super) const TRAKT: &str = "The Trakt ID is a number, like 481.";
const TVDB: &str = "The TVDB ID is a number, like 81189.";
const DURATION: &str = "The runtime is a number of minutes, like 136.";
const IMDB_RATING: &str = "The IMDb rating is a number from 0 to 10, like 7.5.";
const IMDB_VOTES: &str = "The IMDb votes are a number, like 1200.";
const TRAKT_RATING: &str = "The Trakt rating is a number from 0 to 10, like 7.5.";
const TRAKT_VOTES: &str = "The Trakt votes are a number, like 1200.";

/// The message of the first field that does not read.
pub(super) fn problem<const N: usize>(fields: [(bool, &'static str); N]) -> Option<&'static str> {
    (fields.into_iter()).find_map(|(reads, message)| (!reads).then_some(message))
}

/// A stored value as its field shows it; empty for none.
pub(super) fn typed(value: Option<impl ToString>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

/// Ids in other sources as their field shows them.
pub(super) fn ids(stored: &Option<OtherIds>) -> Vec<String> {
    (stored.as_ref()).map_or_else(Vec::new, |ids| ids.as_slice().to_vec())
}

/// Whether a whole number typed reads, or is left empty.
pub(super) fn is_whole<T: FromStr>(typed: &str) -> bool {
    typed.trim().is_empty() || typed.trim().parse::<T>().is_ok()
}

fn is_rating(typed: &str) -> bool {
    typed.trim().is_empty() || parse_rating(typed).is_some()
}

/// A rating typed, 0 to 10: "7", "7.5", "7,5".
fn parse_rating(typed: &str) -> Option<f32> {
    let value: f32 = typed.trim().replace(',', ".").parse().ok()?;
    (0. ..=10.).contains(&value).then_some(value)
}

/// The whole number a field sets: one typed that reads and is not the stored one.
pub(super) fn whole<T: FromStr + PartialEq>(typed: &str, stored: Option<T>) -> Option<T> {
    (typed.trim().parse().ok()).filter(|value| stored.as_ref() != Some(value))
}

fn rating(typed: &str, stored: Option<f32>) -> Option<f32> {
    parse_rating(typed).filter(|value| stored != Some(*value))
}

/// The text a field sets, empty too.
pub(super) fn text(typed: &str, before: &str) -> Option<String> {
    let typed = typed.trim();
    (typed != before.trim()).then(|| typed.to_owned())
}

/// The text a field that cannot be emptied sets.
fn name(typed: &str, before: &str) -> Option<String> {
    text(typed, before).filter(|name| !name.is_empty())
}

/// The value a field that cannot be cleared sets.
pub(super) fn chosen<T: Clone + PartialEq>(value: &Option<T>, before: &Option<T>) -> Option<T> {
    value.clone().filter(|_| value != before)
}

/// The values of a list typed: trimmed, each once, none empty.
fn values(typed: &[String]) -> Vec<String> {
    let mut values: Vec<String> = Vec::new();
    for value in typed.iter().map(|value| value.trim()) {
        if !value.is_empty() && !values.iter().any(|v| v == value) {
            values.push(value.to_owned());
        }
    }
    values
}

/// The list a field sets, replacing the one stored.
pub(super) fn list(typed: &[String], before: &[String]) -> Option<Vec<String>> {
    let typed = values(typed);
    (typed != values(before)).then_some(typed)
}

/// The values of `from` that `other` has not; `None` when it has them all.
fn missing(from: &[String], other: &[String]) -> Option<Vec<String>> {
    let missing: Vec<String> = (from.iter())
        .filter(|value| !other.contains(value))
        .cloned()
        .collect();
    (!missing.is_empty()).then_some(missing)
}

/// Other names as a form shows them: trimmed, each once (without case), without
/// `name`.
pub(super) fn other_names(name: &str, alt: &Option<Vec<String>>) -> Vec<String> {
    let mut seen = vec![name.trim().to_lowercase()];
    let mut names = Vec::new();
    for alt in alt.iter().flatten().map(|a| a.trim()) {
        let folded = alt.to_lowercase();
        if !alt.is_empty() && !seen.contains(&folded) {
            seen.push(folded);
            names.push(alt.to_owned());
        }
    }
    names
}

/// The other names to add and to remove for those `typed`, `shown` by the form
/// ([`other_names`]) of those `stored`. A name shown once can be stored several times
/// (spaces, case): each goes, as stored, but one typed again as it is stored.
pub(super) fn names_changed(
    typed: &[String],
    shown: &[String],
    stored: &Option<Vec<String>>,
) -> (Option<Vec<String>>, Option<Vec<String>>) {
    let typed = values(typed);
    let gone: Vec<String> = (shown.iter())
        .filter(|a| !typed.contains(a))
        .map(|a| a.to_lowercase())
        .collect();
    let removed: Vec<String> = (stored.iter().flatten())
        .filter(|alt| gone.contains(&alt.trim().to_lowercase()) && !typed.contains(alt))
        .cloned()
        .collect();
    let removed = (!removed.is_empty()).then_some(removed);
    (missing(&typed, shown), removed)
}

#[cfg(test)]
mod tests;
