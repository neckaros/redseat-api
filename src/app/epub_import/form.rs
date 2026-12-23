//! The form of an EPUB's import ([`EpubForm`]), and what a book found online would
//! change in it ([`EpubForm::changes`], [`EpubForm::apply`]).

use std::collections::HashSet;

use serde_json::{Map, Value};

use super::folded;
use crate::app::books::BookForm;
use crate::app::edit;
use crate::app::epub::EpubInfos;
use crate::app::lookup::{BookSearch, BookSuggestion};
use crate::types::ItemWithRelations;
use crate::types::book::{Book, BookType};
use crate::types::serie::Serie;

/// The type of a book imported from an EPUB.
pub(super) fn epub_type() -> BookType {
    BookType::Custom("epub".to_owned())
}

/// What the user checks and corrects before an EPUB is imported.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EpubForm {
    /// The book's own fields: its `volume` is its place in the series, sent only with a
    /// series.
    pub book: BookForm,
    /// Its authors, a name per line.
    pub authors: String,
    pub series: String,
    pub publisher: String,
    /// The series a suggestion gave ([`Self::apply`]), with its ids in its source: used
    /// while [`Self::series`] still names it.
    pub suggested_series: Option<Serie>,
    /// What the suggestion's source says of the book, kept with it.
    pub source: Option<SourceMetadata>,
}

/// What a source says of a book in its own words, kept in the book's `params`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceMetadata {
    /// The source's name: "Open Library".
    pub name: String,
    pub params: Map<String, Value>,
}

/// A field a suggestion may change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum BookField {
    Title,
    Authors,
    Year,
    Language,
    Isbn13,
    Description,
    Pages,
    Series,
    /// Applied with the series suggested, when there is one.
    SeriesPosition,
    OriginalTitle,
    OpenLibraryEdition,
    OpenLibraryWork,
    GoogleBooksVolume,
    Asin,
    /// What the source says in its own words ([`SourceMetadata`]).
    SourceMetadata,
}

impl BookField {
    /// Every field, in the order they show.
    pub const ALL: [BookField; 15] = [
        BookField::Title,
        BookField::Authors,
        BookField::Year,
        BookField::Language,
        BookField::Isbn13,
        BookField::Description,
        BookField::Pages,
        BookField::Series,
        BookField::SeriesPosition,
        BookField::OriginalTitle,
        BookField::OpenLibraryEdition,
        BookField::OpenLibraryWork,
        BookField::GoogleBooksVolume,
        BookField::Asin,
        BookField::SourceMetadata,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BookField::Title => "Title",
            BookField::Authors => "Authors",
            BookField::Year => "Year",
            BookField::Language => "Language",
            BookField::Isbn13 => "ISBN-13",
            BookField::Description => "Description",
            BookField::Pages => "Pages",
            BookField::Series => "Series",
            BookField::SeriesPosition => "Series position",
            BookField::OriginalTitle => "Original title",
            BookField::OpenLibraryEdition => "Open Library edition",
            BookField::OpenLibraryWork => "Open Library work",
            BookField::GoogleBooksVolume => "Google Books volume",
            BookField::Asin => "ASIN",
            BookField::SourceMetadata => "Provider metadata",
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

/// A field a suggestion would change.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct BookFieldChange {
    pub field: BookField,
    pub label: String,
    /// Its value now, "Not set" when empty.
    pub current: String,
    pub suggested: String,
    pub effect: FieldEffect,
}

/// Each name of `names` once, whatever its case, in order.
fn distinct<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::new();
    (names.map(str::trim))
        .filter(|name| !name.is_empty() && seen.insert(folded(name)))
        .map(str::to_owned)
        .collect()
}

/// What a book found online says, as the form writes it.
struct Suggested<'a> {
    book: &'a ItemWithRelations<Book>,
    source: &'a str,
}

impl<'a> Suggested<'a> {
    fn new(suggestion: &'a BookSuggestion) -> Option<Self> {
        Some(Suggested {
            book: suggestion.result.book()?,
            source: &suggestion.source,
        })
    }

    fn authors(&self) -> Vec<String> {
        let people = (self.book.relations.iter())
            .flat_map(|relations| relations.people_details.iter().flatten());
        distinct(people.map(|credit| credit.person.name.as_str()))
    }

    /// Its series: the one the book names, else the first given.
    fn series(&self) -> Option<&'a Serie> {
        let series = self.book.relations.as_ref()?.series_details.as_ref()?;
        let named = self.book.item.serie_ref.as_ref();
        (series.iter())
            .find(|serie| named.is_some_and(|id| is_serie(serie, id)))
            .or(series.first())
    }

    /// Its place in the series: the book's volume, else its link's season or number.
    fn position(&self) -> Option<f64> {
        let links = (self.book.relations.as_ref()).and_then(|r| r.series.as_deref());
        let link = match self.series() {
            Some(serie) => (links.iter().copied().flatten()).find(|link| is_serie(serie, &link.id)),
            None => links.and_then(<[_]>::first),
        };
        (self.book.item.volume).or_else(|| {
            link.and_then(|link| link.season.or(link.episode))
                .map(f64::from)
        })
    }

    fn params(&self) -> Option<&'a Map<String, Value>> {
        self.book.item.params.as_ref()?.as_object()
    }

    /// The value of `field`, empty when it says nothing of it.
    fn value(&self, field: BookField) -> String {
        let book = &self.book.item;
        let value = match field {
            BookField::Title => book.name.clone(),
            BookField::Authors => self.authors().join(", "),
            BookField::Year => edit::typed(book.year),
            BookField::Language => edit::typed(book.lang.as_ref()),
            BookField::Isbn13 => edit::typed(book.isbn13.as_ref()),
            BookField::Description => edit::typed(book.overview.as_ref()),
            BookField::Pages => edit::typed(book.pages),
            BookField::Series => edit::typed(self.series().map(|serie| &serie.name)),
            BookField::SeriesPosition => edit::typed(self.position()),
            BookField::OriginalTitle => edit::typed(book.original.as_ref()),
            BookField::OpenLibraryEdition => edit::typed(book.openlibrary_edition_id.as_ref()),
            BookField::OpenLibraryWork => edit::typed(book.openlibrary_work_id.as_ref()),
            BookField::GoogleBooksVolume => edit::typed(book.google_books_volume_id.as_ref()),
            BookField::Asin => edit::typed(book.asin.as_ref()),
            BookField::SourceMetadata => edit::typed(self.params().map(|_| self.source)),
        };
        value.trim().to_owned()
    }
}

fn is_serie(serie: &Serie, id: &str) -> bool {
    serie.id == id
        || (serie.otherids.as_ref())
            .is_some_and(|ids| ids.as_slice().iter().any(|other| other == id))
}

impl EpubForm {
    /// The form of the book an EPUB holds.
    pub fn new(infos: &EpubInfos) -> EpubForm {
        EpubForm {
            book: BookForm {
                name: infos.title.clone(),
                kind: Some(epub_type()),
                volume: edit::typed(infos.series_position),
                year: edit::typed(infos.year),
                overview: edit::typed(infos.description.as_ref()),
                lang: edit::typed(infos.language.as_ref()),
                isbn13: edit::typed(infos.isbn13.as_ref()),
                ..Default::default()
            },
            authors: infos.authors.join("\n"),
            series: edit::typed(infos.series.as_ref()),
            publisher: edit::typed(infos.publisher.as_ref()),
            suggested_series: None,
            source: None,
        }
    }

    /// What is wrong with the form, else `None`: it can be imported.
    pub fn problem(&self) -> Option<&'static str> {
        match self.book.name.trim().is_empty() {
            true => Some("A title is required."),
            false => self.book.problem(),
        }
    }

    /// The names of the authors typed, each once whatever its case.
    pub fn author_names(&self) -> Vec<String> {
        distinct(self.authors.lines())
    }

    /// What to search online for suggestions
    /// ([`Lookup::search_book`](crate::app::lookup::Lookup::search_book)): its title,
    /// its first author, its ISBN.
    pub fn search(&self) -> BookSearch {
        BookSearch {
            title: self.book.name.trim().to_owned(),
            author: self.author_names().into_iter().next().unwrap_or_default(),
            isbn13: self.book.isbn13.trim().to_owned(),
        }
    }

    /// The series suggested, unless another one was typed since.
    pub(super) fn known_series(&self) -> Option<&Serie> {
        (self.suggested_series.as_ref()).filter(|serie| folded(&serie.name) == folded(&self.series))
    }

    /// The value of `field`, as it shows.
    fn value(&self, field: BookField) -> String {
        let book = &self.book;
        let value = match field {
            BookField::Title => &book.name,
            BookField::Authors => return self.author_names().join(", "),
            BookField::Year => &book.year,
            BookField::Language => &book.lang,
            BookField::Isbn13 => &book.isbn13,
            BookField::Description => &book.overview,
            BookField::Pages => &book.pages,
            BookField::Series => &self.series,
            BookField::SeriesPosition => &book.volume,
            BookField::OriginalTitle => &book.original,
            BookField::OpenLibraryEdition => &book.openlibrary_edition_id,
            BookField::OpenLibraryWork => &book.openlibrary_work_id,
            BookField::GoogleBooksVolume => &book.google_books_volume_id,
            BookField::Asin => &book.asin,
            BookField::SourceMetadata => return edit::typed(self.source.as_ref().map(|s| &s.name)),
        };
        value.trim().to_owned()
    }

    /// The fields a book found online would change, in order: those it says something
    /// of that differ from the form's.
    pub fn changes(&self, suggestion: &BookSuggestion) -> Vec<BookFieldChange> {
        let Some(found) = Suggested::new(suggestion) else {
            return Vec::new();
        };
        let same = |field, current: &str, suggested: &str| match field {
            // Whatever their order and case.
            BookField::Authors => {
                let folded_all = |names: Vec<String>| -> HashSet<String> {
                    names.iter().map(|name| folded(name)).collect()
                };
                folded_all(self.author_names()) == folded_all(found.authors())
            }
            // What the source says, not its name.
            BookField::SourceMetadata => {
                let empty = Map::new();
                let current = self.source.as_ref().map_or(&empty, |source| &source.params);
                found.params() == Some(current)
            }
            _ => current == suggested,
        };
        (BookField::ALL.into_iter())
            .filter_map(|field| {
                let (current, suggested) = (self.value(field), found.value(field));
                if suggested.is_empty() || same(field, &current, &suggested) {
                    return None;
                }
                Some(BookFieldChange {
                    field,
                    label: field.label().to_owned(),
                    effect: match current.is_empty() {
                        true => FieldEffect::Add,
                        false => FieldEffect::Modify,
                    },
                    current: match current.is_empty() {
                        true => "Not set".to_owned(),
                        false => current,
                    },
                    suggested,
                })
            })
            .collect()
    }

    /// Puts the values of a book found online in `fields`: one of
    /// [`Self::changes`]'s, or all of them. A field it says nothing of stays as it is.
    /// The place in the series comes with the series suggested, which keeps its ids.
    pub fn apply(&mut self, suggestion: &BookSuggestion, fields: &[BookField]) {
        let Some(found) = Suggested::new(suggestion) else {
            return;
        };
        for &field in fields {
            let value = found.value(field);
            if value.is_empty() {
                continue;
            }
            let book = &mut self.book;
            match field {
                BookField::Title => book.name = value,
                BookField::Authors => self.authors = found.authors().join("\n"),
                BookField::Year => book.year = value,
                BookField::Language => book.lang = value,
                BookField::Isbn13 => book.isbn13 = value,
                BookField::Description => book.overview = value,
                BookField::Pages => book.pages = value,
                BookField::Series => {}
                BookField::SeriesPosition => book.volume = value,
                BookField::OriginalTitle => book.original = value,
                BookField::OpenLibraryEdition => book.openlibrary_edition_id = value,
                BookField::OpenLibraryWork => book.openlibrary_work_id = value,
                BookField::GoogleBooksVolume => book.google_books_volume_id = value,
                BookField::Asin => book.asin = value,
                BookField::SourceMetadata => {
                    self.source = found.params().map(|params| SourceMetadata {
                        name: found.source.to_owned(),
                        params: params.clone(),
                    });
                }
            }
            if matches!(field, BookField::Series | BookField::SeriesPosition)
                && let Some(serie) = found.series()
            {
                self.series = serie.name.trim().to_owned();
                self.suggested_series = Some(serie.clone());
            }
        }
    }

    /// The book as the server creates it, in clear: its `people` and its `serie` by id,
    /// `epub` being what the EPUB says that a book has no field for.
    pub(super) fn book(
        &self,
        people: &[String],
        serie: Option<&str>,
        epub: Value,
    ) -> ItemWithRelations<Book> {
        // An empty book changed as the form's edit would.
        let set = self.book.change(&Book::default());
        let mut params = (self.source.as_ref())
            .map(|source| source.params.clone())
            .unwrap_or_default();
        params.insert("epub".to_owned(), epub);
        let book = Book {
            name: self.book.name.trim().to_owned(),
            kind: set.kind,
            serie_ref: serie.map(str::to_owned),
            // The server refuses a place without a series.
            volume: set.volume.filter(|_| serie.is_some()),
            chapter: set.chapter.filter(|_| serie.is_some()),
            year: set.year,
            airdate: set.airdate,
            overview: set.overview,
            pages: set.pages,
            params: Some(Value::Object(params)),
            lang: set.lang,
            original: set.original,
            isbn13: set.isbn13,
            openlibrary_edition_id: set.openlibrary_edition_id,
            openlibrary_work_id: set.openlibrary_work_id,
            google_books_volume_id: set.google_books_volume_id,
            asin: set.asin,
            otherids: set.otherids,
            ..Default::default()
        };
        let people = (!people.is_empty()).then(|| super::references(people));
        ItemWithRelations {
            item: book,
            relations: people.map(|people| crate::types::Relations {
                people: Some(people),
                ..Default::default()
            }),
        }
    }
}
