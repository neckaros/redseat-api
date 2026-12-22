//! Books libraries as their screens show them, like a reading app's library: a home
//! (continue reading, recently added, unread, a shelf per series, genres), every book
//! in a chosen order, and a book's page.
//!
//! [`Bookshelf`] holds a library's books read from the copy ([`ServerCopy::bookshelf`]);
//! [`Bookshelf::home`] and [`Bookshelf::books`] build what the screens draw without
//! reading again. [`ServerCopy::book_page`] reads one book's page,
//! [`ServerCopy::book_files`] the files Read opens, and [`ServerCopy::set_book_read`]
//! changes what the user read. Read them again when a [`super::Change`] of the library
//! comes.
//!
//! A book's authors are the people it names, apart from its characters (the server
//! seldom gives roles for books). How far the user is in a book is the progress of
//! its file read last ([`BookFile`]): a page out of its pages when the file has them.
//!
//! A book's file is read in the app when it is an album, a ZIP of images
//! ([`AlbumReader`], [`album`]); an EPUB or a PDF opens in another app.

pub mod album;

pub use album::{AlbumReader, Turn, is_album};

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use crate::error::Result;
use crate::library::MediaItem;
use crate::mirror::{Action, BookChange, BookFile, FileLinks};
use crate::types::book::{Book, BookType};
use crate::types::element_type::ElementType;
use crate::types::library::{LibraryRole, LibraryType, ServerLibraryForRead};
use crate::types::media::{FileType, MediaQuery, RsSort, SqlOrder};
use crate::types::other_ids::OtherIds;
use crate::types::person::{Person, PersonType};
use crate::types::serie::{Serie, SerieType};
use crate::types::tag::Tag;
use crate::types::{ItemWithRelations, Relations};

use super::ServerCopy;
use super::catalog::{Fact, GENRE_SHELVES, SHELF_LIMIT, TitleSearch};
use super::details::{Chip, RelationKind};
use super::filter::{self, NamedRelation, Relation};
use super::{edit, text, tracks};

/// A genre needs this many books for a shelf of its own.
const GENRE_MIN: usize = 3;
/// A series needs this many books for a shelf of its own.
const SERIES_MIN: usize = 2;
/// Series the home shows a shelf for, at most.
pub const SERIES_SHELVES: usize = 4;
/// Read less than this far, with its pages unknown, a book shows a sliver of progress.
const STARTED: f32 = 0.02;
/// Files of a book read at most.
const MAX_FILES: usize = 100;

/// A book on a shelf or in the grid.
#[derive(Debug, Clone, PartialEq)]
pub struct BookTile {
    pub book: Book,
    /// Under the name: its authors, else its year; its place on a series' shelf
    /// ("Book 2").
    pub subtitle: String,
    /// How far the user is, from 0 to 1, while reading it.
    pub progress: Option<f32>,
    /// The user read it.
    pub read: bool,
    /// It has a file to read.
    pub available: bool,
}

/// Which shelf it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BookShelfKind {
    ContinueReading,
    RecentlyAdded,
    Unread,
    /// The books of a series (its id), in order.
    Series(String),
    /// The books of a tag (its id).
    Genre(String),
}

/// A row of books under a heading.
#[derive(Debug, Clone, PartialEq)]
pub struct BookShelf {
    pub kind: BookShelfKind,
    pub heading: String,
    pub tiles: Vec<BookTile>,
}

/// A books library's home: the shelves that have books.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BooksHome {
    pub shelves: Vec<BookShelf>,
}

/// The order of every book.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BookSort {
    #[default]
    Title,
    /// By the first author, then each author's series in order.
    Author,
    Added,
    Published,
}

impl BookSort {
    pub const ALL: [BookSort; 4] = [
        BookSort::Title,
        BookSort::Author,
        BookSort::Added,
        BookSort::Published,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BookSort::Title => "Title",
            BookSort::Author => "Author",
            BookSort::Added => "Recently Added",
            BookSort::Published => "Publication Date",
        }
    }
}

/// Which books show, by what the user read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReadFilter {
    #[default]
    All,
    Unread,
    Read,
}

impl ReadFilter {
    pub const ALL: [ReadFilter; 3] = [ReadFilter::All, ReadFilter::Unread, ReadFilter::Read];

    pub fn label(self) -> &'static str {
        match self {
            ReadFilter::All => "All",
            ReadFilter::Unread => "Unread",
            ReadFilter::Read => "Read",
        }
    }
}

/// How far the user is in a book: its file read last.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Reading {
    /// From 0 to 1.
    ratio: f32,
    /// The page, out of the pages, when the file has them.
    page: Option<(u64, u64)>,
    /// When its file changed (Unix ms): the latest read first.
    at: i64,
}

/// A book of a bookshelf, with what its screens need.
#[derive(Debug, Clone)]
struct Entry {
    book: Book,
    /// Its authors' ids, in the book's order.
    authors: Vec<String>,
    /// Its characters' ids.
    characters: Vec<String>,
    /// Its tags' ids: its genres.
    genres: Vec<String>,
    available: bool,
    reading: Option<Reading>,
}

impl Entry {
    fn new(book: ItemWithRelations<Book>, links: &FileLinks) -> Entry {
        let files = links.books.get(&book.item.id);
        let authors = author_ids(book.relations.as_ref());
        let characters = (person_ids(book.relations.as_ref()).into_iter())
            .filter(|id| !authors.contains(id))
            .collect();
        Entry {
            authors,
            characters,
            genres: tag_ids(book.relations.as_ref()),
            available: files.is_some_and(|files| !files.is_empty()),
            reading: files.and_then(|files| reading(&book.item, files)),
            book: book.item,
        }
    }

    fn read(&self) -> bool {
        is_read(self.book.watched)
    }
}

/// A books library's books, read from the copy ([`ServerCopy::bookshelf`]).
#[derive(Debug, Clone)]
pub struct Bookshelf {
    entries: Vec<Entry>,
    /// Tag names by id.
    genres: HashMap<String, String>,
    /// The library's people, by id.
    people: HashMap<String, Person>,
    /// The library's series, by id.
    series: HashMap<String, Serie>,
}

impl Bookshelf {
    /// A bookshelf of `books`, with the library's tags, people and series, and the
    /// files of each book.
    pub fn new(
        books: Vec<ItemWithRelations<Book>>,
        tags: &[Tag],
        people: Vec<Person>,
        series: Vec<Serie>,
        links: &FileLinks,
    ) -> Bookshelf {
        let entries = (books.into_iter())
            .map(|book| Entry::new(book, links))
            .collect();
        Bookshelf {
            entries,
            genres: (tags.iter())
                .map(|tag| (tag.id.clone(), tag.name.clone()))
                .collect(),
            people: (people.into_iter())
                .map(|person| (person.id.clone(), person))
                .collect(),
            series: (series.into_iter())
                .map(|serie| (serie.id.clone(), serie))
                .collect(),
        }
    }

    /// How many books it has.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The home: the books being read, the last added, the unread ones (once some
    /// are read), a shelf per series, then per genre.
    pub fn home(&self) -> BooksHome {
        let mut reading: Vec<&Entry> = (self.entries.iter())
            .filter(|e| !e.read() && e.reading.is_some())
            .collect();
        reading.sort_by_key(|e| Reverse(e.reading.map(|r| r.at)));
        let recent = self.by_added(|_| true);
        let mut shelves = vec![
            self.shelf(BookShelfKind::ContinueReading, "Continue Reading", &reading),
            self.shelf(BookShelfKind::RecentlyAdded, "Recently Added", &recent),
        ];
        // Until something is read, the unread books are every book again.
        if self.entries.iter().any(Entry::read) {
            let unread = self.by_added(|e| !e.read());
            shelves.push(self.shelf(BookShelfKind::Unread, "Unread", &unread));
        }
        shelves.extend(self.series_shelves());
        shelves.extend(self.genre_shelves());
        shelves.retain(|shelf| !shelf.tiles.is_empty());
        BooksHome { shelves }
    }

    /// Every book matching `filter`, in `order`.
    pub fn books(&self, order: BookSort, filter: ReadFilter) -> Vec<BookTile> {
        self.search(order, filter, &TitleSearch::default())
    }

    /// The books matching `filter` and `search` (a text in their names or their
    /// authors' names; genres, authors and series each must have), in `order`.
    pub fn search(
        &self,
        order: BookSort,
        filter: ReadFilter,
        search: &TitleSearch,
    ) -> Vec<BookTile> {
        let text = filter::fold(search.text.trim());
        let mut entries: Vec<&Entry> = (self.entries.iter())
            .filter(|e| match filter {
                ReadFilter::All => true,
                ReadFilter::Unread => !e.read(),
                ReadFilter::Read => e.read(),
            })
            .filter(|e| {
                text.is_empty()
                    || filter::fold(&e.book.name).contains(&text)
                    || (self.author_names(e).iter()).any(|name| filter::fold(name).contains(&text))
            })
            .filter(|e| {
                (search.relations.iter()).all(|named| match &named.relation {
                    Relation::Tag(id) => e.genres.contains(id),
                    Relation::Person(id) => e.authors.contains(id),
                    Relation::Serie(id) => e.book.serie_ref.as_ref() == Some(id),
                })
            })
            .collect();
        self.sort(&mut entries, order);
        entries.into_iter().map(|e| self.tile(e)).collect()
    }

    /// The books `person` wrote or is a character of, the latest published first,
    /// each with what they are in it: `Author` or `Character`.
    pub fn credits(&self, person: &str) -> Vec<(BookTile, PersonType)> {
        let mut entries: Vec<&Entry> = (self.entries.iter())
            .filter(|e| e.authors.iter().chain(&e.characters).any(|id| id == person))
            .collect();
        self.sort(&mut entries, BookSort::Published);
        (entries.into_iter())
            .map(|e| {
                let role = if e.authors.iter().any(|id| id == person) {
                    PersonType::Author
                } else {
                    PersonType::Character
                };
                (self.tile(e), role)
            })
            .collect()
    }

    fn sort(&self, entries: &mut [&Entry], order: BookSort) {
        let name = |e: &&Entry| e.book.name.to_lowercase();
        match order {
            BookSort::Title => entries.sort_by_cached_key(name),
            BookSort::Author => entries.sort_by_cached_key(|e| {
                let author = (self.author_names(e).first())
                    .map(|a| a.to_lowercase())
                    .unwrap_or_default();
                let serie = (e.book.serie_ref.as_ref())
                    .and_then(|id| self.series.get(id))
                    .map(|s| s.name.to_lowercase());
                // Without an author last; an author's series together, in order.
                (
                    author.is_empty(),
                    author,
                    serie,
                    volume_key(&e.book),
                    name(e),
                )
            }),
            BookSort::Added => entries.sort_by_key(|e| Reverse(e.book.added)),
            BookSort::Published => entries.sort_by_cached_key(|e| {
                // Without a year last, then the latest first.
                (
                    e.book.year.is_none(),
                    Reverse(e.book.year),
                    Reverse(e.book.airdate),
                    name(e),
                )
            }),
        }
    }

    /// What a search field offers for what was typed: the authors, genres and series
    /// of these books whose name matches, `per_kind` of each at most, the ones already
    /// `picked` left out ([`filter::suggestions`]).
    pub fn suggestions(
        &self,
        typed: &str,
        picked: &[NamedRelation],
        per_kind: usize,
    ) -> Vec<NamedRelation> {
        let mut authors = HashSet::new();
        let mut genres = HashSet::new();
        let mut series = HashSet::new();
        for entry in &self.entries {
            authors.extend(entry.authors.iter());
            genres.extend(entry.genres.iter());
            series.extend(entry.book.serie_ref.iter());
        }
        let named = |relation: Relation, name: Option<&String>| {
            Some(NamedRelation {
                relation,
                name: name?.clone(),
            })
        };
        let choices: Vec<filter::Suggestible> = (authors.into_iter())
            .filter_map(|id| {
                named(
                    Relation::Person(id.clone()),
                    self.people.get(id).map(|p| &p.name),
                )
            })
            .chain(
                (genres.into_iter())
                    .filter_map(|id| named(Relation::Tag(id.clone()), self.genres.get(id))),
            )
            .chain((series.into_iter()).filter_map(|id| {
                named(
                    Relation::Serie(id.clone()),
                    self.series.get(id).map(|s| &s.name),
                )
            }))
            .map(Into::into)
            .collect();
        filter::suggestions(typed, &choices, picked, per_kind)
    }

    /// A person of the library: an author's portrait for a suggestion or a token.
    pub fn person(&self, id: &str) -> Option<&Person> {
        self.people.get(id)
    }

    /// A series of the library: its poster for a suggestion or a token.
    pub fn serie(&self, id: &str) -> Option<&Serie> {
        self.series.get(id)
    }

    fn tile(&self, entry: &Entry) -> BookTile {
        let authors = self.author_names(entry);
        let subtitle = if authors.is_empty() {
            (entry.book.year)
                .map(|year| year.to_string())
                .unwrap_or_default()
        } else {
            authors.join(", ")
        };
        BookTile {
            book: entry.book.clone(),
            subtitle,
            progress: (!entry.read())
                .then_some(entry.reading)
                .flatten()
                .map(|r| r.ratio),
            read: entry.read(),
            available: entry.available,
        }
    }

    fn shelf(&self, kind: BookShelfKind, heading: &str, entries: &[&Entry]) -> BookShelf {
        BookShelf {
            kind,
            heading: heading.to_owned(),
            tiles: (entries.iter())
                .take(SHELF_LIMIT)
                .map(|e| self.tile(e))
                .collect(),
        }
    }

    /// The books `keep` keeps, the last added first.
    fn by_added(&self, keep: impl Fn(&Entry) -> bool) -> Vec<&Entry> {
        let mut entries: Vec<&Entry> = self.entries.iter().filter(|e| keep(e)).collect();
        entries.sort_by_key(|e| Reverse(e.book.added));
        entries
    }

    /// A shelf for each series with the most books, the series with a book added last
    /// first; each in order, its tiles saying their place ("Book 2").
    fn series_shelves(&self) -> Vec<BookShelf> {
        let mut by_serie: HashMap<&str, Vec<&Entry>> = HashMap::new();
        for entry in &self.entries {
            if let Some(serie) = &entry.book.serie_ref {
                by_serie.entry(serie).or_default().push(entry);
            }
        }
        let mut series: Vec<(&str, Vec<&Entry>)> = (by_serie.into_iter())
            .filter(|(id, books)| books.len() >= SERIES_MIN && self.series.contains_key(*id))
            .collect();
        series.sort_by_key(|(id, books)| {
            let added = books.iter().map(|e| e.book.added).max();
            (Reverse(added), self.series[*id].name.to_lowercase())
        });
        (series.into_iter())
            .take(SERIES_SHELVES)
            .map(|(id, mut books)| {
                books.sort_by_cached_key(|e| (volume_key(&e.book), e.book.name.to_lowercase()));
                let mut shelf = self.shelf(
                    BookShelfKind::Series(id.to_owned()),
                    &self.series[id].name,
                    &books,
                );
                for tile in &mut shelf.tiles {
                    if let Some(place) = place_in_series(&tile.book) {
                        tile.subtitle = place;
                    }
                }
                shelf
            })
            .collect()
    }

    /// A shelf for each of the genres with the most books.
    fn genre_shelves(&self) -> Vec<BookShelf> {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for entry in &self.entries {
            for genre in &entry.genres {
                *counts.entry(genre).or_default() += 1;
            }
        }
        let mut genres: Vec<(&str, usize)> = (counts.into_iter())
            .filter(|(id, count)| *count >= GENRE_MIN && self.genres.contains_key(*id))
            .collect();
        genres.sort_by_key(|(id, count)| (Reverse(*count), self.genres[*id].to_lowercase()));
        (genres.into_iter())
            .take(GENRE_SHELVES)
            .map(|(id, _)| {
                let books = self.by_added(|e| e.genres.iter().any(|g| g == id));
                self.shelf(
                    BookShelfKind::Genre(id.to_owned()),
                    &self.genres[id],
                    &books,
                )
            })
            .collect()
    }

    fn author_names(&self, entry: &Entry) -> Vec<String> {
        (entry.authors.iter())
            .filter_map(|id| self.people.get(id).map(|p| p.name.clone()))
            .collect()
    }

    fn genre_names(&self, entry: &Entry) -> Vec<String> {
        (entry.genres.iter())
            .filter_map(|id| self.genres.get(id).cloned())
            .collect()
    }
}

/// What the user may do with a library's books, by their role in it (a library
/// without roles is the server admin's).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BookAccess {
    /// Change a book: its people, tags and series (the server's admin role).
    pub edit: bool,
    /// Add books to the library (the write role).
    pub add: bool,
    /// Add books found in the sources ([`super::lookup`]): with `add`, not in an
    /// encrypted library (their names would go in clear, and the server matches
    /// people and tags by name).
    pub lookup: bool,
}

pub fn book_access(library: &ServerLibraryForRead) -> BookAccess {
    let (edit, add) = match &library.roles {
        None => (true, true),
        Some(roles) => (
            roles.contains(&LibraryRole::Admin),
            (roles.iter()).any(|r| matches!(r, LibraryRole::Admin | LibraryRole::Write)),
        ),
    };
    BookAccess {
        edit,
        add,
        lookup: add && !library.is_crypted(),
    }
}

/// A book's page.
#[derive(Debug, Clone, PartialEq)]
pub struct BookPage {
    pub book: Book,
    pub authors: Vec<Person>,
    /// Its characters: the people it names apart from its authors, in the book's order.
    pub characters: Vec<Person>,
    /// Its series, and its place in it ("Book 2") when known.
    pub series: Option<SeriesPlace>,
    /// "2012 · Fantasy, Mystery · 480 pages".
    pub meta: String,
    pub genres: Vec<String>,
    /// Its description, in paragraphs.
    pub overview: Vec<String>,
    pub read: bool,
    /// The user's rating, 1 to 10 ([`ServerCopy::title_rating`]).
    pub rating: Option<u8>,
    /// How far the user is, from 0 to 1, while reading it.
    pub progress: Option<f32>,
    /// "Page 42 of 310" while reading it, when its file has pages.
    pub reading: Option<String>,
    /// Its files, the one Read opens first.
    pub files: Vec<BookFileRow>,
    /// The books of its series, in order, this one included.
    pub in_series: Vec<BookTile>,
    /// Type, published, pages, language, ISBN...
    pub facts: Vec<Fact>,
    /// Which way its pages turn, for an album read in the app.
    pub direction: ReadingDirection,
    /// Its people, its series (its place in it as detail) and its tags, as chips the
    /// user removes, with an "Add" field ([`super::details::book_add_choices`]).
    pub chips: Vec<Chip>,
}

/// Which way a book's pages turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReadingDirection {
    #[default]
    LeftToRight,
    /// A manga's: the next page is on the left.
    RightToLeft,
}

/// Which way `book`'s pages turn: right to left for a manga or a doujinshi.
///
/// Its own type decides when it is precise. A generic `book`, another value or none
/// (plugins often say "book" whatever it is) leaves it to its series' type: a manga
/// or a doujinshi series, unless it comes from Korea, China or Taiwan (AniList types
/// a manhwa `manga`, with its `country` in the series' params). Change the book's or
/// its series' type to change it.
pub fn reading_direction(book: &Book, serie: Option<&Serie>) -> ReadingDirection {
    let right_to_left = match &book.kind {
        Some(BookType::Manga | BookType::Doujinshi) => true,
        Some(BookType::Comic | BookType::Manhwa | BookType::Manhua | BookType::LightNovel) => false,
        Some(BookType::Book | BookType::Custom(_)) | None => serie.is_some_and(|serie| {
            let country = (serie.params.as_ref())
                .and_then(|params| params["country"].as_str())
                .map(str::to_ascii_uppercase);
            let from_mainland_asia = matches!(country.as_deref(), Some("KR" | "CN" | "TW"));
            matches!(serie.kind, Some(SerieType::Manga | SerieType::Doujinshi))
                && !from_mainland_asia
        }),
    };
    if right_to_left {
        ReadingDirection::RightToLeft
    } else {
        ReadingDirection::LeftToRight
    }
}

/// The values of a book's edit form, as the user types them: numbers as text, parsed
/// by [`Self::change`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BookForm {
    pub name: String,
    pub kind: Option<BookType>,
    pub volume: String,
    pub chapter: String,
    pub year: String,
    /// Its publication date, Unix ms.
    pub airdate: Option<i64>,
    pub overview: String,
    pub pages: String,
    pub lang: String,
    /// Its original title.
    pub original: String,
    pub isbn13: String,
    pub openlibrary_edition_id: String,
    pub openlibrary_work_id: String,
    pub google_books_volume_id: String,
    pub asin: String,
    /// Its ids in other sources, `source:id`.
    pub otherids: Vec<String>,
}

impl BookForm {
    pub fn new(book: &Book) -> BookForm {
        BookForm {
            name: book.name.clone(),
            kind: book.kind.clone(),
            volume: edit::typed(book.volume),
            chapter: edit::typed(book.chapter),
            year: edit::typed(book.year.filter(|y| *y != 0)),
            airdate: book.airdate,
            overview: edit::typed(book.overview.as_ref()),
            pages: edit::typed(book.pages),
            lang: edit::typed(book.lang.as_ref()),
            original: edit::typed(book.original.as_ref()),
            isbn13: edit::typed(book.isbn13.as_ref()),
            openlibrary_edition_id: edit::typed(book.openlibrary_edition_id.as_ref()),
            openlibrary_work_id: edit::typed(book.openlibrary_work_id.as_ref()),
            google_books_volume_id: edit::typed(book.google_books_volume_id.as_ref()),
            asin: edit::typed(book.asin.as_ref()),
            otherids: edit::ids(&book.otherids),
        }
    }

    /// What is wrong with a number typed: the field's message, else `None`.
    pub fn problem(&self) -> Option<&'static str> {
        let number = |text: &str| text.trim().is_empty() || parse_number(text).is_some();
        edit::problem([
            (
                number(&self.volume),
                "The volume is a number, like 3 or 3.5.",
            ),
            (
                number(&self.chapter),
                "The chapter is a number, like 12 or 12.5.",
            ),
            (edit::is_whole::<u16>(&self.year), edit::YEAR),
            (
                edit::is_whole::<u32>(&self.pages),
                "The pages are a number, like 310.",
            ),
        ])
    }

    /// What it changes in `book` (as read from the copy): the fields that differ. An
    /// emptied name, type, number or date changes nothing (the server cannot clear a
    /// field), nor does a number that does not read ([`Self::problem`]); an emptied
    /// text (description, language, ISBN...) goes as empty. Queue it with
    /// [`ServerCopy::update_book`].
    pub fn change(&self, book: &Book) -> BookChange {
        let before = BookForm::new(book);
        let mut change = BookChange::default();
        let name = self.name.trim();
        if !name.is_empty() && name != book.name {
            change.name = Some(name.to_owned());
        }
        if self.kind.is_some() && self.kind != book.kind {
            change.kind = self.kind.clone();
        }
        let number = |typed: &str, stored: Option<f64>| {
            parse_number(typed).filter(|value| Some(*value) != stored)
        };
        change.volume = number(&self.volume, book.volume);
        change.chapter = number(&self.chapter, book.chapter);
        change.year = edit::whole(&self.year, book.year);
        change.airdate = edit::chosen(&self.airdate, &before.airdate);
        change.overview = edit::text(&self.overview, &before.overview);
        change.pages = edit::whole(&self.pages, book.pages);
        change.lang = edit::text(&self.lang, &before.lang);
        change.original = edit::text(&self.original, &before.original);
        change.isbn13 = edit::text(&self.isbn13, &before.isbn13);
        change.openlibrary_edition_id =
            edit::text(&self.openlibrary_edition_id, &before.openlibrary_edition_id);
        change.openlibrary_work_id =
            edit::text(&self.openlibrary_work_id, &before.openlibrary_work_id);
        change.google_books_volume_id =
            edit::text(&self.google_books_volume_id, &before.google_books_volume_id);
        change.asin = edit::text(&self.asin, &before.asin);
        change.otherids = edit::list(&self.otherids, &before.otherids).map(OtherIds);
        change
    }
}

/// A volume or a chapter typed: "3", "3.5", "3,5".
fn parse_number(text: &str) -> Option<f64> {
    let value: f64 = text.trim().replace(',', ".").parse().ok()?;
    (value.is_finite() && value >= 0.).then_some(value)
}

/// A type a book can be given, for the edit form's choices.
#[derive(Debug, Clone, PartialEq)]
pub struct BookTypeChoice {
    pub kind: BookType,
    /// "Book", "Manga"...
    pub label: String,
    /// How its pages read: "Right to left", "Left to right", or, for a generic book,
    /// "As its series".
    pub hint: &'static str,
}

/// The types a book can be given, in the form's order: [`BookType::Book`], then
/// comics by tradition. A custom type is not offered.
pub fn book_type_choices() -> Vec<BookTypeChoice> {
    [
        BookType::Book,
        BookType::LightNovel,
        BookType::Comic,
        BookType::Manga,
        BookType::Manhwa,
        BookType::Manhua,
        BookType::Doujinshi,
    ]
    .into_iter()
    .map(|kind| {
        let label = book_type_label(&kind).unwrap_or_else(|| "Book".to_owned());
        let hint = match kind {
            BookType::Manga | BookType::Doujinshi => "Right to left",
            BookType::Book | BookType::Custom(_) => "As its series",
            _ => "Left to right",
        };
        BookTypeChoice { kind, label, hint }
    })
    .collect()
}

/// A book's type for its page: "Manga", "Light novel"... `None` for a generic book.
pub fn book_type_label(kind: &BookType) -> Option<String> {
    let label = match kind {
        BookType::Book => return None,
        BookType::LightNovel => "Light novel",
        BookType::Comic => "Comic",
        BookType::Manga => "Manga",
        BookType::Manhwa => "Manhwa",
        BookType::Manhua => "Manhua",
        BookType::Doujinshi => "Doujinshi",
        BookType::Custom(value) => {
            let value = value.replace('_', " ");
            let mut chars = value.trim().chars();
            return (chars.next()).map(|first| first.to_uppercase().chain(chars).collect());
        }
    };
    Some(label.to_owned())
}

/// A book's series on its page.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesPlace {
    pub serie: Serie,
    /// "Book 2", "Book 2.5", "Chapter 12".
    pub place: Option<String>,
}

/// A file of a book.
#[derive(Debug, Clone, PartialEq)]
pub struct BookFileRow {
    pub media: MediaItem,
    pub name: String,
    /// "EPUB · 2.1 MB · 310 pages".
    pub details: String,
    /// It is an album, read page by page in the app ([`AlbumReader`]).
    pub album: bool,
}

impl BookFileRow {
    pub fn new(media: MediaItem) -> BookFileRow {
        let item = &media.item;
        let mut parts = Vec::new();
        parts.extend(file_format(&item.mimetype, &item.name, &item.kind));
        if let Some(size) = item.size.filter(|s| *s > 0) {
            parts.push(text::bytes(size));
        }
        if let Some(pages) = item.pages.filter(|p| *p > 0) {
            parts.push(pages_label(pages as u64));
        }
        BookFileRow {
            name: item.name.clone(),
            details: parts.join(" · "),
            album: is_album(item),
            media,
        }
    }
}

/// A book's page from its copy, the library's tags, people and series, its files (the
/// one Read opens first) and the library's file links.
pub fn book_page(
    book: ItemWithRelations<Book>,
    others: Vec<ItemWithRelations<Book>>,
    tags: &[Tag],
    people: Vec<Person>,
    series: Vec<Serie>,
    files: Vec<MediaItem>,
    links: &FileLinks,
) -> BookPage {
    let entry = Entry::new(book.clone(), links);
    let people_ids = person_ids(book.relations.as_ref());
    // The book and the others of its series, read as the shelf reads them.
    let serie_ref = entry.book.serie_ref.clone();
    let in_series: Vec<ItemWithRelations<Book>> = (others.into_iter())
        .filter(|other| other.item.id != entry.book.id)
        .filter(|other| serie_ref.is_some() && other.item.serie_ref == serie_ref)
        .chain(std::iter::once(book))
        .collect();
    let shelf = Bookshelf::new(in_series, tags, people, series, links);
    let entry = &entry;
    let book = entry.book.clone();
    let genres = shelf.genre_names(entry);
    let authors: Vec<Person> = (entry.authors.iter())
        .filter_map(|id| shelf.people.get(id).cloned())
        .collect();
    let characters: Vec<Person> = (people_ids.iter())
        .filter(|id| !entry.authors.contains(id))
        .filter_map(|id| shelf.people.get(id).cloned())
        .collect();
    let series = (book.serie_ref.as_ref())
        .and_then(|id| shelf.series.get(id))
        .map(|serie| SeriesPlace {
            serie: serie.clone(),
            place: place_in_series(&book),
        });
    let mut in_series: Vec<&Entry> = match &series {
        Some(_) => shelf.entries.iter().collect(),
        None => Vec::new(),
    };
    in_series.sort_by_cached_key(|e| (volume_key(&e.book), e.book.name.to_lowercase()));
    let in_series: Vec<BookTile> = (in_series.into_iter())
        .map(|e| {
            let mut tile = shelf.tile(e);
            if let Some(place) = place_in_series(&e.book) {
                tile.subtitle = place;
            }
            tile
        })
        .collect();
    let read = entry.read();
    let reading = entry.reading.filter(|_| !read);
    let pages = book.pages.map(u64::from).filter(|p| *p > 0);
    let mut meta = Vec::new();
    meta.extend(book.year.map(|y| y.to_string()));
    if !genres.is_empty() {
        meta.push(
            genres
                .iter()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    meta.extend(pages.map(pages_label));
    let mut facts = Vec::new();
    let mut fact = |label: &str, value: Option<String>| {
        if let Some(value) = value.filter(|v| !v.trim().is_empty()) {
            facts.push(Fact {
                label: label.to_owned(),
                value,
            });
        }
    };
    let published = (book.airdate)
        .map(text::day)
        .or_else(|| book.year.map(|y| y.to_string()));
    fact("Type", book.kind.as_ref().and_then(book_type_label));
    fact("Published", published);
    fact("Publisher", publisher(&book));
    fact("Pages", pages.map(text::thousands));
    fact(
        "Language",
        book.lang.as_deref().and_then(tracks::language_name),
    );
    fact(
        "Original title",
        book.original.clone().filter(|o| *o != book.name),
    );
    fact("ISBN", book.isbn13.clone());
    let direction = reading_direction(&book, series.as_ref().map(|s| &s.serie));
    let chip = |kind: RelationKind, id: &str, name: Option<&str>, detail: Option<String>| Chip {
        kind,
        id: id.to_owned(),
        name: name.unwrap_or(id).to_owned(),
        detail,
        season: None,
        episode: None,
    };
    let mut chips: Vec<Chip> = (people_ids.iter())
        .map(|id| {
            let name = shelf.people.get(id).map(|p| p.name.as_str());
            chip(RelationKind::Person, id, name, None)
        })
        .collect();
    if let Some(serie) = &book.serie_ref {
        let name = shelf.series.get(serie).map(|s| s.name.as_str());
        chips.push(chip(
            RelationKind::Serie,
            serie,
            name,
            place_in_series(&book),
        ));
    }
    chips.extend((entry.genres.iter()).map(|id| {
        let name = shelf.genres.get(id).map(String::as_str);
        chip(RelationKind::Tag, id, name, None)
    }));
    BookPage {
        chips,
        rating: None,
        authors,
        characters,
        series,
        meta: meta.join(" · "),
        genres,
        overview: text::paragraphs(book.overview.as_deref().unwrap_or_default()),
        read,
        progress: reading.map(|r| r.ratio),
        reading: (reading.and_then(|r| r.page))
            .map(|(page, pages)| format!("Page {page} of {pages}")),
        files: files.into_iter().map(BookFileRow::new).collect(),
        in_series,
        facts,
        direction,
        book,
    }
}

/// Every person it names, its characters too, in the book's order.
fn person_ids(relations: Option<&Relations>) -> Vec<String> {
    let Some(relations) = relations else {
        return Vec::new();
    };
    let detailed = (relations.people_details.iter().flatten()).map(|p| p.person.id.clone());
    let referenced = (relations.people.iter().flatten()).map(|p| p.id.clone());
    let mut seen = HashSet::new();
    let mut ids: Vec<String> = detailed.chain(referenced).collect();
    ids.retain(|id| seen.insert(id.clone()));
    ids
}

/// Its authors' ids: the people it names, apart from its characters.
fn author_ids(relations: Option<&Relations>) -> Vec<String> {
    let Some(relations) = relations else {
        return Vec::new();
    };
    let character = |roles: &Option<Vec<PersonType>>| {
        (roles.iter().flatten()).next().is_some()
            && (roles.iter().flatten()).all(|role| *role == PersonType::Character)
    };
    let detailed = (relations.people_details.iter().flatten())
        .filter(|p| !character(&p.roles))
        .map(|p| p.person.id.clone());
    let referenced = (relations.people.iter().flatten()).map(|p| p.id.clone());
    let mut seen = HashSet::new();
    let mut ids: Vec<String> = detailed.collect();
    let characters: HashSet<String> = (relations.people_details.iter().flatten())
        .filter(|p| character(&p.roles))
        .map(|p| p.person.id.clone())
        .collect();
    ids.extend(referenced.filter(|id| !characters.contains(id)));
    ids.retain(|id| seen.insert(id.clone()));
    ids
}

fn tag_ids(relations: Option<&Relations>) -> Vec<String> {
    (relations
        .and_then(|r| r.tags.as_ref())
        .into_iter()
        .flatten())
    .map(|tag| tag.id.clone())
    .collect()
}

/// A `watched` date means read; the server and older copies say 0 for not.
fn is_read(watched: Option<i64>) -> bool {
    watched.is_some_and(|date| date > 0)
}

/// How far the user is in a book: its file read last, when started and not at its
/// last page.
fn reading(book: &Book, files: &[BookFile]) -> Option<Reading> {
    let file = (files.iter())
        .filter(|f| f.progress.is_some())
        .max_by_key(|f| f.modified)?;
    let progress = file.progress?;
    let pages = file.pages.or(book.pages.map(u64::from)).filter(|p| *p > 0);
    match pages {
        Some(pages) if progress >= pages => None,
        Some(pages) => Some(Reading {
            ratio: (progress as f32 / pages as f32).max(STARTED),
            page: Some((progress, pages)),
            at: file.modified,
        }),
        None => Some(Reading {
            ratio: STARTED,
            page: None,
            at: file.modified,
        }),
    }
}

/// Its place in its series: "Book 2", "Book 2.5", or "Chapter 12".
pub fn place_in_series(book: &Book) -> Option<String> {
    let number = |n: f64| text::decimals(n, 1);
    match (book.volume, book.chapter) {
        (Some(volume), _) => Some(format!("Book {}", number(volume))),
        (None, Some(chapter)) => Some(format!("Chapter {}", number(chapter))),
        (None, None) => None,
    }
}

/// Books of a series in order: by volume then chapter, those without either last.
fn volume_key(book: &Book) -> (bool, i64, i64) {
    let key = |n: Option<f64>| n.map(|n| (n * 1000.) as i64).unwrap_or(i64::MAX);
    (
        book.volume.is_none() && book.chapter.is_none(),
        key(book.volume),
        key(book.chapter),
    )
}

/// "480 pages", "1 page".
fn pages_label(pages: u64) -> String {
    match pages {
        1 => "1 page".to_owned(),
        n => format!("{} pages", text::thousands(n)),
    }
}

/// The publisher its EPUB names, when imported from one.
fn publisher(book: &Book) -> Option<String> {
    let params = book.params.as_ref()?;
    let publisher = params
        .pointer("/epub/publisher")
        .or_else(|| params.get("publisher"))?;
    publisher.as_str().map(|p| p.trim().to_owned())
}

/// A file's format, as a reader names it: "EPUB", "PDF", "CBZ", "Photo"...
fn file_format(mimetype: &str, name: &str, kind: &FileType) -> Option<String> {
    let known = match mimetype {
        "application/epub+zip" => Some("EPUB"),
        "application/pdf" => Some("PDF"),
        "application/vnd.comicbook+zip" | "application/x-cbz" => Some("CBZ"),
        "application/vnd.comicbook-rar" | "application/x-cbr" => Some("CBR"),
        "application/x-mobipocket-ebook" => Some("MOBI"),
        "application/vnd.amazon.ebook" => Some("AZW"),
        "text/plain" => Some("Text"),
        _ => None,
    };
    if let Some(known) = known {
        return Some(known.to_owned());
    }
    match kind {
        FileType::Photo => return Some("Photo".to_owned()),
        FileType::Video => return Some("Video".to_owned()),
        FileType::Album => return Some("Album".to_owned()),
        _ => {}
    }
    let extension = name.rsplit_once('.')?.1;
    (extension.len() <= 5 && extension.chars().all(|c| c.is_ascii_alphanumeric()))
        .then(|| extension.to_uppercase())
}

impl ServerCopy {
    /// A books library's books, from the copy: what its home and its grid show.
    /// `None` for another kind of library.
    pub async fn bookshelf(&self, library: &str) -> Result<Option<Bookshelf>> {
        let kind = self.mirror().library(library).await?.map(|l| l.kind);
        if kind != Some(LibraryType::Books) {
            return Ok(None);
        }
        let books = self.books(library).await?;
        let tags = self.tags(library).await?;
        let people = self.people(library).await?;
        let series = self.series_items(library).await?;
        let links = self.mirror().file_links(library).await?;
        Ok(Some(Bookshelf::new(books, &tags, people, series, &links)))
    }

    /// A book's page, from the copy. `None` when the copy does not have it.
    pub async fn book_page(&self, library: &str, book: &str) -> Result<Option<BookPage>> {
        let Some(found) = self.book(library, book).await? else {
            return Ok(None);
        };
        let others = match &found.item.serie_ref {
            Some(_) => self.books(library).await?,
            None => Vec::new(),
        };
        let tags = self.tags(library).await?;
        let people = self.people(library).await?;
        let series = self.series_items(library).await?;
        let files = self.book_files(library, book).await?;
        let links = self.mirror().file_links(library).await?;
        let rating = self.title_rating(library, &ElementType::Book, book).await?;
        Ok(Some(BookPage {
            rating,
            ..book_page(found, others, &tags, people, series, files, &links)
        }))
    }

    /// The files of a book, from the copy, the last added first: Read opens the
    /// first.
    pub async fn book_files(&self, library: &str, book: &str) -> Result<Vec<MediaItem>> {
        let query = MediaQuery {
            book: Some(book.to_owned()),
            sort: RsSort::Added,
            order: SqlOrder::DESC,
            ..Default::default()
        };
        self.medias(library, &query, 0, MAX_FILES).await
    }

    /// Marks a book read now, or not read: in the copy at once, which tells it as a
    /// change of the library, then on the server when it can be reached (the copy's
    /// action queue, offline too).
    pub async fn set_book_read(&self, library: &str, book: &str, read: bool) -> Result<()> {
        self.mirror().set_book_watched(library, book, read).await
    }

    /// Changes a book (its values, [`BookChange`]): in the copy at once, on the server when it can be reached (the copy's
    /// action queue, offline too; the server's admin role, [`BookAccess::edit`]).
    /// Nothing for an empty change. Make it with [`BookForm::change`].
    pub async fn update_book(&self, library: &str, book: &str, change: BookChange) -> Result<()> {
        if change.is_empty() {
            return Ok(());
        }
        let action = Action::BookUpdate {
            book: book.to_owned(),
            data: Box::new(change),
        };
        self.queue(library, vec![action]).await
    }

    /// The library's series, without their relations.
    async fn series_items(&self, library: &str) -> Result<Vec<Serie>> {
        let series = self.series(library).await?;
        Ok(series.into_iter().map(|serie| serie.item).collect())
    }
}

#[cfg(test)]
mod tests;
