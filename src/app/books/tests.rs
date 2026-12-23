//! The bookshelf's rules, on items built here.

use std::collections::HashMap;

use super::{BookShelfKind, BookSort, Bookshelf, ReadFilter, book_page};
use crate::app::catalog::TitleSearch;
use crate::app::filter::{NamedRelation, Relation};
use crate::app::text::paragraphs;
use crate::library::MediaItem;
use crate::mirror::{BookFile, FileLinks};
use crate::types::book::Book;
use crate::types::media::{Media, MediaItemReference};
use crate::types::person::{Person, PersonType, PersonWithRoles};
use crate::types::serie::Serie;
use crate::types::tag::Tag;
use crate::types::{ItemWithRelations, Relations};

fn book(id: &str, added: u64) -> Book {
    Book {
        id: id.into(),
        name: format!("Book {id}"),
        added,
        modified: added,
        ..Default::default()
    }
}

/// A book by `authors`, with `tags`.
fn by(book: Book, authors: &[&str], tags: &[&str]) -> ItemWithRelations<Book> {
    let refs = |ids: &[&str]| {
        Some(
            (ids.iter())
                .map(|id| MediaItemReference {
                    id: (*id).into(),
                    conf: None,
                    model: None,
                })
                .collect(),
        )
    };
    ItemWithRelations {
        item: book,
        relations: Some(Relations {
            people: refs(authors),
            tags: refs(tags),
            ..Default::default()
        }),
    }
}

fn person(id: &str, name: &str) -> Person {
    Person {
        id: id.into(),
        name: name.into(),
        ..Default::default()
    }
}

fn people() -> Vec<Person> {
    vec![
        person("sanderson", "Brandon Sanderson"),
        person("butcher", "Jim Butcher"),
        person("harry", "Harry Dresden"),
    ]
}

fn serie(id: &str, name: &str) -> Serie {
    serde_json::from_value(serde_json::json!({"id": id, "name": name})).unwrap()
}

fn tag(id: &str, name: &str) -> Tag {
    serde_json::from_value(serde_json::json!({"id": id, "name": name, "modified": 0, "added": 0, "generated": false, "path": format!("/{name}")}))
        .unwrap()
}

/// A file of a book: `(book, media, progress, pages, modified)`.
type File<'a> = (&'a str, &'a str, Option<u64>, Option<u64>, i64);

fn links(files: &[File]) -> FileLinks {
    let mut books: HashMap<String, Vec<BookFile>> = HashMap::new();
    for (book, media, progress, pages, modified) in files {
        books.entry((*book).into()).or_default().push(BookFile {
            media: (*media).into(),
            progress: *progress,
            pages: *pages,
            modified: *modified,
        });
    }
    FileLinks {
        books,
        ..Default::default()
    }
}

fn shelf(books: Vec<ItemWithRelations<Book>>, links: &FileLinks) -> Bookshelf {
    let tags = [tag("fantasy", "Fantasy"), tag("crime", "Crime")];
    let series = vec![serie("cinder", "The Cinder Spires")];
    Bookshelf::new(books, &tags, people(), series, links)
}

fn ids(tiles: &[super::BookTile]) -> Vec<&str> {
    tiles.iter().map(|t| t.book.id.as_str()).collect()
}

fn shelf_ids(home: &super::BooksHome, kind: BookShelfKind) -> Vec<String> {
    (home.shelves.iter())
        .find(|shelf| shelf.kind == kind)
        .map(|shelf| (shelf.tiles.iter()).map(|t| t.book.id.clone()).collect())
        .unwrap_or_default()
}

#[test]
fn the_home_continues_the_books_being_read_the_last_read_first() {
    let files = links(&[
        ("a", "ma", Some(10), Some(100), 5),
        ("b", "mb", Some(3), None, 9),
        // At its last page: done reading, not continued.
        ("c", "mc", Some(100), Some(100), 7),
        // Never opened.
        ("d", "md", None, Some(100), 8),
    ]);
    let mut read = book("e", 5);
    read.watched = Some(1);
    let books = vec![
        plain(book("a", 1)),
        plain(book("b", 2)),
        plain(book("c", 3)),
        plain(book("d", 4)),
        plain(read),
    ];
    let home = shelf(books, &files).home();
    assert_eq!(shelf_ids(&home, BookShelfKind::ContinueReading), ["b", "a"]);
    let reading = &home.shelves[0].tiles;
    assert_eq!(
        reading[0].progress,
        Some(super::STARTED),
        "pages unknown: a sliver"
    );
    assert_eq!(reading[1].progress, Some(0.1));
    assert_eq!(
        shelf_ids(&home, BookShelfKind::RecentlyAdded),
        ["e", "d", "c", "b", "a"]
    );
    assert_eq!(
        shelf_ids(&home, BookShelfKind::Unread),
        ["d", "c", "b", "a"]
    );
}

#[test]
fn unread_shows_once_something_is_read() {
    let home = shelf(vec![plain(book("a", 1))], &FileLinks::default()).home();
    assert!(shelf_ids(&home, BookShelfKind::Unread).is_empty());
    assert_eq!(home.shelves.len(), 1, "recently added only");
}

#[test]
fn a_series_shelf_has_its_books_in_order_with_their_place() {
    let in_series = |id: &str, volume: Option<f64>, added: u64| {
        let mut book = book(id, added);
        book.serie_ref = Some("cinder".into());
        book.volume = volume;
        plain(book)
    };
    let books = vec![
        in_series("two", Some(2.), 3),
        in_series("one", Some(1.), 1),
        in_series("novella", Some(1.5), 2),
        in_series("loose", None, 4),
    ];
    let home = shelf(books, &FileLinks::default()).home();
    let series = (home.shelves.iter())
        .find(|s| s.kind == BookShelfKind::Series("cinder".into()))
        .unwrap();
    assert_eq!(series.heading, "The Cinder Spires");
    assert_eq!(ids(&series.tiles), ["one", "novella", "two", "loose"]);
    let places: Vec<&str> = (series.tiles.iter()).map(|t| t.subtitle.as_str()).collect();
    assert_eq!(places, ["Book 1", "Book 1.5", "Book 2", ""]);

    // One book is no series shelf.
    let home = shelf(vec![in_series("one", Some(1.), 1)], &FileLinks::default()).home();
    assert!(!(home.shelves.iter()).any(|s| matches!(s.kind, BookShelfKind::Series(_))));
}

#[test]
fn a_genre_needs_three_books_for_a_shelf() {
    let books = vec![
        by(book("a", 1), &[], &["fantasy", "crime"]),
        by(book("b", 2), &[], &["fantasy"]),
        by(book("c", 3), &[], &["fantasy", "crime"]),
    ];
    let home = shelf(books, &FileLinks::default()).home();
    assert_eq!(
        shelf_ids(&home, BookShelfKind::Genre("fantasy".into())),
        ["c", "b", "a"]
    );
    assert!(shelf_ids(&home, BookShelfKind::Genre("crime".into())).is_empty());
}

#[test]
fn a_tile_names_the_authors_not_the_characters() {
    let mut credited = by(book("a", 1), &[], &[]);
    let relations = credited.relations.as_mut().unwrap();
    relations.people_details = Some(vec![
        PersonWithRoles {
            person: person("butcher", "Jim Butcher"),
            roles: Some(vec![PersonType::Author]),
            ..Default::default()
        },
        PersonWithRoles {
            person: person("harry", "Harry Dresden"),
            roles: Some(vec![PersonType::Character]),
            ..Default::default()
        },
    ]);
    // A reference to a character is no author either.
    relations.people = Some(vec![MediaItemReference {
        id: "harry".into(),
        conf: None,
        model: None,
    }]);
    let mut dated = book("b", 2);
    dated.year = Some(2012);
    let tiles = shelf(vec![credited, plain(dated)], &FileLinks::default())
        .books(BookSort::Title, ReadFilter::All);
    assert_eq!(tiles[0].subtitle, "Jim Butcher");
    assert_eq!(tiles[1].subtitle, "2012", "no author: the year");
}

#[test]
fn books_sort_by_author_with_each_series_in_order() {
    let mut first = book("first", 1);
    first.name = "Zeta".into();
    first.serie_ref = Some("cinder".into());
    first.volume = Some(1.);
    let mut second = book("second", 2);
    second.name = "Alpha".into();
    second.serie_ref = Some("cinder".into());
    second.volume = Some(2.);
    let books = vec![
        by(second, &["butcher"], &[]),
        by(book("other", 3), &["sanderson"], &[]),
        by(first, &["butcher"], &[]),
        plain(book("anonymous", 4)),
    ];
    let shelf = shelf(books, &FileLinks::default());
    assert_eq!(
        ids(&shelf.books(BookSort::Author, ReadFilter::All)),
        ["other", "first", "second", "anonymous"]
    );
    assert_eq!(
        ids(&shelf.books(BookSort::Title, ReadFilter::All)),
        ["second", "anonymous", "other", "first"]
    );
}

#[test]
fn books_filter_by_read_and_search_by_name_author_and_series() {
    let mut read = book("read", 1);
    read.watched = Some(1);
    let mut in_series = book("serie", 2);
    in_series.serie_ref = Some("cinder".into());
    let mut other = book("other", 3);
    other.original = Some("Der Andere".into());
    let books = vec![
        by(read, &["butcher"], &["crime"]),
        plain(in_series),
        by(other, &["sanderson"], &[]),
    ];
    let shelf = shelf(books, &FileLinks::default());
    assert_eq!(
        ids(&shelf.books(BookSort::Added, ReadFilter::Read)),
        ["read"]
    );
    assert_eq!(
        ids(&shelf.books(BookSort::Added, ReadFilter::Unread)),
        ["other", "serie"]
    );
    let search = |text: &str, relations: Vec<Relation>| TitleSearch {
        text: text.into(),
        relations: (relations.into_iter())
            .map(|relation| NamedRelation {
                relation,
                name: String::new(),
            })
            .collect(),
    };
    let found = |s: TitleSearch| -> Vec<String> {
        (shelf.search(BookSort::Title, ReadFilter::All, &s).iter())
            .map(|t| t.book.id.clone())
            .collect()
    };
    assert_eq!(found(search("butch", vec![])), ["read"], "an author's name");
    assert_eq!(found(search("book oth", vec![])), ["other"]);
    assert_eq!(
        found(search("andere", vec![])),
        ["other"],
        "its original name"
    );
    assert!(found(search("nothing", vec![])).is_empty());
    assert_eq!(
        found(search("", vec![Relation::Serie("cinder".into())])),
        ["serie"]
    );
    assert_eq!(
        found(search("", vec![Relation::Tag("crime".into())])),
        ["read"]
    );
    assert_eq!(
        found(search("", vec![Relation::Person("sanderson".into())])),
        ["other"]
    );

    let suggested = shelf.suggestions("c", &[], 5);
    let names: Vec<&str> = suggested.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"Crime"), "{names:?}");
    assert!(names.contains(&"The Cinder Spires"), "{names:?}");
}

#[test]
fn a_books_page_has_its_series_its_reading_and_its_facts() {
    let mut item = book("two", 2);
    item.name = "The Olympian Affair".into();
    item.serie_ref = Some("cinder".into());
    item.volume = Some(2.);
    item.year = Some(2023);
    item.pages = Some(656);
    item.lang = Some("en".into());
    item.isbn13 = Some("9780593438541".into());
    item.overview = Some("\"  First line\r\n  goes on.\r\n\r\n  Second.  \"".into());
    item.params = Some(serde_json::json!({"epub": {"publisher": "Ace"}}));
    let mut one = book("one", 1);
    one.serie_ref = Some("cinder".into());
    one.volume = Some(1.);
    let others = vec![plain(one), plain(book("loose", 3))];
    let file = MediaItem {
        item: Media {
            id: "m".into(),
            name: "olympian.epub".into(),
            mimetype: "application/epub+zip".into(),
            size: Some(2_200_000),
            ..Default::default()
        },
        relations: None,
    };
    let files = links(&[("two", "m", Some(42), Some(310), 1)]);
    let page = book_page(
        by(item, &["butcher"], &["fantasy"]),
        others,
        &[tag("fantasy", "Fantasy")],
        people(),
        vec![serie("cinder", "The Cinder Spires")],
        vec![file],
        &files,
    );
    assert_eq!(page.authors[0].name, "Jim Butcher");
    let series = page.series.as_ref().unwrap();
    assert_eq!(series.serie.name, "The Cinder Spires");
    assert_eq!(series.place.as_deref(), Some("Book 2"));
    assert_eq!(page.meta, "2023 · Fantasy · 656 pages");
    assert_eq!(page.reading.as_deref(), Some("Page 42 of 310"));
    assert_eq!(page.overview, ["First line goes on.", "Second."]);
    assert_eq!(ids(&page.in_series), ["one", "two"]);
    assert_eq!(page.files[0].details, "EPUB · 2.1 MB");
    let facts: Vec<(&str, &str)> = (page.facts.iter())
        .map(|fact| (fact.label.as_str(), fact.value.as_str()))
        .collect();
    assert_eq!(
        facts,
        [
            ("Published", "2023"),
            ("Publisher", "Ace"),
            ("Pages", "656"),
            ("Language", "English"),
            ("ISBN", "9780593438541"),
        ]
    );
}

#[test]
fn a_description_keeps_quotes_inside_it() {
    assert_eq!(paragraphs("\"A\" and \"B\""), ["\"A\" and \"B\""]);
    assert!(paragraphs("  ").is_empty());
}

fn plain(book: Book) -> ItemWithRelations<Book> {
    ItemWithRelations {
        item: book,
        relations: None,
    }
}

#[test]
fn a_manga_reads_right_to_left_by_its_type_or_its_series() {
    use crate::types::book::BookType;
    use crate::types::serie::SerieType;

    use super::{ReadingDirection, reading_direction};

    let book = |kind: Option<BookType>| Book {
        name: "Vol. 1".into(),
        kind,
        ..Default::default()
    };
    let serie = |kind: SerieType, country: Option<&str>| Serie {
        name: "A series".into(),
        kind: Some(kind),
        params: country.map(|country| serde_json::json!({ "country": country })),
        ..Default::default()
    };
    let rtl = ReadingDirection::RightToLeft;
    let ltr = ReadingDirection::LeftToRight;

    // Its own type, when precise.
    assert_eq!(reading_direction(&book(Some(BookType::Manga)), None), rtl);
    assert_eq!(
        reading_direction(&book(Some(BookType::Doujinshi)), None),
        rtl
    );
    let manga = serie(SerieType::Manga, Some("JP"));
    assert_eq!(
        reading_direction(&book(Some(BookType::Comic)), Some(&manga)),
        ltr
    );
    assert_eq!(reading_direction(&book(Some(BookType::Manhwa)), None), ltr);

    // A generic book, another value or none: its series' type.
    assert_eq!(
        reading_direction(&book(Some(BookType::Book)), Some(&manga)),
        rtl
    );
    let custom = book(Some(BookType::Custom("artist_cg".into())));
    assert_eq!(reading_direction(&custom, Some(&manga)), rtl);
    assert_eq!(reading_direction(&book(None), None), ltr);
    // AniList types a manhwa "manga", with its country.
    let manhwa = serie(SerieType::Manga, Some("KR"));
    assert_eq!(reading_direction(&book(None), Some(&manhwa)), ltr);
    let novel = serie(SerieType::Novel, Some("JP"));
    assert_eq!(reading_direction(&book(None), Some(&novel)), ltr);
}

#[test]
fn a_book_s_type_is_named_on_its_page_unless_generic() {
    use crate::types::book::BookType;

    use super::book_type_label;

    assert_eq!(book_type_label(&BookType::Manga).as_deref(), Some("Manga"));
    assert_eq!(
        book_type_label(&BookType::LightNovel).as_deref(),
        Some("Light novel")
    );
    assert_eq!(
        book_type_label(&BookType::Custom("artist_cg".into())).as_deref(),
        Some("Artist cg")
    );
    assert_eq!(book_type_label(&BookType::Book), None);
}

#[test]
fn a_books_page_has_chips_and_its_add_field_marks_what_it_has() {
    use crate::app::details::{self, Names, RelationKind};
    use crate::mirror::Action;

    let mut item = book("two", 2);
    item.serie_ref = Some("cinder".into());
    item.volume = Some(2.);
    let mut with_character = by(item, &["butcher"], &["fantasy"]);
    with_character.relations.as_mut().unwrap().people_details = Some(vec![PersonWithRoles {
        person: person("harry", "Harry Dresden"),
        roles: Some(vec![PersonType::Character]),
        ..Default::default()
    }]);
    // Its tag came from a source: generated, like a third one it lacks.
    let generated = |id: &str, name: &str| Tag {
        generated: true,
        ..tag(id, name)
    };
    let tags = [
        generated("fantasy", "Fantasy"),
        tag("crime", "Crime"),
        generated("gore", "Gore"),
    ];
    let page = book_page(
        with_character,
        Vec::new(),
        &tags,
        people(),
        vec![
            serie("cinder", "The Cinder Spires"),
            serie("dresden", "Dresden Files"),
        ],
        Vec::new(),
        &links(&[]),
    );
    let chips: Vec<(RelationKind, &str, Option<&str>)> = (page.chips.iter())
        .map(|c| (c.kind, c.name.as_str(), c.detail.as_deref()))
        .collect();
    assert_eq!(
        chips,
        [
            (RelationKind::Person, "Harry Dresden", None),
            (RelationKind::Person, "Jim Butcher", None),
            (RelationKind::Serie, "The Cinder Spires", Some("Book 2")),
            (RelationKind::Tag, "Fantasy", None),
        ],
        "its characters too, to remove them"
    );
    let names = |people: &[Person]| -> Vec<String> {
        people.iter().map(|person| person.name.clone()).collect()
    };
    assert_eq!(names(&page.authors), ["Jim Butcher"]);
    assert_eq!(names(&page.characters), ["Harry Dresden"]);

    let names = Names::new(
        people(),
        tags.to_vec(),
        vec![
            serie("cinder", "The Cinder Spires"),
            serie("dresden", "Dresden Files"),
        ],
        Vec::new(),
        Vec::new(),
    );
    // What the book has is there, marked present.
    let offered = |typed: &str| -> Vec<(String, bool)> {
        (details::book_add_choices(typed, &names, &page.chips, 5).into_iter())
            .map(|c| (c.name, c.present))
            .collect()
    };
    let of = |list: &[(&str, bool)]| -> Vec<(String, bool)> {
        list.iter()
            .map(|(name, present)| (name.to_string(), *present))
            .collect()
    };
    assert_eq!(
        offered("dresden"),
        of(&[("Harry Dresden", true), ("Dresden Files", false)]),
        "Harry is on the book"
    );
    assert_eq!(offered("sand"), of(&[("Brandon Sanderson", false)]));
    assert_eq!(
        offered("fanta"),
        of(&[("Fantasy", true)]),
        "a generated tag it has shows too"
    );
    assert!(offered("gore").is_empty(), "not one it lacks");
    assert_eq!(
        offered("c"),
        of(&[
            ("Jim Butcher", true),
            ("Crime", false),
            ("The Cinder Spires", true)
        ]),
        "the Cinder Spires is its series"
    );
    assert!(offered(" ").is_empty());

    assert_eq!(
        details::book_add_action("two", RelationKind::Serie, "dresden"),
        Some(Action::BookSerie {
            book: "two".into(),
            serie: Some("dresden".into()),
            volume: None,
        })
    );
    assert_eq!(
        details::book_add_action("two", RelationKind::Movie, "m"),
        None
    );
    let serie_chip = &page.chips[2];
    assert_eq!(
        details::book_remove_action("two", serie_chip),
        Some(Action::BookSerie {
            book: "two".into(),
            serie: None,
            volume: None,
        })
    );
    assert_eq!(
        details::book_remove_action("two", &page.chips[0]),
        Some(Action::BookRemovePeople {
            book: "two".into(),
            people: vec!["harry".into()],
        })
    );
}

#[test]
fn a_book_is_changed_by_an_admin_and_added_with_the_write_role() {
    use super::{BookAccess, book_access};
    use crate::types::library::{LibraryRole, ServerLibraryForRead};

    let with = |roles: Option<Vec<LibraryRole>>| {
        book_access(&ServerLibraryForRead {
            roles,
            ..Default::default()
        })
    };
    let all = BookAccess {
        edit: true,
        add: true,
        lookup: true,
    };
    assert_eq!(with(None), all, "the server admin's");
    assert_eq!(with(Some(vec![LibraryRole::Admin])), all);
    assert_eq!(
        with(Some(vec![LibraryRole::Write])),
        BookAccess {
            edit: false,
            add: true,
            lookup: true,
        }
    );
    assert_eq!(with(Some(vec![LibraryRole::Read])), BookAccess::default());
    // An encrypted library adds no book found online: its names would go in clear.
    let encrypted = book_access(&ServerLibraryForRead {
        crypt: Some(true),
        ..Default::default()
    });
    assert!(encrypted.add && !encrypted.lookup);
}

#[test]
fn a_book_s_form_changes_only_what_differs() {
    use super::{BookChange, BookForm, OtherIds, book_type_choices};
    use crate::types::book::BookType;
    let book = Book {
        id: "b".into(),
        name: "Akira".into(),
        kind: Some(BookType::Manga),
        volume: Some(2.),
        year: Some(1984),
        overview: Some("Neo-Tokyo.".into()),
        ..Default::default()
    };
    let form = BookForm::new(&book);
    assert_eq!(form.volume, "2");
    assert_eq!(form.year, "1984");
    assert!(form.change(&book).is_empty(), "nothing typed");

    // Read left to right: Comic; a volume typed with a comma; the description emptied.
    let typed = BookForm {
        name: " Akira ".into(),
        kind: Some(BookType::Comic),
        volume: "2,5".into(),
        overview: String::new(),
        lang: "en".into(),
        ..form.clone()
    };
    assert_eq!(typed.problem(), None);
    let change = typed.change(&book);
    assert_eq!(change.name, None, "the same name, trimmed");
    assert_eq!(change.kind, Some(BookType::Comic));
    assert_eq!(change.volume, Some(2.5));
    assert_eq!(change.year, None);
    assert_eq!(change.overview.as_deref(), Some(""));
    assert_eq!(change.lang.as_deref(), Some("en"));

    // What cannot be cleared, emptied, changes nothing; a bad number says so.
    let emptied = BookForm {
        name: " ".into(),
        kind: None,
        volume: String::new(),
        year: String::new(),
        ..form.clone()
    };
    assert!(emptied.change(&book).is_empty());
    // Its publication, its original title, its pages and its ids.
    let published = BookForm {
        airdate: Some(457_920_000_000),
        original: "アキラ".into(),
        pages: "359".into(),
        openlibrary_edition_id: "OL1M".into(),
        openlibrary_work_id: "OL1W".into(),
        google_books_volume_id: "g1".into(),
        asin: "B0".into(),
        otherids: vec!["guide:1".into(), " ".into()],
        ..form.clone()
    };
    let expected = BookChange {
        airdate: Some(457_920_000_000),
        original: Some("アキラ".into()),
        pages: Some(359),
        openlibrary_edition_id: Some("OL1M".into()),
        openlibrary_work_id: Some("OL1W".into()),
        google_books_volume_id: Some("g1".into()),
        asin: Some("B0".into()),
        otherids: Some(OtherIds(vec!["guide:1".into()])),
        ..Default::default()
    };
    assert_eq!(published.change(&book), expected);
    let wrong = BookForm {
        pages: "many".into(),
        ..form.clone()
    };
    assert_eq!(wrong.problem(), Some("The pages are a number, like 310."));

    let wrong = BookForm {
        year: "84a".into(),
        ..form
    };
    assert_eq!(wrong.problem(), Some("The year is a number, like 1965."));
    assert_eq!(wrong.change(&book).year, None);

    // The types offered say how they read.
    let choices = book_type_choices();
    let hint = |label: &str| choices.iter().find(|c| c.label == label).unwrap().hint;
    assert_eq!(choices[0].label, "Book");
    assert_eq!(hint("Manga"), "Right to left");
    assert_eq!(hint("Comic"), "Left to right");
    assert_eq!(hint("Book"), "As its series");
}
