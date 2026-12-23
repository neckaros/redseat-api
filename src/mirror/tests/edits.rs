//! The edits of movies, shows, tags, channels and books made offline, and the deletions
//! of titles, against the fake server.

use super::*;
use crate::transport::{Body, Method};
use crate::types::channel::Channel;
use crate::types::media::{FileEpisode, MediaForUpdate};
use crate::types::movie::MovieStatus;
use crate::types::serie::SerieStatus;

/// What the fake server does of a change of a movie, a show, a tag or a channel, or of
/// the deletion of a title, as the server does it (`path` after the library's).
/// `None`: another request.
pub(super) fn change(
    library: &mut FakeLibrary,
    request: &Request,
    path: &[&str],
) -> Option<crate::Result<Value>> {
    let missing = || Err(crate::Error::from_status(404, Some(&request.path), b""));
    let body = match &request.body {
        Some(Body::Json(body)) => body.clone(),
        _ => Value::Null,
    };
    let now = crate::client::now_ms();
    Some(match (&request.method, path) {
        (Method::Patch, [kind @ ("movies" | "series"), id]) => {
            let items = match *kind {
                "movies" => &mut library.movies,
                _ => &mut library.series,
            };
            let next = items.iter().map(modified).max().unwrap_or(0) + 1;
            let Some(item) = items.iter_mut().find(|i| item_id(i) == *id) else {
                return Some(missing());
            };
            let relations: MediaForUpdate = serde_json::from_value(json!({
                "addTags": body["addTags"], "removeTags": body["removeTags"],
                "addSeries": body["addSeries"], "removeSeries": body["removeSeries"],
            }))
            .unwrap();
            for (field, value) in body.as_object().unwrap() {
                let field = match field.as_str() {
                    // The names of the server's movie update.
                    "imdb_rating" => "imdbRating",
                    "imdb_votes" => "imdbVotes",
                    "trakt_rating" => "traktRating",
                    "trakt_votes" => "traktVotes",
                    field => field,
                };
                if value.is_null() || field.starts_with("add") || field.starts_with("remove") {
                    continue;
                }
                item[field] = match field {
                    // A text holding a list.
                    "otherids" => serde_json::from_str(value.as_str().unwrap()).unwrap(),
                    _ => value.clone(),
                };
            }
            update_media(item, &relations);
            item["modified"] = json!(next);
            Ok(item.clone())
        }
        (Method::Patch, ["tags", id]) => {
            let mut tags: HashMap<String, Tag> = (library.tags.iter())
                .map(|t| serde_json::from_value::<Tag>(t.clone()).unwrap())
                .map(|t| (t.id.clone(), t))
                .collect();
            let next = tags.values().map(|t| t.modified).max().unwrap_or(0) + 1;
            let Some(tag) = tags.get_mut(*id) else {
                return Some(missing());
            };
            let update: crate::types::tag::TagForUpdate = serde_json::from_value(body).unwrap();
            tag.name = update.name.unwrap_or(std::mem::take(&mut tag.name));
            if let Some(parent) = update.parent {
                tag.parent = Some(parent).filter(|parent| !parent.is_empty());
            }
            let mut alt = update.alt.or(tag.alt.take()).unwrap_or_default();
            alt.extend(update.add_alts.unwrap_or_default());
            alt.retain(|alt| !update.remove_alts.iter().flatten().any(|r| r == alt));
            tag.alt = Some(alt);
            let mut ids = tag
                .otherids
                .take()
                .map(|o| o.into_vec())
                .unwrap_or_default();
            ids.extend(update.add_otherids.unwrap_or_default());
            ids.retain(|id| !update.remove_otherids.iter().flatten().any(|r| r == id));
            tag.otherids = Some(ids.into());
            tag.modified = next;
            for moved in super::super::items::repath(&mut tags, id) {
                tags.get_mut(&moved).unwrap().modified = next;
            }
            library.tags = tags.values().map(to_value).collect();
            Ok(to_value(&tags[*id]))
        }
        (Method::Delete, [kind @ ("movies" | "series" | "books"), id]) => {
            let (items, element, links) = match *kind {
                "movies" => (&mut library.movies, ElementType::Movie, "movies"),
                "series" => (&mut library.series, ElementType::Serie, "series"),
                _ => (&mut library.books, ElementType::Book, "books"),
            };
            let Some(at) = items.iter().position(|i| item_id(i) == *id) else {
                return Some(missing());
            };
            let removed = items.remove(at);
            library
                .deleted
                .push(RsDeleted::new(element, (*id).into(), now));
            let linked = |item: &Value| {
                (item["relations"][links].as_array().into_iter().flatten())
                    .any(|link| link == id || link["id"] == *id)
            };
            // Its medias go with it, or only their link.
            if param(request, "deleteMedias") == Some("true") {
                let (gone, kept) = (std::mem::take(&mut library.medias).into_iter())
                    .partition::<Vec<_>, _>(&linked);
                library.medias = kept;
                (library.deleted).extend(
                    (gone.iter()).map(|m| RsDeleted::new(ElementType::Media, item_id(m), now)),
                );
            }
            for item in library.medias.iter_mut().chain(&mut library.movies) {
                if linked(item) {
                    (item["relations"][links].as_array_mut().unwrap())
                        .retain(|link| link != id && link["id"] != *id);
                    item["modified"] = json!(now);
                }
            }
            if *kind == "series" {
                library.episodes.retain(|e| e["serie"] != *id);
                for book in library.books.iter_mut().filter(|b| b["serieRef"] == *id) {
                    let fields = book.as_object_mut().unwrap();
                    fields.remove("serieRef");
                    fields.remove("chapter");
                    book["modified"] = json!(now);
                }
            }
            Ok(removed)
        }
        (method @ (Method::Post | Method::Delete), ["channels", id, "tags", rest @ ..]) => {
            let Some(channel) = library.channels.iter_mut().find(|c| item_id(c) == *id) else {
                return Some(missing());
            };
            let mut tags = channel["tags"].as_array().cloned().unwrap_or_default();
            match (method, rest) {
                (Method::Post, []) if !tags.contains(&body["tagId"]) => {
                    tags.push(body["tagId"].clone());
                }
                (Method::Delete, [tag]) => tags.retain(|t| t != tag),
                _ => {}
            }
            channel["tags"] = Value::Array(tags);
            channel["modified"] = json!(modified(channel) + 1);
            Ok(json!({"status": "ok"}))
        }
        _ => return None,
    })
}

/// Everything the copy has of the library, but empty values and lists (the same as
/// none), the order of lists and, with `undated`, the dates.
async fn whole(mirror: &Mirror, undated: bool) -> Vec<(SyncKind, Value)> {
    fn clean(value: Value, undated: bool) -> Value {
        match value {
            Value::Object(fields) => Value::Object(
                (fields.into_iter())
                    .filter(|(name, _)| !undated || name != "modified")
                    .map(|(name, value)| (name, clean(value, undated)))
                    .filter(|(_, value)| {
                        !value.is_null()
                            && !value.as_array().is_some_and(Vec::is_empty)
                            && !value.as_object().is_some_and(|fields| fields.is_empty())
                    })
                    .collect(),
            ),
            Value::Array(mut values) => {
                values.sort_by_key(Value::to_string);
                Value::Array(values)
            }
            value => value,
        }
    }
    let mut items = Vec::new();
    for kind in SyncKind::ALL {
        let values = match kind {
            SyncKind::Medias => {
                let medias = mirror.inner.store.medias(lib(), MediaQuery::default(), 0);
                medias.await.unwrap().iter().map(to_value).collect()
            }
            kind => mirror.inner.store.items(lib(), kind, None).await.unwrap(),
        };
        let mut values: Vec<Value> = values.into_iter().map(|v| clean(v, undated)).collect();
        values.sort_by_key(item_id);
        items.extend(values.into_iter().map(|value| (kind, value)));
    }
    items
}

fn at(id: &str, season: Option<u32>, episode: Option<u32>) -> FileEpisode {
    FileEpisode {
        id: id.into(),
        season,
        episode,
        episode_to: None,
    }
}

/// A show of two medias, a movie and a book in it, the movie of a media, the book of
/// another; a third media with a tag.
fn titles_library() -> FakeLibrary {
    let mut library = catalog_library("shows");
    library.tags[0]["path"] = json!("/");
    library.tags[1]["path"] = json!("/animals/");
    library.medias = vec![
        media(
            "e1",
            100,
            json!({"series": [{"id": "show", "season": 1, "episode": 1}]}),
        ),
        media(
            "e2",
            110,
            json!({"series": [{"id": "show", "season": 1, "episode": 2}, {"id": "album"}]}),
        ),
        media(
            "f1",
            120,
            json!({"movies": ["film"], "tags": [{"id": "cats"}]}),
        ),
        media("b1", 130, json!({"books": ["book"]})),
        media("m1", 140, json!({"tags": [{"id": "animals"}]})),
    ];
    library.series.push(serie("album", "Album", 10));
    library.movies[0]["relations"] = json!({"tags": [{"id": "animals"}],
        "series": [{"id": "show"}, {"id": "album"}]});
    library.books[0]["serieRef"] = json!("show");
    library.books[0]["volume"] = json!(2.0);
    library.books[0]["chapter"] = json!(7.0);
    library.episodes.push(to_value(Episode {
        serie: "show".into(),
        season: 1,
        number: 1,
        modified: 10,
        ..Default::default()
    }));
    library.ratings = vec![json!({"type": "serie", "refId": "show", "userRef": "me",
        "rating": 8.0, "modified": 10})];
    library
}

fn movie_change(change: MovieChange) -> Action {
    Action::MovieUpdate {
        movie: "film".into(),
        data: Box::new(change),
    }
}

fn serie_change(change: SerieChange) -> Action {
    Action::SerieUpdate {
        serie: "show".into(),
        data: Box::new(change),
    }
}

fn tag_change(tag: &str, change: TagChange) -> Action {
    Action::TagUpdate {
        tag: tag.into(),
        data: Box::new(change),
    }
}

fn rename(tag: &str, name: &str) -> Action {
    tag_change(
        tag,
        TagChange {
            name: Some(name.into()),
            ..Default::default()
        },
    )
}

fn move_tag(tag: &str, parent: &str) -> Action {
    tag_change(
        tag,
        TagChange {
            parent: Some(parent.into()),
            ..Default::default()
        },
    )
}

fn rate_media(media: &str, rating: u16) -> Action {
    Action::MediaRating {
        media: media.into(),
        rating,
    }
}

fn delete(kind: SyncKind, id: &str, delete_medias: bool) -> Action {
    let id = id.to_owned();
    match kind {
        SyncKind::Movies => Action::MovieDelete {
            movie: id,
            delete_medias,
        },
        SyncKind::Series => Action::SerieDelete {
            serie: id,
            delete_medias,
        },
        _ => Action::BookDelete {
            book: id,
            delete_medias,
        },
    }
}

/// Every edit of a movie, a show, a book and a tag.
fn edits() -> Vec<Action> {
    vec![
        movie_change(MovieChange {
            name: Some("The film".into()),
            kind: Some(json!("documentary")),
            status: Some(MovieStatus::Released),
            year: Some(1999),
            overview: Some("A film.".into()),
            airdate: Some(1_000),
            imdb_rating: Some(7.5),
            trakt_votes: Some(12),
            tmdb: Some(42),
            ..Default::default()
        }),
        Action::MovieAddTags {
            movie: "film".into(),
            tags: vec![reference("cats"), reference("animals")],
        },
        Action::MovieRemoveTags {
            movie: "film".into(),
            tags: vec!["animals".into()],
        },
        Action::MovieAddSeries {
            movie: "film".into(),
            series: vec![at("saga", None, Some(3))],
        },
        Action::MovieRemoveSeries {
            movie: "film".into(),
            series: vec![at("album", None, None)],
        },
        serie_change(SerieChange {
            name: Some("The show".into()),
            alt: Some(vec!["Shows".into()]),
            otherids: Some(vec!["source:1".to_owned()].into()),
            status: Some(SerieStatus::Ended),
            year: Some(2001),
            trakt_rating: Some(8.0),
            tvdb: Some(7),
            ..Default::default()
        }),
        Action::SerieAddTags {
            serie: "show".into(),
            tags: vec![reference("cats")],
        },
        Action::SerieRemoveTags {
            serie: "show".into(),
            tags: vec!["animals".into()],
        },
        Action::BookUpdate {
            book: "book".into(),
            data: Box::new(BookChange {
                airdate: Some(2_000),
                original: Some("Le livre".into()),
                pages: Some(320),
                openlibrary_edition_id: Some("OL1M".into()),
                openlibrary_work_id: Some("OL1W".into()),
                google_books_volume_id: Some("gb".into()),
                asin: Some("B00".into()),
                otherids: Some(vec!["source:2".to_owned()].into()),
                ..Default::default()
            }),
        },
        Action::PersonUpdate {
            person: "alice".into(),
            data: Box::new(PersonChange {
                imdb: Some("nm1".into()),
                slug: Some("alice".into()),
                tmdb: Some(1),
                trakt: Some(2),
                otherids: Some(vec!["source:3".to_owned()].into()),
                ..Default::default()
            }),
        },
        tag_change(
            "cats",
            TagChange {
                name: Some("Kittens".into()),
                add_alts: Some(vec!["Cats".into()]),
                add_otherids: Some(vec!["source:4".into()]),
                ..Default::default()
            },
        ),
    ]
}

#[test]
fn the_new_actions_keep_the_phone_apps_names_in_json() {
    let actions = [
        (movie_change(Default::default()), "movie.update"),
        (serie_change(Default::default()), "series.update"),
        (rename("t", "T"), "tag.update"),
        (delete(SyncKind::Movies, "film", true), "movie.delete"),
        (delete(SyncKind::Series, "show", false), "series.delete"),
        (delete(SyncKind::Books, "book", true), "book.delete"),
    ];
    for (action, name) in actions {
        let json = serde_json::to_value(&action).unwrap();
        assert_eq!((json["type"].as_str(), action.name()), (Some(name), name));
        assert_eq!(serde_json::from_value::<Action>(json).unwrap(), action);
    }
    let json = serde_json::to_value(delete(SyncKind::Series, "show", true)).unwrap();
    assert_eq!(
        json,
        json!({"type": "series.delete", "serie": "show", "deleteMedias": true})
    );
    assert_eq!(rename("t", "Toys").describe(), "Rename tag to \"Toys\"");
    assert_eq!(move_tag("t", "").describe(), "Update tag details");
    for action in edits() {
        let json = serde_json::to_value(&action).unwrap();
        assert_eq!(json["type"], action.name());
        assert_eq!(serde_json::from_value::<Action>(json).unwrap(), action);
    }
}

#[tokio::test]
async fn edits_made_offline_show_at_once_are_undone_and_reach_the_server() {
    let setup = setup(vec![titles_library()], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();
    let before = whole(mirror, false).await;

    // Each alone, then discarded; then all together, discarded in any order.
    for edit in edits() {
        mirror.queue(lib(), vec![edit.clone()]).await.unwrap();
        assert_ne!(whole(mirror, false).await, before, "{edit:?} shows");
        mirror.discard(mirror.actions(None)[0].id).await.unwrap();
        assert_eq!(whole(mirror, false).await, before, "{edit:?} undone");
    }
    mirror.queue(lib(), edits()).await.unwrap();
    let edited = whole(mirror, true).await;
    let film = mirror.movie(lib(), "film").await.unwrap().unwrap();
    assert_eq!(
        (film.item.name.as_str(), film.item.year),
        ("The film", Some(1999))
    );
    let relations = film.relations.unwrap();
    assert_eq!(relations.tags.unwrap(), [reference("cats")]);
    let series = relations.series.unwrap();
    assert_eq!(series, [at("show", None, None), at("saga", None, Some(3))]);
    let actions = mirror.actions(None);
    for action in actions
        .iter()
        .step_by(2)
        .chain(actions.iter().skip(1).step_by(2))
    {
        mirror.discard(action.id).await.unwrap();
    }
    assert_eq!(whole(mirror, false).await, before);

    // Sent once connected, then read again: the server has what the copy showed.
    mirror.queue(lib(), edits()).await.unwrap();
    setup.fake.clear_requests();
    mirror.connect(server_api(setup.fake.clone()));
    sent(mirror).await;
    sync_again(mirror, "lib").await;
    assert_eq!(whole(mirror, true).await, edited);
    let changes = changes_sent(&setup.fake);
    assert_eq!(changes.len(), edits().len());
    let (_, path, body) = &changes[0];
    assert_eq!(path, "/libraries/lib/movies/film");
    assert_eq!(body["imdb_rating"], 7.5, "the server's name");
}

#[tokio::test]
async fn an_edit_replaces_an_older_one_and_a_refused_one_stays_until_discarded() {
    let setup = setup(vec![titles_library()], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let before = whole(mirror, false).await;
    mirror.disconnect();
    let named = |name: &str| {
        movie_change(MovieChange {
            name: Some(name.into()),
            ..Default::default()
        })
    };
    for name in ["A", "B"] {
        mirror.queue(lib(), vec![named(name)]).await.unwrap();
    }
    assert_eq!(mirror.actions(None).len(), 1, "the last name only");

    setup.fake.action_errors.lock().unwrap().push_back(403);
    mirror.connect(server_api(setup.fake.clone()));
    until("the edit is refused", async || {
        mirror.pending(None).failed == 1
    })
    .await;
    let film = mirror.movie(lib(), "film").await.unwrap().unwrap();
    assert_eq!(film.item.name, "B", "shown until discarded");
    mirror.discard_failed(None).await.unwrap();
    assert_eq!(whole(mirror, false).await, before);
}

#[tokio::test]
async fn edits_waiting_stay_over_a_sync_page_and_a_live_event() {
    let setup = setup(vec![titles_library()], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    *setup.fake.held.lock().unwrap() = Some("/libraries/lib/movies/film".into());
    let gate = setup.fake.gate.lock().await;
    let film = async || mirror.movie(lib(), "film").await.unwrap().unwrap();
    let name = MovieChange {
        name: Some("Mine".into()),
        ..Default::default()
    };
    let tags = Action::MovieAddTags {
        movie: "film".into(),
        tags: vec![reference("cats")],
    };
    let both = [reference("animals"), reference("cats")];
    mirror
        .queue(lib(), vec![movie_change(name), tags])
        .await
        .unwrap();

    // An event without relations: the copy's stay, with the tag not sent yet.
    let mut live = film().await.item;
    (live.name, live.overview, live.modified) = ("Theirs".into(), Some("Live".into()), 20);
    setup.fake.send_event(
        "movies",
        "movies",
        json!({"library": "lib", "movies": [{"action": "updated", "movie": live}]}),
    );
    until("the event is applied", async || {
        film().await.item.overview.as_deref() == Some("Live")
    })
    .await;
    let rebased = film().await;
    assert_eq!(rebased.item.name, "Mine");
    let relations = rebased.relations.unwrap();
    assert_eq!(relations.series.unwrap().len(), 2);
    assert_eq!(relations.tags.unwrap(), both);

    // A sync page (once the sync the event asked for is over).
    mirror.wait_idle().await;
    setup.fake.edit("lib", |library| {
        library.movies[0]["name"] = json!("Theirs again");
        library.movies[0]["country"] = json!("FR");
        library.movies[0]["relations"]["tags"] = json!([{"id": "dogs"}]);
        library.movies[0]["modified"] = json!(30);
    });
    sync_again(mirror, "lib").await;
    let rebased = film().await;
    assert_eq!(rebased.item.country.as_deref(), Some("FR"));
    assert_eq!(rebased.item.name, "Mine");
    assert_eq!(rebased.relations.unwrap().tags.unwrap().len(), 2);

    // The tag discarded: what the server last sent.
    let tag = mirror.actions(None)[1].id;
    mirror.discard(tag).await.unwrap();
    let tags = film().await.relations.unwrap().tags.unwrap();
    assert_eq!(tags, [reference("dogs")]);
    drop(gate);
    sent(mirror).await;
    assert_eq!(film().await.item.name, "Mine");
}

#[tokio::test]
async fn a_tag_s_descendants_follow_it_at_once_and_never_become_its_parent() {
    let mut library = sample_library("lib");
    library.tags = vec![
        json!({"id": "a", "name": "A", "parent": null, "path": "/"}),
        json!({"id": "b", "name": "B", "parent": "a", "path": "/A/"}),
        json!({"id": "c", "name": "C", "parent": "b", "path": "/A/B/"}),
        json!({"id": "d", "name": "D", "parent": null, "path": "/"}),
    ];
    for tag in &mut library.tags {
        for (field, value) in [("modified", json!(10)), ("added", json!(10))] {
            tag[field] = value;
        }
        tag["generated"] = json!(false);
    }
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let before = whole(mirror, false).await;
    let paths = async || -> Vec<String> {
        let mut tags = mirror.tags(lib()).await.unwrap();
        tags.sort_by(|a, b| a.id.cmp(&b.id));
        tags.iter()
            .map(|tag| format!("{}{}", tag.path, tag.name))
            .collect()
    };
    assert_eq!(paths().await, ["/A", "/A/B", "/A/B/C", "/D"]);

    // Under itself, its own descendant, or no tag: refused, nothing queued.
    for parent in ["a", "c", "nope"] {
        mirror
            .queue(lib(), vec![move_tag("a", parent)])
            .await
            .unwrap_err();
    }
    assert!(mirror.actions(None).is_empty());

    *setup.fake.held.lock().unwrap() = Some("/libraries/lib/tags/a".into());
    let gate = setup.fake.gate.lock().await;
    mirror
        .queue(lib(), vec![rename("a", "Z"), move_tag("b", "d")])
        .await
        .unwrap();
    assert_eq!(paths().await, ["/Z", "/D/B", "/D/B/C", "/D"]);
    // Now under the new tree: `a` can go under `c`, `d` cannot.
    mirror
        .queue(lib(), vec![move_tag("d", "c")])
        .await
        .unwrap_err();

    // Read from the server meanwhile, the paths stay.
    setup.fake.edit("lib", |library| {
        library.tags[2]["alt"] = json!(["See"]);
        library.tags[2]["modified"] = json!(20);
    });
    sync_again(mirror, "lib").await;
    let c = mirror.tag(lib(), "c").await.unwrap().unwrap();
    assert_eq!(
        (c.path.as_str(), c.alt),
        ("/D/B/", Some(vec!["See".into()]))
    );

    // The move discarded, then sent: the server's own paths.
    let moved = (mirror.actions(None).into_iter())
        .find(|a| a.status == ActionStatus::Pending)
        .map(|a| a.id);
    if let Some(moved) = moved {
        mirror.discard(moved).await.unwrap();
        assert_eq!(paths().await, ["/Z", "/Z/B", "/Z/B/C", "/D"]);
    }
    drop(gate);
    sent(mirror).await;
    sync_again(mirror, "lib").await;
    let server = whole(mirror, false).await;
    assert_ne!(server, before);
    assert_eq!(paths().await[0], "/Z");

    // Offline, both discarded: as the server has them.
    mirror.disconnect();
    mirror
        .queue(
            lib(),
            vec![move_tag("d", "c"), rename("a", "Y"), move_tag("b", "")],
        )
        .await
        .unwrap();
    for action in mirror.actions(None) {
        mirror.discard(action.id).await.unwrap();
    }
    assert_eq!(whole(mirror, false).await, server);
}

#[tokio::test]
async fn a_title_deleted_offline_goes_at_once_as_the_server_does_it() {
    for (kind, id) in [
        (SyncKind::Series, "show"),
        (SyncKind::Movies, "film"),
        (SyncKind::Books, "book"),
    ] {
        for medias in [false, true] {
            let setup = setup(vec![titles_library()], |_| {}).await;
            let mirror = &setup.mirror;
            mirror.connect(server_api(setup.fake.clone()));
            synced(mirror, "lib", None).await;
            mirror.disconnect();
            let before = whole(mirror, false).await;
            let mut events = mirror.subscribe();
            let action = delete(kind, id, medias);
            mirror.queue(lib(), vec![action.clone()]).await.unwrap();
            loop {
                if let MirrorEvent::Changed { changes, .. } = events.recv().await.unwrap() {
                    assert!(changes[&kind].removed.contains(id));
                    break;
                }
            }
            let deleted = whole(mirror, true).await;
            assert_eq!(
                mirror.count(lib(), SyncKind::Medias).await.unwrap(),
                match (medias, kind) {
                    (false, _) => 5,
                    (true, SyncKind::Series) => 3,
                    (true, _) => 4,
                }
            );
            if kind == SyncKind::Series {
                assert_eq!(mirror.count(lib(), SyncKind::Episodes).await.unwrap(), 0);
                let book = mirror.book(lib(), "book").await.unwrap().unwrap().item;
                let place = (book.serie_ref, book.chapter, book.volume);
                assert_eq!(place, (None, None, Some(2.0)));
            }

            // Discarded: everything is back.
            mirror.discard(mirror.actions(None)[0].id).await.unwrap();
            assert_eq!(whole(mirror, false).await, before, "{action:?} undone");

            // Sent: the server did what the copy shows.
            mirror.queue(lib(), vec![action.clone()]).await.unwrap();
            setup.fake.clear_requests();
            mirror.connect(server_api(setup.fake.clone()));
            sent(mirror).await;
            sync_again(mirror, "lib").await;
            assert_eq!(whole(mirror, true).await, deleted, "{action:?}");
            assert_eq!(changes_sent(&setup.fake).len(), 1);
            setup.fake.edit("lib", |library| {
                assert_eq!(
                    library.medias.len(),
                    deleted
                        .iter()
                        .filter(|(k, _)| *k == SyncKind::Medias)
                        .count()
                );
            });
        }
    }
}

#[tokio::test]
async fn a_title_s_deletion_drops_what_waits_for_it_but_not_the_links() {
    let setup = setup(vec![titles_library()], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();
    let before = whole(mirror, false).await;
    let m1 = Action::MediaMovie {
        media: "m1".into(),
        movie: "film".into(),
    };
    mirror
        .queue(
            lib(),
            vec![
                movie_change(MovieChange {
                    name: Some("Mine".into()),
                    ..Default::default()
                }),
                rate_media("f1", 9),
                Action::TitleRating {
                    kind: ElementType::Movie,
                    id: "film".into(),
                    rating: 7,
                },
                m1.clone(),
                rate_media("b1", 3),
            ],
        )
        .await
        .unwrap();
    let action = delete(SyncKind::Movies, "film", true);
    mirror.queue(lib(), vec![action.clone()]).await.unwrap();
    let waiting: Vec<Action> = mirror.actions(None).into_iter().map(|a| a.action).collect();
    // The media put in the movie goes with it on the server only once it is there.
    assert_eq!(waiting, [m1, rate_media("b1", 3), action]);
    assert_eq!(mirror.count(lib(), SyncKind::Medias).await.unwrap(), 3);

    // The link discarded: the media was not the movie's.
    mirror.discard(mirror.actions(None)[0].id).await.unwrap();
    assert!(mirror.media(lib(), "m1").await.unwrap().is_some());
    assert!(mirror.media(lib(), "f1").await.unwrap().is_none());
    for action in mirror.actions(None) {
        mirror.discard(action.id).await.unwrap();
    }
    assert_eq!(whole(mirror, false).await, before);

    // Sent in order: the media linked, then the movie and its medias deleted.
    let link = Action::MediaMovie {
        media: "m1".into(),
        movie: "film".into(),
    };
    let actions = vec![link, delete(SyncKind::Movies, "film", true)];
    mirror.queue(lib(), actions).await.unwrap();
    setup.fake.clear_requests();
    // The link fails once: the deletion waits for it.
    setup.fake.action_errors.lock().unwrap().push_back(503);
    mirror.connect(server_api(setup.fake.clone()));
    sent(mirror).await;
    let paths: Vec<String> = (changes_sent(&setup.fake).into_iter())
        .map(|(_, path, _)| path)
        .collect();
    let medias = "/libraries/lib/medias";
    assert_eq!(paths, [medias, medias, "/libraries/lib/movies/film"]);
    setup.fake.edit("lib", |library| {
        let left: Vec<String> = library.medias.iter().map(item_id).collect();
        assert_eq!(left, ["e1", "e2", "b1"]);
    });
}

#[tokio::test]
async fn a_title_s_deletion_waiting_stays_over_the_sync_and_discards_to_the_latest() {
    for medias in [false, true] {
        let setup = setup(vec![titles_library()], |_| {}).await;
        let mirror = &setup.mirror;
        mirror.connect(server_api(setup.fake.clone()));
        synced(mirror, "lib", None).await;
        setup.fake.action_errors.lock().unwrap().extend([403; 1]);
        let action = delete(SyncKind::Series, "show", medias);
        mirror.queue(lib(), vec![action]).await.unwrap();
        until("it is refused", async || mirror.pending(None).failed == 1).await;

        // The server changes the show, one of its medias, and takes the other out.
        setup.fake.edit("lib", |library| {
            library.series[0]["year"] = json!(1990);
            library.series[0]["modified"] = json!(500);
            library.medias[0]["name"] = json!("new.jpg");
            library.medias[0]["modified"] = json!(500);
            library.medias[1]["relations"]["series"] = json!([{"id": "album"}]);
            library.medias[1]["modified"] = json!(501);
            library.episodes.push(to_value(Episode {
                serie: "show".into(),
                season: 1,
                number: 3,
                modified: 500,
                ..Default::default()
            }));
        });
        sync_again(mirror, "lib").await;
        assert!(mirror.serie(lib(), "show").await.unwrap().is_none());
        assert_eq!(mirror.count(lib(), SyncKind::Episodes).await.unwrap(), 0);
        assert_eq!(mirror.media(lib(), "e1").await.unwrap().is_none(), medias);
        assert!(
            mirror.media(lib(), "e2").await.unwrap().is_some(),
            "not the show's"
        );

        mirror.discard_failed(None).await.unwrap();
        let discarded = whole(mirror, false).await;
        let show = mirror.serie(lib(), "show").await.unwrap().unwrap();
        assert_eq!(show.item.year, Some(1990));
        // As a copy read afresh.
        let fresh = super::setup(Vec::new(), |_| {}).await;
        fresh.mirror.connect(server_api(setup.fake.clone()));
        synced(&fresh.mirror, "lib", None).await;
        assert_eq!(
            discarded,
            whole(&fresh.mirror, false).await,
            "medias: {medias}"
        );
    }
}

#[tokio::test]
async fn a_page_read_before_a_title_s_deletion_never_brings_it_back() {
    let setup = setup(vec![titles_library()], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    for path in ["series", "series/episodes", "medias"] {
        let before = synced_at(mirror, "lib");
        // Read again in full, as a repair does, and late.
        (mirror.inner.store)
            .set_sync_state(lib(), SyncState::default())
            .await
            .unwrap();
        let path = format!("/libraries/lib/{path}");
        *setup.fake.late.lock().unwrap() = Some(path.clone());
        let gate = setup.fake.gate.lock().await;
        setup.fake.clear_requests();
        mirror.sync_library("lib");
        until("the page is read", async || {
            setup.fake.requests().iter().any(|r| r.path == path)
        })
        .await;
        let action = delete(SyncKind::Series, "show", true);
        mirror.queue(lib(), vec![action]).await.unwrap();
        sent(mirror).await;
        drop(gate);
        *setup.fake.late.lock().unwrap() = None;
        synced(mirror, "lib", before).await;
        assert!(mirror.serie(lib(), "show").await.unwrap().is_none());
        assert_eq!(mirror.count(lib(), SyncKind::Episodes).await.unwrap(), 0);
        assert_eq!(mirror.count(lib(), SyncKind::Medias).await.unwrap(), 3);
        // The show again, with other dates.
        let whole = titles_library();
        setup.fake.edit("lib", |library| {
            let now = crate::client::now_ms() + 10;
            library.series = whole.series;
            library.series[0]["modified"] = json!(now);
            library.episodes = whole.episodes;
            library.medias = whole.medias;
            for item in library.episodes.iter_mut().chain(&mut library.medias) {
                item["modified"] = json!(now);
            }
            library.deleted.clear();
        });
        until("it is back", async || {
            sync_again(mirror, "lib").await;
            mirror.count(lib(), SyncKind::Medias).await.unwrap() == 5
                && mirror.count(lib(), SyncKind::Episodes).await.unwrap() == 2
        })
        .await;
    }
}

#[tokio::test]
async fn a_title_deleted_elsewhere_drops_its_deletion_and_its_edits() {
    let setup = setup(vec![titles_library()], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    // Refused: the show with its medias, an edit of an episode, one of the movie.
    setup.fake.action_errors.lock().unwrap().extend([403, 403]);
    let watched = Action::EpisodeWatched {
        serie: "album".into(),
        season: 1,
        number: 1,
        date: Some(5),
    };
    setup.fake.edit("lib", |library| {
        library.episodes.push(to_value(Episode {
            serie: "album".into(),
            season: 1,
            number: 1,
            modified: 20,
            ..Default::default()
        }));
    });
    sync_again(mirror, "lib").await;
    let actions = vec![delete(SyncKind::Series, "show", true), watched];
    mirror.queue(lib(), actions).await.unwrap();
    until("they are refused", async || {
        mirror.pending(None).failed == 2
    })
    .await;

    // Both shows deleted elsewhere, their medias kept: the event of one, the sync for
    // the other.
    let (show, album) = ("/libraries/lib/series/show", "/libraries/lib/series/album");
    for path in [show, album] {
        let request = Request::delete(path);
        setup.fake.edit("lib", |library| {
            let id = path.rsplit('/').next().unwrap();
            change(library, &request, &["series", id]).unwrap().unwrap();
        });
    }
    setup.fake.send_event(
        "series",
        "series",
        json!({"library": "lib", "series": [
            {"action": "deleted", "serie": serie("album", "Album", 10)}]}),
    );
    until("nothing waits any more", async || {
        mirror.pending(None).total() == 0
    })
    .await;
    assert_eq!(mirror.count(lib(), SyncKind::Episodes).await.unwrap(), 0);
    until("the medias the server kept are back", async || {
        mirror.count(lib(), SyncKind::Medias).await.unwrap() == 5
    })
    .await;
}

fn channel(tags: &[&str], modified: i64) -> Value {
    to_value(Channel {
        id: "one".into(),
        name: "One".into(),
        tags: Some(tags.iter().map(|t| (*t).into()).collect()),
        modified: Some(modified),
        variants: Some(Vec::new()),
        ..Default::default()
    })
}

#[tokio::test]
async fn a_channel_s_tags_survive_a_sync_and_live_events_until_sent() {
    let mut library = catalog_library("iptv");
    library.channels = vec![channel(&["animals"], 10)];
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let tags = async || -> Vec<String> {
        let channels = mirror.channels(lib()).await.unwrap();
        let mut tags = channels[0].tags.clone().unwrap_or_default();
        tags.sort();
        tags
    };
    let (add, remove) = (
        Action::ChannelAddTags {
            channel: "one".into(),
            tags: vec!["cats".into(), "animals".into()],
        },
        Action::ChannelRemoveTags {
            channel: "one".into(),
            tags: vec!["animals".into()],
        },
    );
    assert_eq!(add.describe(), "Add 2 tags to channel");
    setup.fake.action_errors.lock().unwrap().push_back(403);
    mirror.queue(lib(), vec![add, remove]).await.unwrap();
    assert_eq!(tags().await, ["cats"]);
    until("it is refused", async || mirror.pending(None).failed == 1).await;

    // Read again (each sync reads every channel), then told by an event.
    sync_again(mirror, "lib").await;
    assert_eq!(tags().await, ["cats"]);
    let mut live = channel(&["animals", "dogs"], 20);
    live["name"] = json!("Live");
    setup
        .fake
        .edit("lib", |library| library.channels = vec![live.clone()]);
    setup.fake.send_event(
        "channels",
        "channels",
        json!({"library": "lib", "channels": [{"action": "updated", "channel": live}]}),
    );
    until("the event is applied", async || {
        mirror.channels(lib()).await.unwrap()[0].name == "Live"
    })
    .await;
    assert_eq!(tags().await, ["cats", "dogs"]);

    // Discarded one by one: what the server last sent; or sent.
    let actions = mirror.actions(None);
    mirror.discard(actions[1].id).await.unwrap();
    assert_eq!(tags().await, ["animals", "cats", "dogs"]);
    mirror.retry_failed(None).await.unwrap();
    sent(mirror).await;
    assert_eq!(tags().await, ["animals", "cats", "dogs"]);
    let channels = mirror.channels(lib()).await.unwrap();
    assert!(channels[0].modified > Some(20), "read back from the server");
    sync_again(mirror, "lib").await;
    assert_eq!(tags().await, ["animals", "cats", "dogs"]);
}

#[tokio::test]
async fn an_encrypted_library_s_tags_and_titles_go_with_encrypted_names() {
    let text_key = redseat_crypto::derive_text_key("secret");
    let encrypt = |text: &str| redseat_crypto::encrypt_text(&text_key, text).unwrap();
    let decrypt = |text: &str| redseat_crypto::decrypt_text(&text_key, text).unwrap();
    let mut library = sample_library("lib");
    library.info["crypt"] = json!(true);
    library.tags = vec![tag("cats", None, 10)];
    library.tags[0]["name"] = json!(encrypt("Cats"));
    library.tags[0]["alt"] = json!([encrypt("Kitties"), encrypt("Felines")]);
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let edits = vec![
        tag_change(
            "cats",
            TagChange {
                name: Some("Kittens".into()),
                add_alts: Some(vec!["Felines".into(), "Moggies".into()]),
                remove_alts: Some(vec!["Kitties".into()]),
                ..Default::default()
            },
        ),
        serie_change(SerieChange {
            name: Some("The show".into()),
            alt: Some(vec!["Shows".into()]),
            ..Default::default()
        }),
        movie_change(MovieChange {
            name: Some("The film".into()),
            ..Default::default()
        }),
        Action::BookUpdate {
            book: "book".into(),
            data: Box::new(BookChange {
                overview: Some("A synopsis".into()),
                ..Default::default()
            }),
        },
    ];
    // Without the passphrase they wait; the copy has what was typed.
    mirror.queue(lib(), edits).await.unwrap();
    let cats = mirror.tag(lib(), "cats").await.unwrap().unwrap();
    assert_eq!(cats.name, "Kittens");
    assert_eq!(mirror.pending(None).pending, 4);
    mirror.set_passphrase(lib(), "secret").await.unwrap();
    // Sent again after an answer lost: nothing is added twice.
    setup.fake.action_errors.lock().unwrap().push_back(1);
    mirror.retry_failed(None).await.unwrap();
    sent(mirror).await;
    setup.fake.edit("lib", |library| {
        let cats: Tag = serde_json::from_value(library.tags[0].clone()).unwrap();
        assert_ne!(cats.name, "Kittens");
        assert_eq!(decrypt(&cats.name), "Kittens");
        let alts: Vec<String> = cats.alt.unwrap().iter().map(|a| decrypt(a)).collect();
        assert_eq!(alts, ["Felines", "Moggies"]);
        let show: Serie = serde_json::from_value(library.series[0].clone()).unwrap();
        assert_eq!(decrypt(&show.name), "The show");
        assert_eq!(decrypt(&show.alt.unwrap()[0]), "Shows");
        let film: Movie = serde_json::from_value(library.movies[0].clone()).unwrap();
        assert_eq!(decrypt(&film.name), "The film");
        let book: Book = serde_json::from_value(library.books[0].clone()).unwrap();
        assert_eq!(decrypt(&book.overview.unwrap()), "A synopsis");
    });
}

#[tokio::test]
async fn a_tag_s_move_the_discard_of_another_makes_impossible_is_left_out() {
    let mut library = sample_library("lib");
    library.tags = vec![tag("a", Some("c"), 10), tag("c", None, 11)];
    library.tags[0]["path"] = json!("/c/");
    library.tags[1]["path"] = json!("/");
    let setup = setup(vec![library], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();
    let before = whole(mirror, false).await;
    // `a` to the root, then `c` under it.
    mirror.queue(lib(), vec![move_tag("a", "")]).await.unwrap();
    mirror.queue(lib(), vec![move_tag("c", "a")]).await.unwrap();
    let ids: Vec<i64> = mirror.actions(None).iter().map(|a| a.id).collect();
    // Without the first, each would be under the other: the server refuses that.
    mirror.discard(ids[0]).await.unwrap();
    assert_eq!(whole(mirror, false).await, before);
    assert_eq!(mirror.pending(None).pending, 1);
    mirror.discard(ids[1]).await.unwrap();
    assert_eq!(whole(mirror, false).await, before);
}

#[tokio::test]
async fn actions_queued_together_replace_each_other_like_those_queued_before() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.disconnect();
    let before = whole(mirror, false).await;
    let rename = |name: &str| Action::MediaRename {
        media: "m1".into(),
        name: name.into(),
    };
    let name = async || mirror.media(lib(), "m1").await.unwrap().unwrap().item.name;
    mirror.queue(lib(), vec![rename("One")]).await.unwrap();
    let batch = vec![rename("Two"), rate_media("m1", 3), rename("Three")];
    mirror.queue(lib(), batch).await.unwrap();
    let kept: Vec<Action> = mirror.actions(None).into_iter().map(|a| a.action).collect();
    assert_eq!(kept, [rate_media("m1", 3), rename("Three")]);
    assert_eq!(name().await, "Three");
    // A deletion takes what came before it in the same call.
    let batch = vec![rename("Four"), Action::MediaDelete { media: "m1".into() }];
    mirror.queue(lib(), batch).await.unwrap();
    let kept = mirror.actions(None);
    assert_eq!(kept.len(), 1);
    assert!(mirror.media(lib(), "m1").await.unwrap().is_none());
    mirror.discard(kept[0].id).await.unwrap();
    assert_eq!(whole(mirror, false).await, before);
}
