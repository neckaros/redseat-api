//! What an item found online would change in a form, field by field, for the user to
//! take one or all: the same rule for every form ([`MovieForm::changes`],
//! [`SerieForm::changes`], [`BookForm::changes`], [`PersonForm::changes`], and an
//! EPUB's import).
//!
//! The item found is read into a form of its own (`MovieForm::new(found)`), and the two
//! forms are compared:
//!
//! - A field is suggested when what is found says something there that the form does not
//!   already say (spaces around left out).
//! - A list (other names, ids in other sources) is added to, never replaced: its
//!   suggestion is what it would become.
//! - What is found empty changes nothing.
//!
//! It works for a new item too: a form left empty (`MovieForm::default()`), filled in
//! by what the user takes.

#[cfg(test)]
mod tests;

use crate::types::book::{Book, BookType};
use crate::types::movie::{Movie, MovieStatus};
use crate::types::person::{Person, PersonType};
use crate::types::rs_ids::RsIds;
use crate::types::serie::{Serie, SerieStatus, SerieType};
use rs_plugin_common_interfaces::Gender;

use super::books::{BookForm, book_type_label};
use super::catalog::status_label;
use super::edit::{MovieForm, SerieForm, movie_status_label, serie_type_label};
use super::person::{PersonForm, kind_label};
use super::text;

/// A field of a form an item found online may fill in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum FormField {
    Name,
    /// A person's or a show's other names.
    OtherNames,
    /// A movie's, a show's, a book's or a person's type.
    Kind,
    Status,
    Gender,
    Year,
    /// A movie's or a book's overview.
    Overview,
    /// A person's biography.
    Biography,
    Language,
    OriginalTitle,
    Country,
    /// A movie's release, a book's publication.
    Released,
    DigitalRelease,
    Birthday,
    Death,
    /// A movie's runtime, in minutes.
    Runtime,
    Pages,
    Volume,
    Chapter,
    Trailer,
    ImdbRating,
    ImdbVotes,
    TraktRating,
    TraktVotes,
    Imdb,
    Slug,
    Tmdb,
    Trakt,
    Tvdb,
    Isbn13,
    OpenLibraryEdition,
    OpenLibraryWork,
    GoogleBooksVolume,
    Asin,
    /// The ids in other sources, `source:id`.
    OtherIds,
}

impl FormField {
    pub fn label(self) -> &'static str {
        match self {
            FormField::Name => "Name",
            FormField::OtherNames => "Other names",
            FormField::Kind => "Type",
            FormField::Status => "Status",
            FormField::Gender => "Gender",
            FormField::Year => "Year",
            FormField::Overview => "Description",
            FormField::Biography => "Biography",
            FormField::Language => "Language",
            FormField::OriginalTitle => "Original title",
            FormField::Country => "Country",
            FormField::Released => "Release date",
            FormField::DigitalRelease => "Digital release",
            FormField::Birthday => "Birthday",
            FormField::Death => "Date of death",
            FormField::Runtime => "Runtime (minutes)",
            FormField::Pages => "Pages",
            FormField::Volume => "Volume",
            FormField::Chapter => "Chapter",
            FormField::Trailer => "Trailer",
            FormField::ImdbRating => "IMDb rating",
            FormField::ImdbVotes => "IMDb votes",
            FormField::TraktRating => "Trakt rating",
            FormField::TraktVotes => "Trakt votes",
            FormField::Imdb => "IMDb ID",
            FormField::Slug => "Trakt slug",
            FormField::Tmdb => "TMDB ID",
            FormField::Trakt => "Trakt ID",
            FormField::Tvdb => "TVDB ID",
            FormField::Isbn13 => "ISBN-13",
            FormField::OpenLibraryEdition => "Open Library edition",
            FormField::OpenLibraryWork => "Open Library work",
            FormField::GoogleBooksVolume => "Google Books volume",
            FormField::Asin => "ASIN",
            FormField::OtherIds => "Other IDs",
        }
    }
}

/// What a suggestion does to a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum FieldEffect {
    /// Fills in an empty one.
    Add,
    /// Replaces its value.
    Modify,
}

/// A field an item found would change.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FieldChange {
    pub field: FormField,
    /// "Release date".
    pub label: String,
    /// Its value now, "Not set" when empty.
    pub current: String,
    pub suggested: String,
    pub effect: FieldEffect,
}

/// The rule of every form: what `suggested` does to a field that shows `current`, with
/// what to show of it now; `None` when it says nothing, or what is there already
/// (`same`).
pub(super) fn effect(current: &str, suggested: &str, same: bool) -> Option<(FieldEffect, String)> {
    match current {
        _ if suggested.is_empty() || same => None,
        "" => Some((FieldEffect::Add, "Not set".to_owned())),
        current => Some((FieldEffect::Modify, current.to_owned())),
    }
}

/// Where a form keeps a field.
enum Slot<'a> {
    Text(&'a mut String),
    List(&'a mut Vec<String>),
    /// Unix ms.
    Date(&'a mut Option<i64>),
    MovieStatus(&'a mut Option<MovieStatus>),
    SerieStatus(&'a mut Option<SerieStatus>),
    SerieKind(&'a mut Option<SerieType>),
    BookKind(&'a mut Option<BookType>),
    PersonKind(&'a mut Option<PersonType>),
    Gender(&'a mut Option<Gender>),
}

impl Slot<'_> {
    /// Its value as shown, empty when it has none (an unknown status or gender too).
    fn shown(&self) -> String {
        let shown = match self {
            Slot::Text(value) => Some(value.trim().to_owned()),
            Slot::List(values) => Some(values.join("\n")),
            Slot::Date(value) => value.map(text::day),
            Slot::MovieStatus(value) => value.as_ref().and_then(movie_status_label),
            Slot::SerieStatus(value) => value.as_ref().and_then(status_label),
            Slot::SerieKind(value) => value.as_ref().map(serie_type_label),
            Slot::BookKind(value) => value.as_ref().and_then(|kind| match kind {
                BookType::Book => Some("Book".to_owned()),
                kind => book_type_label(kind),
            }),
            Slot::PersonKind(value) => value.as_ref().and_then(kind_label),
            Slot::Gender(value) => value.as_ref().and_then(gender_label),
        };
        // A source's own word may be blank.
        shown.unwrap_or_default().trim().to_owned()
    }

    /// Puts the value of `found`, the same field of another form.
    fn take(self, found: Slot) {
        match (self, found) {
            (Slot::Text(mine), Slot::Text(found)) => *mine = found.trim().to_owned(),
            (Slot::List(mine), Slot::List(found)) => *mine = std::mem::take(found),
            (Slot::Date(mine), Slot::Date(found)) => *mine = *found,
            (Slot::MovieStatus(mine), Slot::MovieStatus(found)) => *mine = found.take(),
            (Slot::SerieStatus(mine), Slot::SerieStatus(found)) => *mine = found.take(),
            (Slot::SerieKind(mine), Slot::SerieKind(found)) => *mine = found.take(),
            (Slot::BookKind(mine), Slot::BookKind(found)) => *mine = found.take(),
            (Slot::PersonKind(mine), Slot::PersonKind(found)) => *mine = found.take(),
            (Slot::Gender(mine), Slot::Gender(found)) => *mine = found.take(),
            // Two forms of a kind have the same fields.
            _ => {}
        }
    }
}

fn gender_label(gender: &Gender) -> Option<String> {
    Some(
        match gender {
            Gender::Male => "Male",
            Gender::Female => "Female",
            Gender::Animal => "Animal",
            Gender::Other => "Other",
            Gender::Custom(value) => value,
            Gender::Unknown => return None,
        }
        .to_owned(),
    )
}

/// A form whose fields an item found online may fill in.
trait Suggested: Clone {
    /// Its fields, in the order they show, with where it keeps each.
    fn slots(&mut self) -> Vec<(FormField, Slot<'_>)>;
}

/// The two forms with what is found added to the lists of `form`: the same fields, in
/// the same order.
fn found_with<F: Suggested>(form: &F, mut found: F) -> (F, F) {
    let mut form = form.clone();
    for ((_, mine), (_, found)) in form.slots().into_iter().zip(found.slots()) {
        if let (Slot::List(mine), Slot::List(found)) = (mine, found) {
            let known = |value: &String| {
                let folded = value.trim().to_lowercase();
                mine.iter().any(|own| own.trim().to_lowercase() == folded)
            };
            found.retain(|value| !value.trim().is_empty() && !known(value));
            found.splice(0..0, mine.iter().cloned());
        }
    }
    (form, found)
}

fn changes<F: Suggested>(form: &F, found: F) -> Vec<FieldChange> {
    let (mut form, mut found) = found_with(form, found);
    let slots = form.slots().into_iter().zip(found.slots());
    slots
        .filter_map(|((field, mine), (_, found))| {
            let (current, suggested) = (mine.shown(), found.shown());
            let (effect, current) = effect(&current, &suggested, current == suggested)?;
            Some(FieldChange {
                field,
                label: field.label().to_owned(),
                current,
                suggested,
                effect,
            })
        })
        .collect()
}

fn apply<F: Suggested>(form: &mut F, found: F, fields: &[FormField]) {
    let (_, mut found) = found_with(form, found);
    for ((field, mine), (_, found)) in form.slots().into_iter().zip(found.slots()) {
        // What is found empty changes nothing.
        if fields.contains(&field) && !found.shown().is_empty() {
            mine.take(found);
        }
    }
}

/// Puts the own id of an item found, when it is a source's ("imdb:tt1"), in the field of
/// its form that holds that source's (`held`, by any name of the source), unless it has
/// one already. Gives it back when no field does: it goes with the other ids.
fn own_id<'a>(id: &'a str, held: &mut [(&str, &mut String)]) -> Option<&'a str> {
    let mut ids = RsIds::default();
    ids.try_add(id.to_owned()).ok()?;
    for (source, field) in held {
        if let Some(value) = ids.get(source) {
            if field.trim().is_empty() {
                **field = RsIds::split_details(value).0.to_owned();
            }
            return None;
        }
    }
    Some(id)
}

/// Adds an id to the ids in other sources, once.
fn add_id(ids: &mut Vec<String>, id: Option<&str>) {
    if let Some(id) = id.filter(|id| !ids.iter().any(|other| other == id)) {
        ids.push(id.to_owned());
    }
}

impl Suggested for MovieForm {
    fn slots(&mut self) -> Vec<(FormField, Slot<'_>)> {
        vec![
            (FormField::Name, Slot::Text(&mut self.name)),
            (FormField::Kind, Slot::Text(&mut self.kind)),
            (FormField::Status, Slot::MovieStatus(&mut self.status)),
            (FormField::Year, Slot::Text(&mut self.year)),
            (FormField::Overview, Slot::Text(&mut self.overview)),
            (FormField::Language, Slot::Text(&mut self.lang)),
            (FormField::OriginalTitle, Slot::Text(&mut self.original)),
            (FormField::Country, Slot::Text(&mut self.country)),
            (FormField::Released, Slot::Date(&mut self.airdate)),
            (
                FormField::DigitalRelease,
                Slot::Date(&mut self.digitalairdate),
            ),
            (FormField::Runtime, Slot::Text(&mut self.duration)),
            (FormField::ImdbRating, Slot::Text(&mut self.imdb_rating)),
            (FormField::ImdbVotes, Slot::Text(&mut self.imdb_votes)),
            (FormField::TraktRating, Slot::Text(&mut self.trakt_rating)),
            (FormField::TraktVotes, Slot::Text(&mut self.trakt_votes)),
            (FormField::Imdb, Slot::Text(&mut self.imdb)),
            (FormField::Slug, Slot::Text(&mut self.slug)),
            (FormField::Tmdb, Slot::Text(&mut self.tmdb)),
            (FormField::Trakt, Slot::Text(&mut self.trakt)),
        ]
    }
}

impl MovieForm {
    fn found(movie: &Movie) -> MovieForm {
        let mut form = MovieForm::new(movie);
        // The form has no other ids.
        let _ = own_id(
            &movie.id,
            &mut [
                ("imdb", &mut form.imdb),
                ("slug", &mut form.slug),
                ("tmdb", &mut form.tmdb),
                ("trakt", &mut form.trakt),
            ],
        );
        form
    }

    /// The fields a movie found online
    /// ([`LookupResult::movie`](super::lookup::LookupResult::movie)) would change, in
    /// the form's order ([`super::suggest`]).
    pub fn changes(&self, found: &Movie) -> Vec<FieldChange> {
        changes(self, MovieForm::found(found))
    }

    /// Puts the values of a movie found online in `fields`: one of [`Self::changes`]'s,
    /// or all of them. A field it says nothing of stays as it is.
    pub fn apply(&mut self, found: &Movie, fields: &[FormField]) {
        apply(self, MovieForm::found(found), fields);
    }
}

impl Suggested for SerieForm {
    fn slots(&mut self) -> Vec<(FormField, Slot<'_>)> {
        vec![
            (FormField::Name, Slot::Text(&mut self.name)),
            (FormField::OtherNames, Slot::List(&mut self.alt)),
            (FormField::Kind, Slot::SerieKind(&mut self.kind)),
            (FormField::Status, Slot::SerieStatus(&mut self.status)),
            (FormField::Year, Slot::Text(&mut self.year)),
            (FormField::Trailer, Slot::Text(&mut self.trailer)),
            (FormField::ImdbRating, Slot::Text(&mut self.imdb_rating)),
            (FormField::ImdbVotes, Slot::Text(&mut self.imdb_votes)),
            (FormField::TraktRating, Slot::Text(&mut self.trakt_rating)),
            (FormField::TraktVotes, Slot::Text(&mut self.trakt_votes)),
            (FormField::Imdb, Slot::Text(&mut self.imdb)),
            (FormField::Slug, Slot::Text(&mut self.slug)),
            (FormField::Tmdb, Slot::Text(&mut self.tmdb)),
            (FormField::Trakt, Slot::Text(&mut self.trakt)),
            (FormField::Tvdb, Slot::Text(&mut self.tvdb)),
            (FormField::OtherIds, Slot::List(&mut self.otherids)),
        ]
    }
}

impl SerieForm {
    fn found(serie: &Serie) -> SerieForm {
        let mut form = SerieForm::new(serie);
        let other = own_id(
            &serie.id,
            &mut [
                ("imdb", &mut form.imdb),
                ("slug", &mut form.slug),
                ("tmdb", &mut form.tmdb),
                ("trakt", &mut form.trakt),
                ("tvdb", &mut form.tvdb),
            ],
        );
        add_id(&mut form.otherids, other);
        form
    }

    /// The fields a show found online
    /// ([`LookupResult::serie`](super::lookup::LookupResult::serie)) would change, as
    /// [`MovieForm::changes`].
    pub fn changes(&self, found: &Serie) -> Vec<FieldChange> {
        changes(self, SerieForm::found(found))
    }

    /// Puts the values of a show found online in `fields`, as [`MovieForm::apply`].
    pub fn apply(&mut self, found: &Serie, fields: &[FormField]) {
        apply(self, SerieForm::found(found), fields);
    }
}

impl Suggested for BookForm {
    fn slots(&mut self) -> Vec<(FormField, Slot<'_>)> {
        vec![
            (FormField::Name, Slot::Text(&mut self.name)),
            (FormField::Kind, Slot::BookKind(&mut self.kind)),
            (FormField::Overview, Slot::Text(&mut self.overview)),
            (FormField::Year, Slot::Text(&mut self.year)),
            (FormField::Released, Slot::Date(&mut self.airdate)),
            (FormField::Language, Slot::Text(&mut self.lang)),
            (FormField::OriginalTitle, Slot::Text(&mut self.original)),
            (FormField::Pages, Slot::Text(&mut self.pages)),
            (FormField::Volume, Slot::Text(&mut self.volume)),
            (FormField::Chapter, Slot::Text(&mut self.chapter)),
            (FormField::Isbn13, Slot::Text(&mut self.isbn13)),
            (
                FormField::OpenLibraryEdition,
                Slot::Text(&mut self.openlibrary_edition_id),
            ),
            (
                FormField::OpenLibraryWork,
                Slot::Text(&mut self.openlibrary_work_id),
            ),
            (
                FormField::GoogleBooksVolume,
                Slot::Text(&mut self.google_books_volume_id),
            ),
            (FormField::Asin, Slot::Text(&mut self.asin)),
            (FormField::OtherIds, Slot::List(&mut self.otherids)),
        ]
    }
}

impl BookForm {
    fn found(book: &Book) -> BookForm {
        let mut form = BookForm::new(book);
        let other = own_id(
            &book.id,
            &mut [
                ("isbn13", &mut form.isbn13),
                ("oleid", &mut form.openlibrary_edition_id),
                ("olwid", &mut form.openlibrary_work_id),
                ("gbvid", &mut form.google_books_volume_id),
                ("asin", &mut form.asin),
            ],
        );
        add_id(&mut form.otherids, other);
        form
    }

    /// The fields a book found online
    /// ([`LookupResult::book`](super::lookup::LookupResult::book)) would change, as
    /// [`MovieForm::changes`]. Its people, tags and series are not of the form.
    pub fn changes(&self, found: &Book) -> Vec<FieldChange> {
        changes(self, BookForm::found(found))
    }

    /// Puts the values of a book found online in `fields`, as [`MovieForm::apply`].
    pub fn apply(&mut self, found: &Book, fields: &[FormField]) {
        apply(self, BookForm::found(found), fields);
    }
}

impl Suggested for PersonForm {
    fn slots(&mut self) -> Vec<(FormField, Slot<'_>)> {
        vec![
            (FormField::Name, Slot::Text(&mut self.name)),
            (FormField::OtherNames, Slot::List(&mut self.aka)),
            (FormField::Kind, Slot::PersonKind(&mut self.kind)),
            (FormField::Gender, Slot::Gender(&mut self.gender)),
            (FormField::Birthday, Slot::Date(&mut self.birthday)),
            (FormField::Death, Slot::Date(&mut self.death)),
            (FormField::Biography, Slot::Text(&mut self.bio)),
            (FormField::Country, Slot::Text(&mut self.country)),
            (FormField::Imdb, Slot::Text(&mut self.imdb)),
            (FormField::Slug, Slot::Text(&mut self.slug)),
            (FormField::Tmdb, Slot::Text(&mut self.tmdb)),
            (FormField::Trakt, Slot::Text(&mut self.trakt)),
            (FormField::OtherIds, Slot::List(&mut self.otherids)),
        ]
    }
}

impl PersonForm {
    fn found(person: &Person) -> PersonForm {
        let mut form = PersonForm::new(person);
        let other = own_id(
            &person.id,
            &mut [
                ("imdb", &mut form.imdb),
                ("slug", &mut form.slug),
                ("tmdb", &mut form.tmdb),
                ("trakt", &mut form.trakt),
            ],
        );
        add_id(&mut form.otherids, other);
        form
    }

    /// The fields a person found online
    /// ([`LookupResult::person`](super::lookup::LookupResult::person)) would change, as
    /// [`MovieForm::changes`]. Their links are not of the form.
    pub fn changes(&self, found: &Person) -> Vec<FieldChange> {
        changes(self, PersonForm::found(found))
    }

    /// Puts the values of a person found online in `fields`, as [`MovieForm::apply`].
    pub fn apply(&mut self, found: &Person, fields: &[FormField]) {
        apply(self, PersonForm::found(found), fields);
    }
}
