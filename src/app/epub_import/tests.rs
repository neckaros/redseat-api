//! The import of an EPUB: its form and the suggestions for it, then against the mirror's
//! fake server.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt as _;
use serde_json::{Value, json};

use super::form::epub_type;
use super::*;
use crate::ErrorKind;
use crate::app::epub::tests::{TempFile, epub_of, zip_of};
use crate::app::lookup::{BookSearch, BookSuggestion, Lookup, LookupKind};
use crate::app::uploads::send::tests::live::parts;
use crate::mirror::MirrorOptions;
use crate::mirror::tests::{FakeLibrary, FakeServer, TempDir, library_info, server_api, until};
use crate::transport::{Body, Method, Request, Response};

const METADATA: &str = r##"
    <dc:title>The Silver Harbour</dc:title>
    <dc:creator>Ada Author</dc:creator>
    <dc:creator>Bob Writer</dc:creator>
    <dc:language>en</dc:language>
    <dc:date>2024-05-12</dc:date>
    <dc:identifier>urn:isbn:9781402894626</dc:identifier>
    <dc:publisher>RedSeat Press</dc:publisher>
    <dc:description>A useful synopsis.</dc:description>
    <meta id="series" property="belongs-to-collection">Great Saga</meta>
    <meta refines="#series" property="collection-type">series</meta>
    <meta refines="#series" property="group-position">2</meta>"##;
const COVER: &str = r#"<item id="cover" href="images/cover.jpg" media-type="image/jpeg"
    properties="cover-image"/>"#;
/// What names the book, that an encrypted library's server must not get.
const NAMES: [&str; 8] = [
    "Silver Harbour",
    "Ada Author",
    "Bob Writer",
    "Great Saga",
    "9781402894626",
    "RedSeat Press",
    "useful synopsis",
    "harbour.epub",
];

fn png() -> Vec<u8> {
    #[cfg(feature = "photos")]
    {
        let image = image::RgbImage::from_pixel(60, 90, image::Rgb([200, 30, 30]));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.into_inner()
    }
    #[cfg(not(feature = "photos"))]
    vec![1, 2, 3]
}

fn epub() -> Vec<u8> {
    epub_of(METADATA, COVER, &png())
}

fn form() -> EpubForm {
    let file = TempFile::new("a.epub", &epub());
    EpubForm::new(&read_epub(&file.0, None).unwrap())
}

// ---------------------------------------------------------------------------------------
// The form and the suggestions.

/// A person, a series or a book as a server writes it: with the numbers it always gives.
fn item(mut value: Value) -> Value {
    for field in ["modified", "added", "posterv", "backgroundv", "cardv"] {
        let fields = value.as_object_mut().unwrap();
        fields.entry(field).or_insert(json!(0));
    }
    value
}

fn serie(value: Value) -> Serie {
    serde_json::from_value(item(value)).unwrap()
}

/// A suggestion as a source answers it.
fn suggestion(book: Value, relations: Value) -> BookSuggestion {
    let mut relations = relations;
    for details in ["peopleDetails", "seriesDetails"] {
        for value in relations[details].as_array_mut().into_iter().flatten() {
            *value = item(value.take());
        }
    }
    let answer = json!({"metadata": {"book": item(book)}, "relations": relations});
    crate::app::lookup::tests::suggestion(answer, "Open Library")
}

/// One that says something of every field.
fn full() -> BookSuggestion {
    suggestion(
        json!({
            "id": "ol:1", "name": "Lookup title", "year": 2023, "lang": "fr",
            "isbn13": "9780000000002", "overview": "Lookup description", "pages": 320,
            "serieRef": "ol:s1", "volume": 3.0, "original": "Titre",
            "openlibraryEditionId": "OL1M", "openlibraryWorkId": "OL1W",
            "googleBooksVolumeId": "gb1", "asin": "B000",
            "params": {"openlibrary": {"edition": ["OL1M"]}},
        }),
        json!({
            "peopleDetails": [
                {"id": "ol:p1", "name": "Lookup Author"},
                {"id": "ol:p2", "name": "lookup author"},
                {"id": "ol:p3", "name": "Other Author"},
            ],
            "series": [{"id": "ol:s1", "season": 9}],
            "seriesDetails": [
                {"id": "ol:s0", "name": "Another Series"},
                {"id": "ol:s1", "name": "Lookup Series"},
            ],
        }),
    )
}

#[test]
fn the_form_is_what_the_epub_says() {
    let form = form();
    assert_eq!(form.book.name, "The Silver Harbour");
    assert_eq!(form.book.kind, Some(epub_type()));
    assert_eq!(form.authors, "Ada Author\nBob Writer");
    assert_eq!(
        (form.series.as_str(), form.book.volume.as_str()),
        ("Great Saga", "2")
    );
    assert_eq!(form.publisher, "RedSeat Press");
    assert_eq!(form.book.year, "2024");
    assert_eq!(form.book.lang, "en");
    assert_eq!(form.book.isbn13, "9781402894626");
    assert_eq!(form.book.overview, "A useful synopsis.");
    assert_eq!(form.problem(), None);
    assert_eq!(
        form.search(),
        BookSearch {
            title: "The Silver Harbour".into(),
            author: "Ada Author".into(),
            isbn13: "9781402894626".into(),
        }
    );
}

#[test]
fn the_form_needs_a_title_and_right_numbers() {
    let mut form = form();
    form.book.name = "  ".into();
    assert_eq!(form.problem(), Some("A title is required."));
    form.book.name = "x".into();
    form.book.year = "soon".into();
    assert!(form.problem().is_some());
}

#[test]
fn authors_are_a_name_per_line_each_once() {
    let form = EpubForm {
        authors: " Ada Author \n\nBOB\nada author\nWriter, Eve\n".into(),
        ..Default::default()
    };
    assert_eq!(form.author_names(), ["Ada Author", "BOB", "Writer, Eve"]);
}

#[test]
fn suggests_every_field_that_differs() {
    let changes = form().changes(&full());
    let seen: Vec<(&str, &str, &str, FieldEffect)> = (changes.iter())
        .map(|change| {
            (
                change.label.as_str(),
                change.current.as_str(),
                change.suggested.as_str(),
                change.effect,
            )
        })
        .collect();
    use FieldEffect::{Add, Modify};
    assert_eq!(
        seen,
        [
            ("Title", "The Silver Harbour", "Lookup title", Modify),
            (
                "Authors",
                "Ada Author, Bob Writer",
                "Lookup Author, Other Author",
                Modify
            ),
            ("Year", "2024", "2023", Modify),
            ("Language", "en", "fr", Modify),
            ("ISBN-13", "9781402894626", "9780000000002", Modify),
            (
                "Description",
                "A useful synopsis.",
                "Lookup description",
                Modify
            ),
            ("Pages", "Not set", "320", Add),
            ("Series", "Great Saga", "Lookup Series", Modify),
            ("Series position", "2", "3", Modify),
            ("Original title", "Not set", "Titre", Add),
            ("Open Library edition", "Not set", "OL1M", Add),
            ("Open Library work", "Not set", "OL1W", Add),
            ("Google Books volume", "Not set", "gb1", Add),
            ("ASIN", "Not set", "B000", Add),
            ("Provider metadata", "Not set", "Open Library", Add),
        ]
    );
    let fields: Vec<BookField> = changes.iter().map(|change| change.field).collect();
    assert_eq!(fields, BookField::ALL);
}

#[test]
fn what_is_the_same_or_unknown_is_not_suggested() {
    let same = suggestion(
        json!({"id": "x", "name": "The Silver Harbour",
            "isbn13": " ", "params": "text"}),
        json!({"peopleDetails": [
            {"id": "1", "name": "BOB WRITER"},
            {"id": "2", "name": "ada author"},
        ]}),
    );
    assert_eq!(form().changes(&same), []);
    // Everything applied: nothing more to change.
    let mut form = form();
    form.apply(&full(), &BookField::ALL);
    assert_eq!(form.changes(&full()), []);
}

#[test]
fn applies_only_the_fields_chosen() {
    let mut applied = form();
    applied.apply(&full(), &[BookField::Authors]);
    let expected = EpubForm {
        authors: "Lookup Author\nOther Author".into(),
        ..form()
    };
    assert_eq!(applied, expected);

    // A field the source says nothing of stays.
    let mut kept = form();
    let bare = suggestion(json!({"id": "x", "name": "Bare"}), json!({}));
    kept.apply(&bare, &BookField::ALL);
    let mut expected = form();
    expected.book.name = "Bare".into();
    assert_eq!(kept, expected);
}

#[test]
fn a_place_comes_with_its_series() {
    let mut form = form();
    form.apply(&full(), &[BookField::SeriesPosition]);
    assert_eq!(
        (form.series.as_str(), form.book.volume.as_str()),
        ("Lookup Series", "3")
    );
    assert_eq!(form.known_series().map(|s| s.id.as_str()), Some("ol:s1"));
    // Another series typed since: the suggested one's ids aren't its.
    form.series = "Typed".into();
    assert_eq!(form.known_series(), None);
}

#[test]
fn a_place_is_the_volume_else_the_link_s() {
    let place = |relations| {
        let book = json!({"id": "x", "name": "x"});
        let changes = EpubForm::default().changes(&suggestion(book, relations));
        (changes.into_iter())
            .find(|change| change.field == BookField::SeriesPosition)
            .map(|change| change.suggested)
    };
    let details = json!([{"id": "s", "name": "S"}]);
    let with = |link: Value| json!({"series": [link], "seriesDetails": details});
    assert_eq!(
        place(with(json!({"id": "s", "season": 4}))).as_deref(),
        Some("4")
    );
    assert_eq!(
        place(with(json!({"id": "s", "episode": 5}))).as_deref(),
        Some("5")
    );
    assert_eq!(place(with(json!({"id": "other", "season": 4}))), None);
}

// ---------------------------------------------------------------------------------------
// The import.

/// What happens to a request.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Fault {
    /// Refused with this status, nothing done.
    Refused(u16),
    /// Done, its answer lost.
    AnswerLost,
    /// The hash of a file another device is still sending: not there.
    NotYet,
}

/// The server's side of an import: it keeps what it is sent as the real one does.
#[derive(Default)]
struct Online {
    /// The next requests that fail, by "METHOD /path" in the library.
    faults: Mutex<Vec<(&'static str, Fault)>>,
    /// Each change it made or refused, in order: "POST /books".
    changes: Mutex<Vec<String>>,
    ids: AtomicUsize,
}

fn answer(status: u16, body: &Value) -> crate::Result<Response> {
    let body = body.to_string().into_bytes();
    match status {
        200 => Ok(Response {
            status,
            headers: Vec::new(),
            body,
        }),
        status => Err(Error::from_status(status, None, &body)),
    }
}

fn duplicate(id: &Value) -> crate::Result<Response> {
    answer(
        409,
        &json!({"error": {"value": {"type": "DUPLICATE", "id": id}}}),
    )
}

impl Online {
    fn route(&self, fake: &FakeServer, request: &Request) -> Option<crate::Result<Response>> {
        let path = request.path.strip_prefix("/libraries/books")?;
        let method = match request.method {
            Method::Get => "GET",
            Method::Post => "POST",
            _ => return None,
        };
        let asked = format!("{method} {path}");
        let fault = {
            let mut faults = self.faults.lock().unwrap();
            let at = faults.iter().position(|(of, _)| {
                // "POST /image" is any poster.
                asked == *of || (*of == "POST /image" && asked.ends_with("/image"))
            });
            at.map(|at| faults.remove(at).1)
        };
        if method == "POST" {
            self.changes.lock().unwrap().push(asked.clone());
        }
        if fault == Some(Fault::NotYet) {
            return Some(answer(200, &json!({"exist": false})));
        }
        if let Some(Fault::Refused(status)) = fault {
            return Some(answer(status, &json!({"message": "refused"})));
        }
        let done = self.does(fake, method, path, request);
        match fault {
            Some(Fault::AnswerLost) => Some(Err(Error::Network {
                message: "connection lost".into(),
                path: None,
            })),
            _ => done,
        }
    }

    fn does(
        &self,
        fake: &FakeServer,
        method: &str,
        path: &str,
        request: &Request,
    ) -> Option<crate::Result<Response>> {
        let query = |name: &str| {
            (request.query.iter())
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.to_lowercase())
        };
        let mut answered = None;
        let next = || self.ids.fetch_add(1, Ordering::SeqCst) + 1;
        fake.edit("books", |library| {
            answered = match (method, path) {
                ("GET", "/medias/exist") => {
                    let hash = query("hash").unwrap();
                    let media = library.medias.iter().find(|media| media["md5"] == hash);
                    Some(answer(
                        200,
                        &json!({"exist": media.is_some(), "media": media}),
                    ))
                }
                ("GET", _) if path.starts_with("/medias/") && path.ends_with("/metadata") => {
                    let media = (library.medias.iter())
                        .find(|media| path == format!("/medias/{}/metadata", id_of(media)));
                    Some(answer(200, media.unwrap_or(&Value::Null)))
                }
                ("GET", "/medias") => {
                    let filter = request.query.iter().find(|(key, _)| key == "filter");
                    let filter: Option<Value> =
                        filter.map(|(_, filter)| serde_json::from_str(filter).unwrap());
                    let book = filter.and_then(|filter| filter["book"].as_str().map(str::to_owned));
                    // Else the sync's.
                    book.map(|book| {
                        let of = |media: &&Value| {
                            ids(&media["relations"]["books"]).contains(book.as_str())
                        };
                        answer(200, &library.medias.iter().filter(of).cloned().collect())
                    })
                }
                ("GET", "/people" | "/series" | "/books") => query("name").map(|name| {
                    let items = match path {
                        "/people" => &library.people,
                        "/series" => &library.series,
                        _ => &library.books,
                    };
                    // As the server: LIKE for books, equal for the others.
                    let found = (items.iter())
                        .filter(|item| {
                            let own = item["name"].as_str().unwrap().to_lowercase();
                            match path {
                                "/books" => own.contains(&name),
                                _ => own == name,
                            }
                        })
                        .cloned()
                        .collect();
                    answer(200, &Value::Array(found))
                }),
                ("POST", "/medias") => {
                    let body = request.body.as_ref().unwrap();
                    let parts = parts(body).now_or_never().unwrap();
                    let info: Value = serde_json::from_slice(&parts[0].2).unwrap();
                    let same = |media: &&Value| media["md5"] == info["md5"];
                    if let Some(media) = library.medias.iter().find(same) {
                        // The server answers it as if it were added, without its relations.
                        let mut media = media.clone();
                        media.as_object_mut().unwrap().remove("relations");
                        return answered = Some(answer(200, &media));
                    }
                    let n = next();
                    let media = json!({
                        "id": format!("media-{n}"), "name": info["name"], "type": "book",
                        "mimetype": info["mimetype"], "md5": info["md5"], "lang": info["lang"],
                        "added": 100 + n, "created": 1, "modified": 100 + n, "relations": {},
                    });
                    library.medias.push(media.clone());
                    Some(answer(200, &media))
                }
                ("POST", "/people" | "/series" | "/books") => {
                    let Some(Body::Json(sent)) = &request.body else {
                        panic!("no body in {request:?}");
                    };
                    let (kind, items) = match path {
                        "/people" => ("person", &mut library.people),
                        "/series" => ("serie", &mut library.series),
                        _ => ("book", &mut library.books),
                    };
                    let same = |item: &&Value| {
                        (["isbn13", "asin", "openlibraryWorkId"].iter())
                            .any(|id| sent[id].is_string() && item[id] == sent[id])
                    };
                    if let Some(item) = items.iter().find(same) {
                        return answered = Some(duplicate(&item["id"]));
                    }
                    let n = next();
                    let mut created = item(sent.clone());
                    created["id"] = json!(format!("{kind}-{n}"));
                    created["modified"] = json!(100 + n);
                    created["added"] = json!(100 + n);
                    items.push(created.clone());
                    Some(answer(200, &created))
                }
                ("POST", _) if path.starts_with("/books/") && path.ends_with("/image") => {
                    Some(answer(200, &json!({})))
                }
                _ => None,
            };
        });
        answered
    }
}

fn id_of(item: &Value) -> &str {
    item["id"].as_str().unwrap()
}

struct Setup {
    dir: TempDir,
    fake: Arc<FakeServer>,
    online: Arc<Online>,
    copy: ServerCopy,
    file: TempFile,
}

fn books_library(crypt: bool) -> FakeLibrary {
    let mut info = library_info("books", crypt);
    info["type"] = json!("books");
    FakeLibrary::empty(info)
}

async fn opened(dir: &TempDir, name: &str, fake: &Arc<FakeServer>, passphrase: bool) -> ServerCopy {
    let copy = ServerCopy::open(MirrorOptions::new(dir.0.join(name)), |_: &_| {})
        .await
        .unwrap();
    let server = Arc::clone(fake);
    copy.connect(async move { Ok::<_, Error>(server_api(server)) });
    until("connected", async || {
        copy.mirror().library_api("books").is_some()
    })
    .await;
    if passphrase {
        let set = copy.mirror().set_passphrase("books", "secret").await;
        set.unwrap();
    }
    copy
}

impl Setup {
    async fn of(mut library: FakeLibrary) -> Setup {
        for items in [&mut library.people, &mut library.series, &mut library.books] {
            *items = std::mem::take(items).into_iter().map(item).collect();
        }
        let crypt = library.info["crypt"] == true;
        let dir = TempDir::new();
        let fake = FakeServer::new(vec![library]);
        let online = Arc::new(Online::default());
        let (server, weak) = (Arc::clone(&online), Arc::downgrade(&fake));
        *fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &Request| {
            server.route(&*weak.upgrade()?, request)
        }));
        let copy = opened(&dir, "mirror.db", &fake, crypt).await;
        Setup {
            dir,
            fake,
            online,
            copy,
            file: TempFile::new("harbour.epub", &epub()),
        }
    }

    async fn new(crypt: bool) -> Setup {
        Setup::of(books_library(crypt)).await
    }

    async fn open(&self) -> EpubImport {
        EpubImport::open(self.copy.clone(), "books", &self.file.0, None, || {})
            .await
            .unwrap()
    }

    /// The app closed and opened again: a new copy, that knows nothing.
    async fn restart(&mut self) {
        let crypt = self.stored(|library| library.info["crypt"] == true);
        self.copy = opened(&self.dir, "again.db", &self.fake, crypt).await;
    }

    fn fail(&self, of: &'static str, fault: Fault) {
        self.online.faults.lock().unwrap().push((of, fault));
    }

    /// How many times this change was asked.
    fn asked(&self, change: &str) -> usize {
        let changes = self.online.changes.lock().unwrap();
        changes.iter().filter(|asked| *asked == change).count()
    }

    fn changes(&self) -> Vec<String> {
        self.online.changes.lock().unwrap().clone()
    }

    fn stored<T>(&self, read: impl FnOnce(&FakeLibrary) -> T) -> T {
        let mut value = None;
        self.fake
            .edit("books", |library| value = Some(read(library)));
        value.unwrap()
    }

    /// Waits for the queue's changes, then the relations of the one media.
    async fn links(&self) -> Value {
        until("the links sent", async || {
            self.copy.actions(Some("books")).is_empty()
        })
        .await;
        self.stored(|library| {
            assert_eq!(library.medias.len(), 1, "the file once");
            library.medias[0]["relations"].clone()
        })
    }

    /// Exactly one of everything, linked together.
    async fn imported_once(&self, imported: &EpubImported) {
        let links = self.links().await;
        self.stored(|library| {
            let names = |items: &[Value]| -> Vec<String> {
                let name = |item: &Value| item["name"].as_str().unwrap().to_owned();
                items.iter().map(name).collect()
            };
            assert_eq!(names(&library.people), ["Ada Author", "Bob Writer"]);
            assert_eq!(names(&library.series), ["Great Saga"]);
            assert_eq!(names(&library.books), ["The Silver Harbour"]);
            let book = &library.books[0];
            assert_eq!(book["id"], *imported.book);
            assert_eq!(library.medias[0]["id"], *imported.media);
            assert_eq!(ids(&links["books"]), BTreeSet::from([id_of(book)]));
            let people: BTreeSet<&str> = library.people.iter().map(id_of).collect();
            assert_eq!(ids(&links["people"]), people);
            assert_eq!(ids(&book["relations"]["people"]), people);
            assert_eq!(
                links["series"],
                json!([{"id": library.series[0]["id"], "season": 2}])
            );
            assert_eq!(book["serieRef"], library.series[0]["id"]);
        });
    }
}

fn ids(items: &Value) -> BTreeSet<&str> {
    (items.as_array().into_iter().flatten())
        .map(|item| item.as_str().unwrap_or_else(|| id_of(item)))
        .collect()
}

#[test]
fn only_a_books_library_the_user_can_add_to() {
    let library = |change: &dyn Fn(&mut Value)| {
        let mut info = books_library(false).info;
        change(&mut info);
        serde_json::from_value::<ServerLibraryForRead>(info).unwrap()
    };
    assert!(can_import(&library(&|_| {})));
    assert!(can_import(&library(&|info| info["crypt"] = json!(true))));
    assert!(!can_import(
        &library(&|info| info["type"] = json!("photos"))
    ));
    assert!(!can_import(&library(
        &|info| info["roles"] = json!(["read"])
    )));
}

#[tokio::test]
async fn imports_an_epub_as_a_new_book() {
    let setup = Setup::new(false).await;
    let phases = Arc::new(Mutex::new(Vec::new()));
    let seen: Arc<std::sync::OnceLock<EpubImport>> = Arc::default();
    let import = {
        let (phases, seen) = (Arc::clone(&phases), Arc::clone(&seen));
        let listener = move || {
            if let Some(import) = seen.get() {
                phases.lock().unwrap().push(import.view().phase);
            }
        };
        let copy = setup.copy.clone();
        EpubImport::open(copy, "books", &setup.file.0, None, listener)
            .await
            .unwrap()
    };
    seen.set(import.clone()).unwrap();
    assert_eq!(import.view(), EpubImportView::default());
    let mut form = EpubForm::new(import.infos());
    form.source = Some(SourceMetadata {
        name: "Open Library".into(),
        params: json!({"openlibrary": {"edition": "OL1M"}})
            .as_object()
            .unwrap()
            .clone(),
    });
    let imported = import.import(&form).await.unwrap();
    assert_eq!(imported.outcome, EpubOutcome::Created);
    assert_eq!(imported.notice(), None);
    assert_eq!(import.view().phase, EpubPhase::Done);
    setup.imported_once(&imported).await;
    let mut expected = vec![
        "POST /medias".to_owned(),
        "POST /people".to_owned(),
        "POST /people".to_owned(),
        "POST /series".to_owned(),
        "POST /books".to_owned(),
        format!("POST /books/{}/image", imported.book),
    ];
    assert_eq!(setup.changes(), expected, "in this order");
    setup.stored(|library| {
        let book = &library.books[0];
        assert_eq!(book["type"], "epub");
        assert_eq!(book["isbn13"], "9781402894626");
        assert_eq!(book["overview"], "A useful synopsis.");
        assert_eq!((&book["year"], &book["lang"]), (&json!(2024), &json!("en")));
        assert_eq!(book["volume"], 2.0);
        assert_eq!(
            book["params"],
            json!({
                "openlibrary": {"edition": "OL1M"},
                "epub": {
                    "publisher": "RedSeat Press",
                    "published": "2024-05-12",
                    "identifiers": ["urn:isbn:9781402894626"],
                    "sourceFilename": "harbour.epub",
                },
            })
        );
        let media = &library.medias[0];
        assert_eq!(media["name"], "harbour.epub");
        assert_eq!(media["mimetype"], EPUB_MIME);
        assert_eq!(media["lang"], "en");
    });
    // The file is sent of no book: its links come after, by the queue.
    let sent = (setup.fake.requests().into_iter())
        .find(|request| request.method == Method::Post && request.path.ends_with("/medias"))
        .unwrap();
    let info: Value =
        serde_json::from_slice(&parts(sent.body.as_ref().unwrap()).await[0].2).unwrap();
    assert_eq!(info["book"], Value::Null);
    // The poster is the EPUB's own cover.
    let poster = (setup.fake.requests().into_iter())
        .find(|request| request.path.ends_with("/image"))
        .unwrap();
    assert_eq!(parts(poster.body.as_ref().unwrap()).await[0].2, png());
    // The copy has it: its page opens.
    let book = setup.copy.book("books", &imported.book).await.unwrap();
    assert_eq!(book.unwrap().item.name, "The Silver Harbour");
    until("told", async || {
        phases.lock().unwrap().contains(&EpubPhase::Done)
    })
    .await;

    // Asked again, the same.
    assert_eq!(import.import(&form).await.unwrap(), imported);
    // A new import of the file: it is of a book already.
    let again = setup.open().await.import(&form).await.unwrap();
    assert_eq!(again.outcome, EpubOutcome::AlreadyThere);
    assert_eq!(again.book, imported.book);
    assert!(again.notice().is_some());
    expected.truncate(6);
    assert_eq!(setup.changes(), expected, "nothing more is sent");
}

/// Every request of an import that changes the library, and the reads before them.
const STEPS: [&str; 9] = [
    "GET /medias/exist",
    "POST /medias",
    "GET /people",
    "POST /people",
    "GET /series",
    "POST /series",
    "GET /books",
    "POST /books",
    "POST /image",
];

#[tokio::test]
async fn a_failure_at_any_step_then_a_retry_makes_one_book() {
    for crypt in [false, true] {
        for step in STEPS {
            // Not asked in an encrypted library.
            if crypt && (step.starts_with("GET /") && step != STEPS[0] || step == "POST /image") {
                continue;
            }
            for fault in [Fault::Refused(503), Fault::AnswerLost] {
                let setup = Setup::new(crypt).await;
                // A read of the sync must not take the fault.
                let mut asked = 0;
                until("synced, and nothing more read", async || {
                    let before = std::mem::replace(&mut asked, setup.fake.requests().len());
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    let syncing = setup.copy.library("books").await.unwrap().syncing;
                    !syncing && setup.fake.has_event_stream() && asked == before
                })
                .await;
                setup.fail(step, fault);
                let import = setup.open().await;
                let form = EpubForm::new(import.infos());
                let first = import.import(&form).await;
                assert!(setup.online.faults.lock().unwrap().is_empty(), "{step}");
                if step == "POST /image" {
                    let imported = first.unwrap();
                    assert!(imported.cover_failed);
                    assert!(imported.notice().unwrap().contains("cover"));
                    setup.imported_once(&imported).await;
                    continue;
                }
                first.unwrap_err();
                assert_eq!(import.view().phase, EpubPhase::Idle);
                let imported = import.import(&form).await;
                let imported = imported.unwrap_or_else(|e| panic!("{step} {fault:?}: {e}"));
                assert_eq!(imported.outcome, EpubOutcome::Created, "{step} {fault:?}");
                assert!(!imported.cover_failed);
                if crypt {
                    setup.links().await;
                    let counts = setup.stored(|library| {
                        (
                            library.people.len(),
                            library.series.len(),
                            library.books.len(),
                        )
                    });
                    assert_eq!(counts, (2, 1, 1), "{step} {fault:?}");
                } else {
                    setup.imported_once(&imported).await;
                }
                // What was done is not asked again.
                let sent = match step {
                    "POST /medias" if fault == Fault::Refused(503) => 2,
                    _ => 1,
                };
                assert_eq!(setup.asked("POST /medias"), sent, "{step} {fault:?}");
            }
        }
    }
}

#[tokio::test]
async fn goes_on_after_the_app_was_closed() {
    for crypt in [false, true] {
        // Closed once the file was sent.
        let mut setup = Setup::new(crypt).await;
        setup.fail("POST /people", Fault::Refused(503));
        let form = form();
        setup.open().await.import(&form).await.unwrap_err();
        setup.restart().await;
        let imported = setup.open().await.import(&form).await.unwrap();
        assert_eq!(imported.outcome, EpubOutcome::Created);
        assert_eq!(setup.asked("POST /medias"), 1);
        setup.links().await;

        // Closed once the book was created, before its answer.
        let mut setup = Setup::new(crypt).await;
        setup.fail("POST /books", Fault::AnswerLost);
        setup.open().await.import(&form).await.unwrap_err();
        setup.restart().await;
        until("the book in the copy", async || {
            let books = setup.copy.books("books").await;
            books.is_ok_and(|books| books.len() == 1)
        })
        .await;
        let imported = setup.open().await.import(&form).await.unwrap();
        assert_eq!(imported.outcome, EpubOutcome::Created);
        assert_eq!(setup.asked("POST /medias"), 1);
        assert_eq!(setup.asked("POST /books"), 1);
        let links = setup.links().await;
        assert_eq!(
            ids(&links["books"]),
            BTreeSet::from([imported.book.as_str()])
        );
        let posters = setup.asked(&format!("POST /books/{}/image", imported.book));
        assert_eq!(posters, usize::from(!crypt), "its cover too");
    }
}

#[tokio::test]
async fn a_link_still_to_send_counts() {
    let setup = Setup::new(false).await;
    // The links wait: the server refuses them for now.
    let hash = crate::app::hash::file_hash(&setup.file.0).unwrap();
    setup.fake.edit("books", |library| {
        library.medias.push(json!({
            "id": "there", "name": "x.epub", "type": "book", "mimetype": EPUB_MIME,
            "md5": hash, "added": 1, "created": 1, "modified": 1, "relations": {},
        }));
    });
    *setup.fake.held.lock().unwrap() = Some("/libraries/books/medias".into());
    let _closed = setup.fake.gate.lock().await;
    let link = Action::MediaBook {
        media: "there".into(),
        book: "waiting".into(),
    };
    setup.copy.queue("books", vec![link]).await.unwrap();
    let imported = setup.open().await.import(&form()).await.unwrap();
    assert_eq!(imported.outcome, EpubOutcome::AlreadyThere);
    assert_eq!(
        (imported.book.as_str(), imported.media.as_str()),
        ("waiting", "there")
    );
    assert_eq!(setup.changes(), [""; 0]);
}

#[tokio::test]
async fn books_of_one_name_in_two_series_stay_two() {
    for crypt in [false, true] {
        let setup = Setup::new(crypt).await;
        let volume = |bytes: &[u8]| {
            let file = TempFile::new("1.epub", &epub_of(METADATA, "", bytes));
            let copy = setup.copy.clone();
            async move {
                let import = EpubImport::open(copy, "books", &file.0, None, || {}).await;
                (file, import.unwrap())
            }
        };
        let in_serie = |name: &str| {
            let mut form = form();
            form.book.name = "Volume 1".into();
            form.book.isbn13.clear();
            form.series = name.into();
            form
        };
        let (_first, import) = volume(b"").await;
        let first = import.import(&in_serie("Great Saga")).await.unwrap();
        let (_second, import) = volume(b"other").await;
        let second = import.import(&in_serie("Other Saga")).await.unwrap();
        assert_eq!(second.outcome, EpubOutcome::Created, "{crypt}");
        assert_ne!(first.book, second.book, "{crypt}");
    }
}

#[tokio::test]
async fn an_encrypted_book_whose_file_is_still_to_link_is_not_taken() {
    let key = crate::crypto::derive_text_key("secret");
    let mut library = books_library(true);
    library.books.push(json!({
        "id": "other", "name": redseat_crypto::encrypt_text(&key, "Poems").unwrap(),
        "type": "epub", "modified": 1, "added": 1,
    }));
    let setup = Setup::of(library).await;
    let hash = crate::app::hash::file_hash(&setup.file.0).unwrap();
    setup.fake.edit("books", |library| {
        library.medias.push(json!({
            "id": "there", "name": "x.epub", "type": "book", "mimetype": EPUB_MIME,
            "md5": hash, "added": 1, "created": 1, "modified": 1, "relations": {},
        }));
    });
    until("the book in the copy", async || {
        let books = setup.copy.books("books").await;
        books.is_ok_and(|books| books.len() == 1)
    })
    .await;
    // Its file was just sent: the copy does not have it yet, and its link waits.
    *setup.fake.held.lock().unwrap() = Some("/libraries/books/medias".into());
    let _closed = setup.fake.gate.lock().await;
    let link = Action::MediaBook {
        media: "sent".into(),
        book: "other".into(),
    };
    setup.copy.queue("books", vec![link]).await.unwrap();
    let mut form = form();
    form.book.name = "Poems".into();
    form.series.clear();
    form.book.volume.clear();
    let imported = setup.open().await.import(&form).await.unwrap();
    assert_ne!(imported.book, "other");
    assert_eq!(imported.outcome, EpubOutcome::Created);
}

#[tokio::test]
async fn an_encrypted_library_is_asked_what_the_copy_lacks() {
    let key = crate::crypto::derive_text_key("secret");
    let named = |id: &str, name: &str| {
        item(json!({
            "id": id, "name": redseat_crypto::encrypt_text(&key, name).unwrap(),
            "modified": 1, "added": 1,
        }))
    };
    let setup = Setup::new(true).await;
    until("a first sync", async || {
        setup.copy.mirror().synced_once("books").await.unwrap()
    })
    .await;
    // Made by another device, or by an import whose answer was lost: no event came.
    setup.fake.edit("books", |library| {
        library.people.push(named("ada", "Ada Author"));
        library.series.push(named("saga", "Great Saga"));
        let mut book = named("left", "The Silver Harbour");
        (book["type"], book["serieRef"], book["volume"]) =
            (json!("epub"), json!("saga"), json!(2.));
        library.books.push(book);
    });
    let mut form = form();
    form.authors = "Ada Author".into();
    let imported = setup.open().await.import(&form).await.unwrap();
    assert_eq!(imported.book, "left");
    for created in ["POST /people", "POST /series", "POST /books"] {
        assert_eq!(setup.asked(created), 0, "{created}");
    }
}

#[tokio::test]
async fn a_file_another_device_imported_meanwhile_stays_with_its_book() {
    let mut library = books_library(false);
    library.books.push(json!({
        "id": "theirs", "name": "Another name", "modified": 1, "added": 1,
    }));
    let setup = Setup::of(library).await;
    let hash = crate::app::hash::file_hash(&setup.file.0).unwrap();
    setup.fake.edit("books", |library| {
        library.medias.push(json!({
            "id": "there", "name": "x.epub", "type": "book", "mimetype": EPUB_MIME,
            "md5": hash, "added": 1, "created": 1, "modified": 1,
            "relations": {"books": ["theirs"]},
        }));
    });
    setup.fail("GET /medias/exist", Fault::NotYet);
    let imported = setup.open().await.import(&form()).await.unwrap();
    assert_eq!(imported.outcome, EpubOutcome::AlreadyThere);
    assert_eq!(imported.book, "theirs");
    assert_eq!(setup.changes(), ["POST /medias"]);
}

#[tokio::test]
async fn a_file_of_no_book_is_used_and_a_book_there_joined() {
    let mut library = books_library(false);
    library.books.push(json!({
        "id": "owned", "name": "Another name", "isbn13": "9781402894626",
        "modified": 1, "added": 1,
    }));
    let setup = Setup::of(library).await;
    let hash = crate::app::hash::file_hash(&setup.file.0).unwrap();
    setup.fake.edit("books", |library| {
        library.medias.push(json!({
            "id": "there", "name": "x.epub", "type": "book", "mimetype": EPUB_MIME,
            "md5": hash, "added": 1, "created": 1, "modified": 1, "relations": {},
        }));
    });
    let imported = setup.open().await.import(&form()).await.unwrap();
    assert_eq!(
        imported,
        EpubImported {
            book: "owned".into(),
            media: "there".into(),
            outcome: EpubOutcome::Joined,
            cover_failed: false,
        }
    );
    assert!(imported.notice().is_some());
    assert_eq!(setup.asked("POST /medias"), 0);
    assert_eq!(
        setup.asked("POST /books/owned/image"),
        0,
        "its poster stays"
    );
    assert_eq!(
        ids(&setup.links().await["books"]),
        BTreeSet::from(["owned"])
    );
}

#[tokio::test]
async fn finds_the_authors_and_series_the_library_has() {
    let mut library = books_library(false);
    library.people = vec![
        json!({"id": "ada", "name": " ADA author ", "modified": 1, "added": 1}),
        json!({"id": "bobby", "name": "Bob Writerson", "modified": 2, "added": 2}),
    ];
    library.series = vec![
        json!({"id": "named", "name": "lookup series", "modified": 1, "added": 1}),
        json!({"id": "known", "name": "Renamed here", "modified": 2, "added": 2,
            "openlibraryWorkId": "OL9W"}),
    ];
    let setup = Setup::of(library).await;
    // The copy has them: a series is found there by its ids, and by its name only on the
    // server.
    setup.copy.mirror().wait_idle().await;
    let mut form = form();
    form.series = "Lookup Series".into();
    form.suggested_series = Some(serie(
        json!({"id": "ext", "name": "Lookup Series", "openlibraryWorkId": "OL9W"}),
    ));
    let import = setup.open().await;
    import.import(&form).await.unwrap();
    let links = setup.links().await;
    assert_eq!(setup.asked("POST /people"), 1, "only the unknown one");
    assert_eq!(setup.asked("POST /series"), 0);
    assert!(ids(&links["people"]).contains("ada"));
    assert!(!ids(&links["people"]).contains("bobby"));
    assert_eq!(
        ids(&links["series"]),
        BTreeSet::from(["known"]),
        "by its id"
    );
}

#[tokio::test]
async fn a_suggested_series_is_created_with_its_ids() {
    let setup = Setup::new(false).await;
    let mut form = form();
    form.series = "Lookup Series".into();
    form.suggested_series = Some(serie(
        json!({"id": "ext", "name": "Lookup Series", "openlibraryWorkId": "OL9W"}),
    ));
    setup.open().await.import(&form).await.unwrap();
    setup.stored(|library| {
        assert_eq!(library.series[0]["openlibraryWorkId"], "OL9W");
        assert_eq!(library.books[0]["serieRef"], library.series[0]["id"]);
    });
}

#[tokio::test]
async fn without_a_series_no_place_is_sent() {
    let setup = Setup::new(false).await;
    let mut form = form();
    form.series = String::new();
    setup.open().await.import(&form).await.unwrap();
    setup.stored(|library| assert_eq!(library.books[0]["volume"], Value::Null));
    // A half place stays the book's: a file's link holds whole ones.
    let setup = Setup::new(false).await;
    form.series = "Great Saga".into();
    form.book.volume = "2.5".into();
    setup.open().await.import(&form).await.unwrap();
    let links = setup.links().await;
    setup.stored(|library| {
        assert_eq!(library.books[0]["volume"], 2.5);
        assert_eq!(links["series"], json!([{"id": library.series[0]["id"]}]));
    });
}

/// The bytes the server gets of a request: its path, its query and its body.
fn sent_bytes(request: &Request) -> Vec<u8> {
    let mut bytes = format!("{} {:?} {:?}", request.path, request.query, request.headers);
    match &request.body {
        Some(Body::Json(json)) => bytes.push_str(&json.to_string()),
        Some(Body::Bytes { content_type, data }) => {
            bytes.push_str(content_type);
            let mut bytes = bytes.into_bytes();
            bytes.extend_from_slice(data);
            return bytes;
        }
        None => {}
        other => panic!("unread body {other:?}"),
    }
    bytes.into_bytes()
}

fn holds(bytes: &[u8], text: &str) -> bool {
    let bytes = bytes.to_ascii_lowercase();
    let text = text.to_ascii_lowercase();
    bytes
        .windows(text.len())
        .any(|part| part == text.as_bytes())
}

#[tokio::test]
async fn an_encrypted_library_gets_nothing_that_names_the_book() {
    use crate::crypto::{decrypt_file_bytes, decrypt_text, derive_key, derive_text_key};

    let setup = Setup::new(true).await;
    let import = setup.open().await;
    let mut form = EpubForm::new(import.infos());
    form.book.original = "Silver Harbour, the original".into();
    form.suggested_series = Some(Serie {
        id: "ext".into(),
        name: "Great Saga".into(),
        ..Default::default()
    });
    form.source = Some(SourceMetadata {
        name: "Open Library".into(),
        params: json!({"title": "Silver Harbour"})
            .as_object()
            .unwrap()
            .clone(),
    });
    let imported = import.import(&form).await.unwrap();
    assert_eq!(imported.outcome, EpubOutcome::Created);
    assert!(!imported.cover_failed);
    let links = setup.links().await;
    assert_eq!(
        ids(&links["books"]),
        BTreeSet::from([imported.book.as_str()])
    );

    let requests = setup.fake.requests();
    assert!(
        requests
            .iter()
            .any(|request| request.path.ends_with("/books"))
    );
    for request in &requests {
        let bytes = sent_bytes(request);
        for name in NAMES {
            assert!(!holds(&bytes, name), "{name} in {}", request.path);
        }
        assert!(!request.path.ends_with("/image"), "no poster");
    }
    let shown = setup.copy.book("books", &imported.book).await.unwrap();
    let shown = shown.unwrap().item;
    assert_eq!(shown.overview.as_deref(), Some("A useful synopsis."));
    let key = derive_text_key("secret");
    let reveal = |value: &Value| decrypt_text(&key, value.as_str().unwrap()).unwrap();
    setup.stored(|library| {
        let book = library.books[0].as_object().unwrap();
        assert_eq!(reveal(&book["name"]), "The Silver Harbour");
        assert_eq!(reveal(&book["overview"]), "A useful synopsis.");
        let filled: BTreeSet<&str> = (book.iter())
            .filter(|(_, value)| !value.is_null())
            .map(|(field, _)| field.as_str())
            .collect();
        for field in [
            "isbn13",
            "original",
            "params",
            "otherids",
            "asin",
            "openlibraryWorkId",
        ] {
            assert!(!filled.contains(field), "{field}");
        }
        assert_eq!(reveal(&library.series[0]["name"]), "Great Saga");
        let people: Vec<String> = (library.people.iter())
            .map(|person| reveal(&person["name"]))
            .collect();
        assert_eq!(people, ["Ada Author", "Bob Writer"]);
        assert_eq!(reveal(&library.medias[0]["name"]), "harbour.epub");
    });
    // The cover is the file's thumbnail, encrypted with it.
    let sent = (requests.iter())
        .find(|request| request.method == Method::Post && request.path.ends_with("/medias"))
        .unwrap();
    let parts = parts(sent.body.as_ref().unwrap()).await;
    let file = decrypt_file_bytes(&derive_key("secret"), &parts[1].2).unwrap();
    assert_eq!(file.data, epub());
    #[cfg(feature = "photos")]
    {
        let thumb = image::load_from_memory(&file.thumb.expect("the cover")).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (60, 90));
    }

    // Another book of the same people and series finds them by their revealed names.
    let metadata = METADATA.replace("The Silver Harbour", "Second");
    let file = TempFile::new("second.epub", &epub_of(&metadata, "", b""));
    let copy = setup.copy.clone();
    let second = EpubImport::open(copy, "books", &file.0, None, || {})
        .await
        .unwrap();
    second.import(&EpubForm::new(second.infos())).await.unwrap();
    assert_eq!(setup.asked("POST /people"), 2);
    assert_eq!(setup.asked("POST /series"), 1);
}

#[tokio::test]
async fn an_encrypted_library_locked_gets_nothing() {
    let setup = Setup::new(true).await;
    let dir = TempDir::new();
    let copy = opened(&dir, "locked.db", &setup.fake, false).await;
    let import = EpubImport::open(copy, "books", &setup.file.0, None, || {})
        .await
        .unwrap();
    let error = import
        .import(&EpubForm::new(import.infos()))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::PassphraseRequired);
    assert_eq!(setup.changes(), [""; 0]);
    let asked = setup.fake.requests();
    assert!(
        !asked
            .iter()
            .any(|request| request.path.ends_with("/medias/exist"))
    );
}

#[tokio::test]
async fn two_calls_are_one_import() {
    let setup = Setup::new(false).await;
    let import = setup.open().await;
    let form = EpubForm::new(import.infos());
    let (one, two) = tokio::join!(import.import(&form), import.import(&form));
    let one = one.unwrap();
    assert_eq!(one, two.unwrap());
    setup.imported_once(&one).await;
    assert_eq!(setup.asked("POST /medias"), 1);
    assert_eq!(setup.asked("POST /books"), 1);
}

#[tokio::test]
async fn cancelled_it_stops_before_the_book_is_created() {
    // By `cancel`, then by dropping the call.
    for drops in [false, true] {
        let setup = Setup::new(false).await;
        *setup.fake.held.lock().unwrap() = Some("/libraries/books/people".into());
        let closed = setup.fake.gate.lock().await;
        let import = setup.open().await;
        let form = EpubForm::new(import.infos());
        let call = {
            let (import, form) = (import.clone(), form.clone());
            tokio::spawn(async move { import.import(&form).await })
        };
        until("matching", async || {
            import.view().phase == EpubPhase::Matching
        })
        .await;
        if drops {
            call.abort();
        } else {
            import.cancel();
            let ended = tokio::time::timeout(Duration::from_secs(5), call).await;
            let error = ended.expect("stopped").unwrap().unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Cancelled);
        }
        until("stopped", async || import.view().phase == EpubPhase::Idle).await;
        drop(closed);
        setup.stored(|library| assert!(library.books.is_empty()));
        // It can go on: the file is not sent again.
        let imported = import.import(&form).await.unwrap();
        assert_eq!(imported.outcome, EpubOutcome::Created);
        setup.imported_once(&imported).await;
        assert_eq!(setup.asked("POST /medias"), 1);
    }
}

#[tokio::test]
async fn cancelled_once_the_book_is_created_it_goes_on() {
    let setup = Setup::new(false).await;
    *setup.fake.held.lock().unwrap() = Some("/libraries/books/books".into());
    let closed = setup.fake.gate.lock().await;
    let import = setup.open().await;
    let form = EpubForm::new(import.infos());
    let call = {
        let (import, form) = (import.clone(), form.clone());
        tokio::spawn(async move { import.import(&form).await })
    };
    until("creating", async || {
        import.view().phase == EpubPhase::Creating
    })
    .await;
    import.cancel();
    call.abort();
    drop(closed);
    until("done", async || import.view().phase == EpubPhase::Done).await;
    let imported = import.import(&form).await.unwrap();
    setup.imported_once(&imported).await;
}

#[tokio::test]
async fn offline_or_with_no_title_nothing_is_sent() {
    let setup = Setup::new(false).await;
    let import = setup.open().await;
    let mut form = EpubForm::new(import.infos());
    form.book.name = String::new();
    let error = import.import(&form).await.unwrap_err();
    assert_eq!(error.to_string(), "A title is required.");
    assert_eq!(setup.changes(), [""; 0]);

    let dir = TempDir::new();
    let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("m.db")), |_: &_| {})
        .await
        .unwrap();
    let import = EpubImport::open(copy, "books", &setup.file.0, None, || {})
        .await
        .unwrap();
    let error = import.import(&form_of(&import)).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Network);
}

fn form_of(import: &EpubImport) -> EpubForm {
    EpubForm::new(import.infos())
}

#[tokio::test]
async fn a_file_that_is_no_epub_does_not_open() {
    let setup = Setup::new(false).await;
    let file = TempFile::new("a.epub", &zip_of(&[("a.txt", b"a")]));
    let opened = EpubImport::open(setup.copy.clone(), "books", &file.0, None, || {}).await;
    assert!(matches!(opened, Err(EpubError::Invalid { .. })));
    let missing = file.0.with_file_name("missing.epub");
    let opened = EpubImport::open(setup.copy.clone(), "books", &missing, None, || {}).await;
    assert!(matches!(opened, Err(EpubError::File { .. })));
}

#[tokio::test]
async fn the_sources_are_asked_what_the_form_says() {
    let setup = Setup::new(false).await;
    let lookup = Lookup::new(setup.copy.clone(), "books", LookupKind::Book, || {});
    let found = |id: &str, exact: bool| {
        let mut result = json!({"metadata": {"book": {"id": id, "name": id}}});
        if exact {
            result["matchType"] = json!("exactId");
        }
        result
    };
    *setup.fake.search_events.lock().unwrap() = vec![
        json!({"sourceId": "ol", "sourceName": "open_library", "nextPageKey": "p2",
            "results": [found("a", false), found("b", false), found("c", false),
                found("d", false), found("e", false)]}),
        json!({"sourceId": "gb", "sourceName": "google_books",
            "results": [found("f", false), found("g", true)]}),
    ];
    lookup.search_book(&form().search());
    until("searched", async || !lookup.view().searching).await;
    let view = lookup.view();
    assert_eq!(view.error, None);
    assert_eq!(
        view.query,
        "The Silver Harbour · 9781402894626 · Ada Author"
    );
    let suggestions = view.suggestions();
    let titles: Vec<&str> = (suggestions.iter())
        .map(|suggestion| suggestion.result.title.as_str())
        .collect();
    assert_eq!(titles, ["g", "a", "b", "c", "d", "e"], "six, exact first");
    assert_eq!(suggestions[0].source, "Google Books");
    assert_eq!(suggestions[1].source, "Open Library");
    lookup.more("ol");
    until("more asked", async || {
        setup.fake.searches_asked.lock().unwrap().len() == 2
    })
    .await;
    for asked in setup.fake.searches_asked.lock().unwrap().iter() {
        let value = |name: &str| {
            (asked.query.iter())
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(value("name"), Some("The Silver Harbour"), "{asked:?}");
        assert_eq!(value("author"), Some("Ada Author"));
        assert_eq!(value("isbn13"), Some("9781402894626"));
    }
}

#[tokio::test]
async fn nothing_is_searched_from_an_encrypted_library() {
    let setup = Setup::new(true).await;
    let lookup = Lookup::new(setup.copy.clone(), "books", LookupKind::Book, || {});
    lookup.search_book(&form().search());
    until("ended", async || !lookup.view().searching).await;
    assert!(lookup.view().error.is_some());
    assert!(setup.fake.searches_asked.lock().unwrap().is_empty());
}
