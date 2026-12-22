//! What the user did on another device reaches the copy, live and after being offline,
//! and never undoes what they did here.

use super::*;

fn rating(media: &str, rating: f64, modified: i64) -> Value {
    json!({"type": "media", "refId": media, "userRef": "me", "rating": rating,
        "modified": modified})
}

fn progress(media: &str, progress: u64, modified: i64) -> Value {
    json!({"mediaRef": media, "userRef": "me", "progress": progress, "modified": modified})
}

fn tell_rating(fake: &FakeServer, value: Value) {
    let payload = json!({"library": "lib", "rating": value});
    fake.send_event("media_rating", "mediaRating", payload);
}

fn tell_progress(fake: &FakeServer, value: Value) {
    let payload = json!({"library": "lib", "progress": value});
    fake.send_event("media_progress", "mediaProgress", payload);
}

fn tell_watched(fake: &FakeServer, kind: &str, id: &str, date: i64) {
    let payload = json!({"type": kind, "id": id, "userRef": "me", "date": date,
        "modified": date});
    fake.send_event("watched", "watched", payload);
}

fn tell_unwatched(fake: &FakeServer, kind: &str, ids: &[&str]) {
    let payload = json!({"type": kind, "ids": ids, "userRef": "me", "modified": 9});
    fake.send_event("unwatched", "unwatched", payload);
}

fn tell_position(fake: &FakeServer, kind: &str, id: &str, progress: u64) {
    tell_position_at(fake, kind, id, progress, 77);
}

fn tell_position_at(fake: &FakeServer, kind: &str, id: &str, progress: u64, modified: i64) {
    let payload = json!({"type": kind, "id": id, "userRef": "me", "progress": progress,
        "modified": modified});
    fake.send_event("view_progress", "viewProgress", payload);
}

/// The rating and the progress of a media of the copy.
async fn marks(mirror: &Mirror, media: &str) -> (Option<f32>, Option<usize>) {
    let media = mirror.media(lib(), media).await.unwrap().unwrap().item;
    (media.rating, media.progress)
}

#[tokio::test]
async fn a_media_s_rating_and_progress_changed_elsewhere_come_live() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let (mirror, fake) = (&setup.mirror, &setup.fake);
    mirror.connect(server_api(fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.wait_idle().await;
    let before = mirror.media(lib(), "m2").await.unwrap().unwrap();
    fake.clear_requests();

    let mut events = mirror.subscribe();
    // One the copy has not, then the same value twice: a change is told once each.
    tell_rating(fake, rating("unknown", 3., 10));
    for _ in 0..2 {
        tell_rating(fake, rating("m2", 7.5, 10));
        tell_progress(fake, progress("m2", 12, 11));
    }
    tell_progress(fake, progress("m3", 5, 12));
    until("the progress of m3", async || {
        marks(mirror, "m3").await.1 == Some(5)
    })
    .await;
    assert_eq!(marks(mirror, "m2").await, (Some(7.5), Some(12)));
    let after = mirror.media(lib(), "m2").await.unwrap().unwrap();
    assert_eq!(after.relations, before.relations, "nothing else changes");
    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let MirrorEvent::Changed { changes, .. } = event {
            told.extend(changes[&SyncKind::Medias].updated.clone());
        }
    }
    assert_eq!(told, ["m2", "m2", "m3"]);
    assert_eq!(fake.requests().len(), 0, "without a read of the server");
}

#[tokio::test]
async fn the_user_s_own_rating_and_progress_waiting_stay() {
    let mut library = sample_library("lib");
    library.medias[1]["rating"] = json!(2.0);
    let setup = setup(vec![library], |_| {}).await;
    let (mirror, fake) = (&setup.mirror, &setup.fake);
    mirror.connect(server_api(fake.clone()));
    synced(mirror, "lib", None).await;
    // The first is refused: the others wait behind it.
    fake.action_errors.lock().unwrap().push_back(403);
    let media = "m2".to_owned();
    let actions = vec![
        Action::MediaRating {
            media: media.clone(),
            rating: 9,
        },
        Action::MediaProgress {
            media: media.clone(),
            progress: 40,
        },
        Action::MediaRename {
            media,
            name: "Mine".into(),
        },
    ];
    mirror.queue(lib(), actions).await.unwrap();
    until("the first is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;

    tell_rating(fake, rating("m2", 4., 10));
    tell_progress(fake, progress("m2", 12, 11));
    tell_progress(fake, progress("m3", 5, 12));
    until("the events are applied", async || {
        marks(mirror, "m3").await.1 == Some(5)
    })
    .await;
    let name = async || mirror.media(lib(), "m2").await.unwrap().unwrap().item.name;
    assert_eq!(marks(mirror, "m2").await, (Some(9.), Some(40)));
    assert_eq!(name().await, "Mine");

    // Discarded: the server's, as told; the others are sent.
    let waiting = mirror.actions(None);
    assert_eq!(waiting.len(), 3);
    mirror.discard(waiting[0].id).await.unwrap();
    assert_eq!(marks(mirror, "m2").await, (Some(4.), Some(40)));
    sent(mirror).await;
    assert_eq!(marks(mirror, "m2").await, (Some(4.), Some(40)), "sent");
}

#[tokio::test]
async fn a_media_deleted_here_comes_back_with_its_rating_from_elsewhere() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let (mirror, fake) = (&setup.mirror, &setup.fake);
    mirror.connect(server_api(fake.clone()));
    synced(mirror, "lib", None).await;
    fake.action_errors.lock().unwrap().push_back(403);
    mirror
        .remove_medias(lib(), &["m2".to_owned()])
        .await
        .unwrap();
    until("the deletion is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;
    tell_rating(fake, rating("m2", 4., 10));
    tell_progress(fake, progress("m3", 5, 12));
    until("the events are applied", async || {
        marks(mirror, "m3").await.1 == Some(5)
    })
    .await;
    assert_eq!(mirror.media(lib(), "m2").await.unwrap(), None);
    mirror.discard_failed(None).await.unwrap();
    assert_eq!(marks(mirror, "m2").await.0, Some(4.));
}

/// A server with a movies, a shows and a books library, and another movies library: the
/// titles known by an IMDb id but the last ones.
fn viewed_libraries() -> Vec<FakeLibrary> {
    let library = |id: &str, kind: &str| {
        let mut library = sample_library(id);
        library.info["type"] = json!(kind);
        library.movies[0]["imdb"] = json!("tt1");
        library.series[0]["imdb"] = json!("tt2");
        library
    };
    let mut local = library("local", "movies");
    local.movies[0]["imdb"] = Value::Null;
    let mut books = library("books", "books");
    let volume = |id: &str, volume: f64| {
        let mut book = books.books[0].clone();
        (book["id"], book["volume"]) = (json!(id), json!(volume));
        book["openlibraryWorkId"] = json!("OL1W");
        book["otherids"] = json!(["guide:5"]);
        book
    };
    let volumes = [volume("one", 1.), volume("two", 2.)];
    books.books.extend(volumes);
    books.books[0]["isbn13"] = json!("978");
    vec![
        library("movies", "movies"),
        local,
        library("shows", "shows"),
        books,
    ]
}

#[tokio::test]
async fn titles_watched_or_stopped_elsewhere_come_live_by_their_history_ids() {
    let setup = setup(viewed_libraries(), |_| {}).await;
    let (mirror, fake) = (&setup.mirror, &setup.fake);
    mirror.connect(server_api(fake.clone()));
    for library in ["movies", "local", "shows", "books"] {
        synced(mirror, library, None).await;
    }
    mirror.wait_idle().await;
    fake.clear_requests();
    let film = async |library: &str| {
        let film = mirror.movie(library, "film").await.unwrap().unwrap().item;
        (film.watched, film.progress, film.progress_modified)
    };
    let episode = async || {
        let episodes = mirror.episodes("shows", Some("show")).await.unwrap();
        (episodes[0].watched, episodes[0].progress)
    };
    let read = async |book: &str| {
        let book = mirror.book("books", book).await.unwrap().unwrap().item;
        book.watched
    };
    let (season, number) = {
        let episodes = mirror.episodes("shows", Some("show")).await.unwrap();
        (episodes[0].season, episodes[0].number)
    };

    // By IMDb id, in the library that knows it; by its id here for the other.
    tell_position(fake, "movie", "movie:imdb/tt1", 500);
    tell_position(fake, "movie", "movie:redseat/film", 600);
    until("the second position", async || {
        film("local").await.1 == Some(600)
    })
    .await;
    assert_eq!(film("local").await, (None, Some(600), Some(77)));
    // The local id is the film's in both.
    assert_eq!(film("movies").await, (None, Some(600), Some(77)));
    // The same position, saved again later.
    tell_position_at(fake, "movie", "movie:redseat/film", 600, 88);
    until("its new date", async || film("local").await.2 == Some(88)).await;
    assert_eq!(film("movies").await, (None, Some(600), Some(88)));

    // Watched: its position goes.
    tell_watched(fake, "movie", "movie:imdb/tt1", 1000);
    tell_position(fake, "movie", "movie:imdb/tt1", 0);
    let id = format!("episode:imdb/tt2/{season}/{number}");
    tell_position(fake, "episode", &id, 300);
    until("the episode's position", async || {
        episode().await.1 == Some(300)
    })
    .await;
    assert_eq!(film("movies").await, (Some(1000), None, None));
    assert_eq!(film("local").await.0, None, "not known by this id");
    let id = format!("episode:redseat/show/{season}/{number}");
    tell_watched(fake, "episode", &id, 2000);

    // Books: an id of the book, of its series with a volume, of another source.
    tell_watched(fake, "book", "book:isbn13/978", 3000);
    tell_watched(fake, "book", "book:olwid/OL1W|volume:2", 3001);
    until("the volume read", async || read("two").await == Some(3001)).await;
    assert_eq!(episode().await.0, Some(2000));
    assert_eq!((read("book").await, read("one").await), (Some(3000), None));
    tell_watched(fake, "book", "book:guide/5", 3002);
    until("both volumes", async || {
        (read("one").await, read("two").await) == (Some(3002), Some(3002))
    })
    .await;

    // Not any more.
    tell_unwatched(fake, "movie", &["imdb:tt1", "movie:imdb/tt1"]);
    tell_unwatched(fake, "book", &["book:redseat/book"]);
    until("the book is not read", async || {
        read("book").await.is_none()
    })
    .await;
    assert_eq!(film("movies").await.0, None);
    assert_eq!(fake.requests().len(), 0, "without a read of the server");
}

#[tokio::test]
async fn a_title_the_user_watched_here_stays_watched_until_discarded() {
    let setup = setup(viewed_libraries(), |_| {}).await;
    let (mirror, fake) = (&setup.mirror, &setup.fake);
    mirror.connect(server_api(fake.clone()));
    for library in ["movies", "local", "shows", "books"] {
        synced(mirror, library, None).await;
    }
    mirror.wait_idle().await;
    fake.action_errors.lock().unwrap().push_back(403);
    mirror
        .set_movie_watched("movies", "film", true)
        .await
        .unwrap();
    until("refused", async || mirror.pending(None).failed == 1).await;
    let film = async |library: &str| {
        let film = mirror.movie(library, "film").await.unwrap().unwrap().item;
        film.watched
    };
    let mine = film("movies").await;
    assert!(mine.is_some());

    tell_watched(fake, "movie", "movie:redseat/film", 1000);
    until("the event is applied", async || {
        film("local").await == Some(1000)
    })
    .await;
    assert_eq!(film("movies").await, mine);
    mirror.discard_failed(None).await.unwrap();
    assert_eq!(film("movies").await, Some(1000), "the server's");
}

#[tokio::test]
async fn a_title_deleted_here_comes_back_as_watched_elsewhere() {
    let setup = setup(viewed_libraries(), |_| {}).await;
    let (mirror, fake) = (&setup.mirror, &setup.fake);
    mirror.connect(server_api(fake.clone()));
    for library in ["movies", "local", "shows", "books"] {
        synced(mirror, library, None).await;
    }
    mirror.wait_idle().await;
    let episode = mirror.episodes("shows", Some("show")).await.unwrap()[0].clone();
    // Refused: the titles are only in the queue.
    fake.action_errors.lock().unwrap().extend([403, 403, 403]);
    let delete_medias = false;
    let deletions = [
        (
            "movies",
            Action::MovieDelete {
                movie: "film".into(),
                delete_medias,
            },
        ),
        (
            "shows",
            Action::SerieDelete {
                serie: "show".into(),
                delete_medias,
            },
        ),
        (
            "books",
            Action::BookDelete {
                book: "two".into(),
                delete_medias,
            },
        ),
    ];
    for (library, deletion) in deletions {
        mirror.queue(library, vec![deletion]).await.unwrap();
    }
    until("refused", async || mirror.pending(None).failed == 3).await;

    tell_watched(fake, "movie", "movie:imdb/tt1", 1000);
    let id = format!("episode:imdb/tt2/{}/{}", episode.season, episode.number);
    tell_watched(fake, "episode", &id, 2000);
    tell_watched(fake, "book", "book:olwid/OL1W|volume:2", 3000);
    tell_watched(fake, "book", "book:isbn13/978", 3001);
    let read = async |book: &str| {
        let book = mirror.book("books", book).await.unwrap();
        book.and_then(|book| book.item.watched)
    };
    until("the last event", async || read("book").await == Some(3001)).await;
    assert_eq!(mirror.movie("movies", "film").await.unwrap(), None);

    mirror.discard_failed(None).await.unwrap();
    let film = mirror.movie("movies", "film").await.unwrap().unwrap().item;
    assert_eq!(film.watched, Some(1000));
    let episodes = mirror.episodes("shows", Some("show")).await.unwrap();
    let back = episodes.iter().find(|e| e.id() == episode.id()).unwrap();
    assert_eq!(back.watched, Some(2000));
    assert_eq!((read("two").await, read("one").await), (Some(3000), None));
}

#[tokio::test]
async fn an_event_come_during_a_refresh_is_not_undone_by_its_older_page() {
    let setup = setup(viewed_libraries(), |_| {}).await;
    let (mirror, fake) = (&setup.mirror, &setup.fake);
    mirror.connect(server_api(fake.clone()));
    for library in ["movies", "local", "shows", "books"] {
        synced(mirror, library, None).await;
    }
    mirror.wait_idle().await;
    *fake.late.lock().unwrap() = Some("/libraries/movies/movies".into());
    let gate = fake.gate.lock().await;
    fake.clear_requests();
    let refresh = tokio::spawn({
        let mirror = mirror.clone();
        async move { mirror.refresh_viewing("movies").await }
    });
    until("the refresh reads", async || !fake.requests().is_empty()).await;
    // The server has it since, and tells it.
    fake.edit("movies", |l| l.movies[0]["watched"] = json!(1000));
    tell_watched(fake, "movie", "movie:imdb/tt1", 1000);
    let watched = async || {
        let film = mirror.movie("movies", "film").await.unwrap().unwrap().item;
        film.watched
    };
    until("the event is applied", async || {
        watched().await == Some(1000)
    })
    .await;
    drop(gate);
    refresh.await.unwrap().unwrap();
    assert_eq!(watched().await, Some(1000));
}

#[tokio::test]
async fn what_was_done_elsewhere_while_offline_is_read_at_the_next_connection() {
    let mut library = catalog_library("books");
    library.ratings = vec![rating("m1", 5., 100)];
    library.progresses = vec![progress("m1", 3, 110)];
    let setup = setup(vec![library], |_| {}).await;
    let (mirror, fake) = (&setup.mirror, &setup.fake);
    mirror.connect(server_api(fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.wait_idle().await;
    assert_eq!(marks(mirror, "m1").await, (Some(5.), Some(3)));
    mirror.disconnect();

    // On another device; and here, one of them, offline.
    fake.edit("lib", |library| {
        library.books[0]["watched"] = json!(500);
        library.ratings.push(rating("m2", 6., 200));
        library.ratings.push(rating("m3", 8., 201));
        library.progresses.push(progress("m2", 44, 210));
    });
    let mine = Action::MediaRating {
        media: "m3".into(),
        rating: 1,
    };
    fake.action_errors.lock().unwrap().push_back(403);
    mirror.queue(lib(), vec![mine]).await.unwrap();
    fake.clear_requests();
    let before = synced_at(mirror, "lib");
    mirror.connect(server_api(fake.clone()));
    synced(mirror, "lib", before).await;
    mirror.wait_idle().await;
    until("the user's is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;

    let book = mirror.book(lib(), "book").await.unwrap().unwrap().item;
    assert_eq!(book.watched, Some(500));
    assert_eq!(marks(mirror, "m2").await, (Some(6.), Some(44)));
    assert_eq!(marks(mirror, "m3").await.0, Some(1.), "the user's stays");
    mirror.discard_failed(None).await.unwrap();
    assert_eq!(marks(mirror, "m3").await.0, Some(8.), "the server's");

    // Only what changed since the last read is asked.
    let after = |path: &str| -> Vec<String> {
        (fake.requests().iter())
            .filter(|r| r.path == format!("/libraries/lib/{path}"))
            .filter(|r| path != "ratings" || param(r, "type").is_some())
            .map(|r| param(r, "after").unwrap_or_default().to_owned())
            .collect()
    };
    assert_eq!(after("progresses"), ["109"]);
    assert_eq!(after("ratings").first().unwrap(), "99");

    // The newest change read is where the next read starts, whatever came before it.
    mirror.disconnect();
    fake.clear_requests();
    let before = synced_at(mirror, "lib");
    mirror.connect(server_api(fake.clone()));
    synced(mirror, "lib", before).await;
    mirror.wait_idle().await;
    assert_eq!(after("progresses"), ["209"]);
    assert_eq!(after("ratings").first().unwrap(), "200");
}

#[tokio::test]
async fn an_event_come_during_the_catch_up_does_not_undo_it() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let (mirror, fake) = (&setup.mirror, &setup.fake);
    mirror.connect(server_api(fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.wait_idle().await;
    let older = mirror.media(lib(), "m1").await.unwrap().unwrap();
    let started = mirror.inner.viewing.started();
    fake.edit("lib", |library| {
        library.ratings.push(rating("m1", 6., 900));
        library.progresses.push(progress("m1", 44, 910));
    });
    let api = mirror.library_api(lib()).unwrap();
    mirror.inner.catch_up_medias(&api).await.unwrap();
    assert_eq!(marks(mirror, "m1").await, (Some(6.), Some(44)));
    // Read from the server before, written after.
    let changes = Changes {
        medias: vec![older],
        ..Default::default()
    };
    (mirror.inner)
        .write_fetched(lib(), 0, changes, started, HashSet::new())
        .await
        .unwrap();
    assert_eq!(marks(mirror, "m1").await, (Some(6.), Some(44)));
}
