//! The search of new titles, on a fake server.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::{Lookup, LookupAdd, LookupKind, LookupRelation};
use crate::Error;
use crate::app::ServerCopy;
use crate::mirror::MirrorOptions;
use crate::mirror::tests::{FakeServer, TempDir, sample_library, server_api, until};
use crate::transport::{Body, Method, Response};
use crate::types::book::{Book, BookType};
use crate::types::person::Person;
use crate::types::tag::Tag;
use crate::types::{ItemWithRelations, Relations};

/// A book that `source` found, as its answer says it.
pub(crate) fn suggestion(answer: Value, source: &str) -> super::BookSuggestion {
    let found = serde_json::from_value(answer).unwrap();
    super::BookSuggestion {
        result: super::lookup_result(source, &[], found).unwrap(),
        source: source.to_owned(),
    }
}

/// A book found by a source.
fn found(id: &str, name: &str, exact: bool, isbn13: Option<&str>) -> Value {
    let book = Book {
        id: id.into(),
        name: name.into(),
        year: Some(2012),
        pages: Some(480),
        isbn13: isbn13.map(str::to_owned),
        ..Default::default()
    };
    let mut result = json!({
        "metadata": {"book": book},
        "relations": {
            "peopleDetails": [Person {
                id: "ext-sanderson".into(),
                name: "Brandon Sanderson".into(),
                ..Default::default()
            }],
            "extImages": [{"type": "poster", "url": {"url": format!("https://covers.test/{id}.jpg")}}],
        },
    });
    if exact {
        result["matchType"] = json!("exactText");
    }
    result
}

fn source(id: &str, name: &str, results: Vec<Value>, next: Option<&str>) -> Value {
    let mut event = json!({"sourceId": id, "sourceName": name, "results": results});
    if let Some(next) = next {
        event["nextPageKey"] = json!(next);
    }
    event
}

#[tokio::test]
async fn finds_new_books_by_source_and_adds_one() {
    let dir = TempDir::new();
    let mut library = sample_library("lib");
    library.info["type"] = json!("books");
    library.books[0]["isbn13"] = json!("9780000000001");
    let fake = FakeServer::new(vec![library]);
    let server = Arc::downgrade(&fake);
    *fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &crate::transport::Request| {
        // A book asked by its source's id: all of it, its type and tags, no cover.
        if request.method == Method::Get && request.path == "/libraries/lib/books/ol%3A2" {
            let full = ItemWithRelations {
                item: Book {
                    id: "ol:2".into(),
                    name: "Skyward".into(),
                    kind: Some(BookType::Manga),
                    isbn13: Some("9780000000002".into()),
                    ..Default::default()
                },
                relations: Some(Relations {
                    tags_details: Some(vec![Tag {
                        id: "ext-space".into(),
                        name: "Space".into(),
                        parent: None,
                        kind: None,
                        alt: None,
                        thumb: None,
                        params: None,
                        modified: 0,
                        added: 0,
                        generated: false,
                        path: "/Space".into(),
                        otherids: None,
                    }]),
                    ..Default::default()
                }),
            };
            let full = serde_json::to_value(full).unwrap();
            return Some(Ok(Response {
                status: 200,
                headers: Vec::new(),
                body: full.to_string().into_bytes(),
            }));
        }
        // Another book asked by id: its source has nothing more.
        if request.method == Method::Get && request.path.starts_with("/libraries/lib/books/") {
            return Some(Ok(Response {
                status: 404,
                headers: Vec::new(),
                body: b"{}".to_vec(),
            }));
        }
        if request.method != Method::Post || request.path != "/libraries/lib/books" {
            return None;
        }
        let Some(Body::Json(sent)) = &request.body else {
            return None;
        };
        let mut created = sent.clone();
        created["id"] = json!("new-book");
        created["modified"] = json!(10_000);
        created["added"] = json!(10_000);
        // In the library: the next sync brings it to the copy.
        let mut stored = created.clone();
        stored.as_object_mut().unwrap().remove("relations");
        server
            .upgrade()?
            .edit("lib", |library| library.books.push(stored));
        Some(Ok(Response {
            status: 200,
            headers: Vec::new(),
            body: created.to_string().into_bytes(),
        }))
    }));
    *fake.search_events.lock().unwrap() = vec![
        source(
            "ol",
            "open_library",
            vec![
                found("ol:1", "Skyward Companion", false, None),
                found("ol:2", "Skyward", true, Some("9780000000002")),
            ],
            Some("page2"),
        ),
        source(
            "gb",
            "google_books",
            vec![
                found("gb:1", "Owned", false, Some("9780000000001")),
                found("gb:2", "Skyward", true, Some("9780000000002")),
            ],
            None,
        ),
    ];
    let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
        .await
        .unwrap();
    let server = Arc::clone(&fake);
    copy.connect(async move { Ok::<_, Error>(server_api(server)) });
    until("the books in the copy", async || {
        !copy.books("lib").await.unwrap_or_default().is_empty()
    })
    .await;

    let lookup = Lookup::new(copy.clone(), "lib", LookupKind::Book, || {});
    assert_eq!(lookup.view().summary, "", "nothing searched");
    lookup.search("  skyward ");
    until("searched", async || !lookup.view().searching).await;
    let view = lookup.view();
    assert_eq!(view.error, None);
    assert_eq!(view.query, "skyward");
    assert_eq!(view.summary, "4 results from 2 sources");
    let open_library = &view.groups[0];
    assert_eq!(open_library.name, "Open Library");
    let titles: Vec<&str> = (open_library.results.iter())
        .map(|r| r.title.as_str())
        .collect();
    assert_eq!(
        titles,
        ["Skyward", "Skyward Companion"],
        "the exact one first"
    );
    let skyward = &open_library.results[0];
    assert!(skyward.exact);
    assert_eq!(skyward.subtitle, "Brandon Sanderson");
    assert_eq!(skyward.meta, "2012 · 480 pages");
    assert_eq!(
        skyward.poster.as_ref().map(|p| p.url.as_str()),
        Some("https://covers.test/ol:2.jpg")
    );
    assert_eq!(skyward.existing, None);
    assert!(open_library.has_more);
    let owned = (view.groups[1].results.iter())
        .find(|result| result.title == "Owned")
        .unwrap();
    assert_eq!(owned.existing.as_deref(), Some("book"), "same ISBN");

    // More of a source: what it had already stays once.
    *fake.search_events.lock().unwrap() = vec![source(
        "ol",
        "open_library",
        vec![
            found("ol:2", "Skyward", true, Some("9780000000002")),
            found("ol:3", "Starsight", false, None),
        ],
        None,
    )];
    lookup.more("ol");
    until("more", async || {
        let view = lookup.view();
        !view.groups[0].loading_more && view.groups[0].results.len() == 3
    })
    .await;
    assert!(!lookup.view().groups[0].has_more);

    // Seen before it is added: its page as its source gives it, nothing created.
    let page = lookup.found_page(&skyward.key).await.unwrap();
    assert_eq!(
        page.book.id, "ol:2",
        "the source's id: its files are searched by it"
    );
    assert_eq!(page.book.name, "Skyward");
    let authors: Vec<&str> = page.authors.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(authors, ["Brandon Sanderson"]);
    assert!(
        page.chips.iter().any(|chip| chip.name == "Space"),
        "its tags: {:?}",
        page.chips
    );
    assert!(
        page.facts
            .iter()
            .any(|fact| fact.label == "Type" && fact.value == "Manga"),
        "{:?}",
        page.facts
    );
    assert!(page.files.is_empty());
    assert!(
        !(fake.requests().iter())
            .any(|r| r.method == Method::Post && r.path == "/libraries/lib/books"),
        "not added"
    );

    // Added with its people made, then opened: its new id. The same book from
    // another source (its ISBN), added meanwhile, waits for it: created once.
    let key = skyward.key.clone();
    let same = (view.groups[1].results.iter())
        .find(|result| result.title == "Skyward")
        .map(|result| result.key.clone())
        .unwrap();
    let (added, same_added) = futures_util::future::join(lookup.add(&key), lookup.add(&same)).await;
    assert_eq!(added.unwrap(), "new-book");
    assert_eq!(same_added.unwrap(), "new-book");
    let book = copy.book("lib", "new-book").await.unwrap();
    assert!(book.is_some(), "in the copy once added");
    assert_eq!(
        lookup.view().result(&key).unwrap().add,
        LookupAdd::Added("new-book".into())
    );
    let created: Vec<_> = (fake.requests().into_iter())
        .filter(|r| r.method == Method::Post && r.path == "/libraries/lib/books")
        .collect();
    assert_eq!(created.len(), 1);
    let query = &created[0].query;
    for upsert in ["upsertTags", "upsertPeople", "upsertSerie"] {
        assert!(
            query.iter().any(|(k, v)| k == upsert && v == "true"),
            "{upsert} in {query:?}"
        );
    }
    let Some(Body::Json(sent)) = &created[0].body else {
        panic!("a JSON body");
    };
    // The book its source gave by id (its type, its tags), with the search's people
    // and cover that it lacked.
    assert_eq!(sent["name"], "Skyward");
    assert_eq!(sent["type"], "manga");
    assert_eq!(sent["relations"]["tagsDetails"][0]["name"], "Space");
    assert_eq!(
        sent["relations"]["peopleDetails"][0]["name"],
        "Brandon Sanderson"
    );
    assert_eq!(
        sent["relations"]["extImages"][0]["url"]["url"],
        "https://covers.test/ol:2.jpg"
    );
    // The same book from another source (its ISBN) is the library's now.
    let other = (lookup.view().groups[1].results.iter())
        .find(|result| result.title == "Skyward")
        .map(|result| (result.key.clone(), result.existing.clone()))
        .unwrap();
    assert_eq!(other.1.as_deref(), Some("new-book"));
    // Again, from another source, or one the library has: its id, not added again.
    assert_eq!(lookup.add(&key).await.unwrap(), "new-book");
    assert_eq!(lookup.add(&other.0).await.unwrap(), "new-book");
    assert_eq!(lookup.add(&owned.key).await.unwrap(), "book");
    let posts = (fake.requests().iter())
        .filter(|r| r.method == Method::Post && r.path == "/libraries/lib/books")
        .count();
    assert_eq!(posts, 1);

    // An add given up on (its view closed) is no longer under way: the next add of
    // its book goes on, and it is created once.
    let starsight = (lookup.view().groups[0].results.iter())
        .find(|result| result.title == "Starsight")
        .map(|result| result.key.clone())
        .unwrap();
    // Polled once then dropped: usually under way, though a fast machine may finish
    // it in that poll. Either way, nothing stays adding and the book is created once.
    let _ = futures_util::FutureExt::now_or_never(lookup.add(&starsight));
    assert_ne!(
        lookup.view().result(&starsight).unwrap().add,
        LookupAdd::Adding
    );
    let again = tokio::time::timeout(Duration::from_secs(10), lookup.add(&starsight));
    let added = again.await.expect("not waiting for the add given up on");
    assert_eq!(added.unwrap(), "new-book");
    let posts = (fake.requests().iter())
        .filter(|r| r.method == Method::Post && r.path == "/libraries/lib/books")
        .count();
    assert_eq!(posts, 2, "Starsight, once");

    // Nothing typed: back to nothing searched.
    lookup.search(" ");
    assert!(lookup.view().groups.is_empty());
    assert!(!lookup.view().searching);
}

#[tokio::test]
async fn a_person_s_search_asks_the_sources_by_a_person_filter() {
    let dir = TempDir::new();
    let mut library = sample_library("lib");
    library.info["type"] = json!("books");
    let fake = FakeServer::new(vec![library]);
    *fake.search_events.lock().unwrap() = vec![source(
        "ol",
        "open_library",
        vec![found("ol:1", "Skyward", false, None)],
        Some("page2"),
    )];
    let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
        .await
        .unwrap();
    let server = Arc::clone(&fake);
    copy.connect(async move { Ok::<_, Error>(server_api(server)) });
    until("connected", async || {
        copy.mirror().library_api("lib").is_some()
    })
    .await;

    let lookup = Lookup::new(copy.clone(), "lib", LookupKind::Book, || {});
    let person = Person {
        id: "local-sanderson".into(),
        name: "Brandon Sanderson".into(),
        imdb: Some("nm1".into()),
        ..Default::default()
    };
    lookup.search_person(&person);
    until("searched", async || !lookup.view().searching).await;
    let view = lookup.view();
    assert_eq!(view.query, "Brandon Sanderson");
    assert_eq!(view.summary, "1 result from 1 source");

    // More of a source asks it by the same person.
    lookup.more("ol");
    until("more", async || !lookup.view().groups[0].loading_more).await;
    let asked = fake.searches_asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    for request in &asked {
        let param = |key: &str| {
            (request.query.iter())
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(param("name"), None, "no name: the person filter only");
        let filters: Value = serde_json::from_str(&param("filters").unwrap()).unwrap();
        assert_eq!(
            filters["people"],
            json!([{"name": "Brandon Sanderson", "ids": {"imdb": "nm1"}}]),
            "their name and their ids in the sources, not the library's own"
        );
    }
    assert_eq!(
        (asked[1].query.iter())
            .find(|(k, _)| k == "pageKey")
            .map(|(_, v)| v.as_str()),
        Some("page2")
    );

    // A typed search afterwards searches by name again.
    lookup.search("skyward");
    until("searched", async || !lookup.view().searching).await;
    let asked = fake.searches_asked.lock().unwrap().clone();
    let last = &asked[2].query;
    assert!(last.iter().any(|(k, v)| k == "name" && v == "skyward"));
    assert!(!last.iter().any(|(k, _)| k == "filters"));
}

#[tokio::test]
async fn a_person_s_movies_found_are_marked_owned_and_added() {
    use crate::types::movie::Movie;
    let dir = TempDir::new();
    let mut library = sample_library("lib");
    library.info["type"] = json!("movies");
    library.movies[0]["imdb"] = json!("tt1");
    let fake = FakeServer::new(vec![library]);
    let server = Arc::downgrade(&fake);
    *fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &crate::transport::Request| {
        if request.method != Method::Post || request.path != "/libraries/lib/movies" {
            return None;
        }
        let Some(Body::Json(sent)) = &request.body else {
            return None;
        };
        let mut created = sent.clone();
        created["id"] = json!("new-film");
        created["modified"] = json!(10_000);
        created["added"] = json!(10_000);
        server
            .upgrade()?
            .edit("lib", |library| library.movies.push(created.clone()));
        Some(Ok(Response {
            status: 200,
            headers: Vec::new(),
            body: created.to_string().into_bytes(),
        }))
    }));
    let movie = |id: &str, name: &str, imdb: &str| {
        let movie = Movie {
            id: id.into(),
            name: name.into(),
            year: Some(2019),
            duration: Some(125),
            imdb: Some(imdb.into()),
            ..Default::default()
        };
        json!({
            "metadata": {"movie": movie},
            "relations": {
                "extImages": [{"type": "poster", "url": {"url": format!("https://posters.test/{id}.jpg")}}],
            },
        })
    };
    *fake.search_events.lock().unwrap() = vec![source(
        "tmdb",
        "tmdb",
        vec![
            movie("tmdb:1", "Film", "tt1"),
            movie("tmdb:2", "New Film", "tt2"),
        ],
        None,
    )];
    let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
        .await
        .unwrap();
    let server = Arc::clone(&fake);
    copy.connect(async move { Ok::<_, Error>(server_api(server)) });
    until("the movies in the copy", async || {
        !copy.movies("lib").await.unwrap_or_default().is_empty()
    })
    .await;

    let lookup = Lookup::new(copy.clone(), "lib", LookupKind::Movie, || {});
    lookup.search_person(&Person {
        id: "alice".into(),
        name: "Alice".into(),
        ..Default::default()
    });
    until("searched", async || !lookup.view().searching).await;
    let view = lookup.view();
    assert_eq!(view.summary, "2 results from 1 source");
    let asked = fake.searches_asked.lock().unwrap().clone();
    assert_eq!(asked[0].path, "/libraries/lib/movies/searchstream");
    let results = &view.groups[0].results;
    let owned = results.iter().find(|r| r.title == "Film").unwrap();
    assert_eq!(owned.existing.as_deref(), Some("film"), "same IMDb id");
    let new = results.iter().find(|r| r.title == "New Film").unwrap();
    assert_eq!(new.existing, None);
    assert_eq!(new.meta, "2019 · 2h 5m");
    assert_eq!(new.subtitle, "");
    assert!(new.poster.is_some());
    assert!(
        lookup.found_page(&new.key).await.is_err(),
        "a movie found has no book page"
    );
    let page = lookup.found_title(&new.key).unwrap();
    assert_eq!((page.title.as_str(), page.poster), ("New Film", Some(0)));

    // Added as its source gave it: the server completes it.
    assert_eq!(lookup.add(&new.key).await.unwrap(), "new-film");
    assert!(copy.movie("lib", "new-film").await.unwrap().is_some());
    assert_eq!(
        lookup.view().result(&new.key).unwrap().add,
        LookupAdd::Added("new-film".into())
    );
    let posted: Vec<_> = (fake.requests().into_iter())
        .filter(|r| r.method == Method::Post && r.path == "/libraries/lib/movies")
        .collect();
    assert_eq!(posted.len(), 1);
    let Some(Body::Json(sent)) = &posted[0].body else {
        panic!("a JSON body");
    };
    assert_eq!(sent["name"], "New Film");
    assert!(sent.get("relations").is_none());
    // Again: its id, not added twice.
    assert_eq!(lookup.add(&new.key).await.unwrap(), "new-film");
}

/// A copy of a library of `kind` whose searches answer `results`, connected.
async fn searching(kind: &str, results: Vec<Value>) -> (TempDir, Arc<FakeServer>, ServerCopy) {
    let dir = TempDir::new();
    let mut library = sample_library("lib");
    library.info["type"] = json!(kind);
    let fake = FakeServer::new(vec![library]);
    *fake.search_events.lock().unwrap() = vec![source("tmdb", "tmdb", results, None)];
    let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
        .await
        .unwrap();
    let server = Arc::clone(&fake);
    copy.connect(async move { Ok::<_, Error>(server_api(server)) });
    until("connected", async || {
        copy.mirror().library_api("lib").is_some()
    })
    .await;
    (dir, fake, copy)
}

#[tokio::test]
async fn a_genre_s_and_a_series_titles_are_searched_by_a_filter() {
    use crate::types::serie::Serie;
    for (library, kind) in [
        ("books", LookupKind::Book),
        ("movies", LookupKind::Movie),
        ("shows", LookupKind::Show),
    ] {
        let (_dir, fake, copy) = searching(library, Vec::new()).await;
        let lookup = Lookup::new(copy, "lib", kind, || {});
        let drama: Tag = serde_json::from_value(json!({
            "id": "local-drama", "name": "Drama", "otherids": ["tmdb:18"],
            "modified": 1, "added": 1, "generated": false, "path": "/",
        }))
        .unwrap();
        lookup.search_related(&LookupRelation::from(&drama));
        assert_eq!(lookup.view().query, "Drama");
        until("searched", async || !lookup.view().searching).await;
        lookup.search_related(&LookupRelation::from(&Serie {
            id: "local-saga".into(),
            name: "Saga".into(),
            ..Default::default()
        }));
        until("searched", async || !lookup.view().searching).await;
        let asked = fake.searches_asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 2);
        let filters = |at: usize| -> Value {
            let query = &asked[at].query;
            assert!(!query.iter().any(|(k, _)| k == "name"), "the filter only");
            let filters = query.iter().find(|(k, _)| k == "filters").unwrap();
            serde_json::from_str(&filters.1).unwrap()
        };
        assert_eq!(
            filters(0)["tags"],
            json!([{"name": "Drama", "ids": {"tmdb": 18}}])
        );
        assert_eq!(
            filters(1)["series"],
            json!([{"name": "Saga"}]),
            "not the library's own id"
        );
    }
}

#[tokio::test]
async fn a_movie_found_is_shown_whole_before_it_is_added() {
    let found = json!({
        "metadata": {"movie": {
            "id": "tmdb:1", "name": "Film", "original": "Le Film", "year": 2019,
            "duration": 125, "overview": "A story.", "status": "released", "country": "fr",
            "imdb": "tt1", "imdbRating": 7.84, "modified": 0, "added": 0, "posterv": 0,
        }},
        "relations": {
            "peopleDetails": [
                {"id": "tmdb:7", "name": "Second", "rank": 2, "roles": ["Actor"],
                 "characters": ["The Baker"], "modified": 0, "added": 0, "posterv": 0},
                {"id": "tmdb:8", "name": "First", "rank": 1, "modified": 0, "added": 0, "posterv": 0},
            ],
            "tagsDetails": [{"id": "x", "name": "Drama", "modified": 1, "added": 1,
                "generated": false, "path": "/"}],
            "extImages": [
                {"type": "background", "url": {"url": "https://images.test/back.jpg"}, "aspectRatio": 1.78},
                {"type": "poster", "url": {"url": "https://images.test/poster.jpg"}},
            ],
        },
    });
    let (_dir, fake, copy) = searching("movies", vec![found]).await;
    copy.mirror().wait_idle().await;
    let lookup = Lookup::new(copy, "lib", LookupKind::Movie, || {});
    lookup.search("film");
    until("searched", async || !lookup.view().searching).await;
    let key = lookup.view().groups[0].results[0].key.clone();
    let before = fake.requests().len();
    let page = lookup.found_title(&key).unwrap();
    assert_eq!(fake.requests().len(), before, "nothing more is asked");
    assert_eq!(page.meta, "2019 · Drama · 2h 5m");
    assert_eq!(page.overview.as_deref(), Some("A story."));
    assert_eq!(page.imdb.as_deref(), Some("7.8"));
    let cast: Vec<(&str, Option<&str>)> = (page.cast.iter())
        .map(|c| (c.person.name.as_str(), c.role.as_deref()))
        .collect();
    assert_eq!(
        cast,
        [("First", None), ("Second", Some("Actor · as The Baker"))]
    );
    assert_eq!(page.cast[0].person.ids, ["tmdb:8"]);
    assert_eq!(page.genres[0].name, "Drama");
    let fact = |label: &str| {
        (page.facts.iter())
            .find(|f| f.label == label)
            .map(|f| f.value.as_str())
    };
    assert_eq!(fact("Status"), Some("Released"));
    assert_eq!(fact("Original title"), Some("Le Film"));
    // Its images are told apart, and its poster is the one said to be.
    assert_eq!((page.poster, page.background), (Some(1), Some(0)));
    assert_eq!(page.images.len(), 2);
    let poster = lookup.view().result(&key).unwrap().poster.clone().unwrap();
    assert_eq!(poster.url, "https://images.test/poster.jpg");
    assert!(
        lookup.image(&key, 2).await.is_err(),
        "it has no third image"
    );
    assert!(lookup.found_title("gone").is_err());
}

#[tokio::test]
async fn a_person_found_is_suggested_and_added() {
    let found = json!({"metadata": {"person": {
        "id": "wiki:7", "name": "Ada", "type": "Author", "country": "GB",
        "modified": 0, "added": 0, "posterv": 0,
    }}});
    let (_dir, fake, copy) = searching("photos", vec![found]).await;
    let server = Arc::downgrade(&fake);
    *fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &crate::transport::Request| {
        if request.method != Method::Post || request.path != "/libraries/lib/people" {
            return None;
        }
        let Some(Body::Json(sent)) = &request.body else {
            return None;
        };
        let mut created = sent.clone();
        created["id"] = json!("new-person");
        created["modified"] = json!(10_000);
        created["added"] = json!(10_000);
        created["posterv"] = json!(0);
        server
            .upgrade()?
            .edit("lib", |library| library.people.push(created.clone()));
        Some(Ok(Response {
            status: 200,
            headers: Vec::new(),
            body: created.to_string().into_bytes(),
        }))
    }));
    let lookup = Lookup::new(copy.clone(), "lib", LookupKind::Person, || {});
    lookup.search("ada");
    until("searched", async || !lookup.view().searching).await;
    let asked = fake.searches_asked.lock().unwrap().clone();
    assert_eq!(asked[0].path, "/libraries/lib/people/searchstream");
    let result = lookup.view().groups[0].results[0].clone();
    assert_eq!(result.meta, "Author · GB");
    let form = crate::app::person::PersonForm::default();
    assert_eq!(form.changes(result.person().unwrap()).len(), 4);
    assert!(lookup.found_title(&result.key).is_err());

    assert_eq!(lookup.add(&result.key).await.unwrap(), "new-person");
    let person = copy.person("lib", "new-person").await.unwrap().unwrap();
    let ids = person.otherids.unwrap();
    assert_eq!(ids.as_slice(), ["wiki:7"], "its source's id is kept");
}

#[tokio::test]
async fn a_show_found_is_shown_whole_before_it_is_added() {
    let found = json!({
        "metadata": {"serie": {
            "id": "tmdb:2", "name": "Show", "type": "tv_short", "year": 2008,
            "status": "ended", "modified": 0, "added": 0, "posterv": 0,
        }},
    });
    let (_dir, _fake, copy) = searching("shows", vec![found]).await;
    let lookup = Lookup::new(copy, "lib", LookupKind::Show, || {});
    lookup.search("show");
    until("searched", async || !lookup.view().searching).await;
    let key = lookup.view().groups[0].results[0].key.clone();
    let page = lookup.found_title(&key).unwrap();
    assert_eq!(page.meta, "2008 · Ended");
    assert_eq!(page.facts[0].value, "TV short");
    assert_eq!((page.poster, page.images.len()), (None, 0));
    assert!(page.cast.is_empty() && page.genres.is_empty());
}

#[test]
fn a_library_s_kind_and_the_user_s_role_say_what_it_searches_online() {
    use super::lookup_kind;
    use crate::types::library::ServerLibraryForRead;
    let library = |kind: &str, crypt: bool, roles: Value| -> ServerLibraryForRead {
        serde_json::from_value(json!({"id": "lib", "name": "Lib", "source": "PathProvider",
            "type": kind, "crypt": crypt, "roles": roles}))
        .unwrap()
    };
    assert_eq!(
        lookup_kind(&library("books", false, json!(null))),
        Some(LookupKind::Book)
    );
    assert_eq!(
        lookup_kind(&library("movies", false, json!(["write"]))),
        Some(LookupKind::Movie)
    );
    assert_eq!(
        lookup_kind(&library("shows", false, json!(["admin"]))),
        Some(LookupKind::Show)
    );
    assert_eq!(lookup_kind(&library("photos", false, json!(null))), None);
    assert_eq!(
        lookup_kind(&library("movies", false, json!(["read"]))),
        None
    );
    assert_eq!(lookup_kind(&library("movies", true, json!(null))), None);
}

/// A genre is known by its own id when it is a source's, never by the library's; an id
/// that does not read leaves the others.
#[test]
fn a_genre_keeps_the_id_of_its_source() {
    let ids = |id: &str, others: &[&str]| {
        let tag: Tag = serde_json::from_value(json!({
            "id": id, "name": "Drama", "otherids": others,
            "modified": 1, "added": 1, "generated": false, "path": "/",
        }))
        .unwrap();
        LookupRelation::from(&tag).ids
    };
    assert_eq!(ids("tmdb:18", &[]), ["tmdb:18"]);
    assert_eq!(
        ids("tmdb:18", &["odd", "trakt:drama"]),
        ["tmdb:18", "trakt:drama"]
    );
    assert_eq!(ids("local-drama", &["tmdb:18"]), ["tmdb:18"]);
    assert!(ids("local-drama", &[]).is_empty());
}
