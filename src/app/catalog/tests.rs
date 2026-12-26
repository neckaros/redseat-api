//! The catalog's rules, on items built here.

#![allow(deprecated)]

use std::collections::{HashMap, HashSet};

use super::{
    Catalog, CatalogSource, CombinedCatalog, Fact, HomeKind, Playable, ShelfKind, ShelfStyle,
    TitleKind, TitleSearch, TitleSort, WatchedFilter, movie_page, next_episode, show_page,
};
use crate::app::filter::{NamedRelation, Relation, Token};
use crate::mirror::{EpisodeSpan, FileLinks, ItemImage};
use crate::types::episode::Episode;
use crate::types::media::MediaItemReference;
use crate::types::movie::Movie;
use crate::types::person::{Person, PersonWithRoles};
use crate::types::serie::Serie;
use crate::types::tag::Tag;
use crate::types::{ItemWithRelations, Relations};

const NOW: i64 = 1_800_000_000_000;
const DAY: i64 = 24 * 3600 * 1000;

fn movie(id: &str, added: u64) -> Movie {
    Movie {
        id: id.into(),
        name: format!("Movie {id}"),
        added,
        modified: added,
        ..Default::default()
    }
}

fn with_tags<T>(item: T, tags: &[&str]) -> ItemWithRelations<T> {
    ItemWithRelations {
        item,
        relations: Some(Relations {
            tags: Some(
                (tags.iter())
                    .map(|id| MediaItemReference {
                        id: (*id).into(),
                        conf: None,
                        model: None,
                    })
                    .collect(),
            ),
            ..Default::default()
        }),
    }
}

fn plain<T>(item: T) -> ItemWithRelations<T> {
    ItemWithRelations {
        item,
        relations: None,
    }
}

fn tag(id: &str, name: &str) -> Tag {
    serde_json::from_value(serde_json::json!({"id": id, "name": name, "modified": 0, "added": 0, "generated": false, "path": format!("/{name}")}))
        .unwrap()
}

fn episode(serie: &str, season: u32, number: u32) -> Episode {
    Episode {
        serie: serie.into(),
        season,
        number,
        airdate: Some(NOW - 100 * DAY),
        duration: Some(50),
        ..Default::default()
    }
}

fn links(movies: &[&str], episodes: &[(&str, u32, u32, u32)]) -> FileLinks {
    let mut by_serie: HashMap<String, Vec<EpisodeSpan>> = HashMap::new();
    for (serie, season, first, last) in episodes {
        by_serie
            .entry((*serie).into())
            .or_default()
            .push(EpisodeSpan {
                season: *season,
                first: *first,
                last: *last,
            });
    }
    FileLinks {
        movies: movies
            .iter()
            .map(|m| (*m).to_owned())
            .collect::<HashSet<_>>(),
        episodes: by_serie,
        ..Default::default()
    }
}

/// The home of one library.
fn home_of(catalog: Catalog, kind: HomeKind) -> super::Home {
    let source = CatalogSource {
        server: "server".into(),
        library: "library".into(),
        catalog,
    };
    CombinedCatalog::new(vec![source]).home(kind)
}

fn shelf_ids(home: &super::Home, kind: ShelfKind) -> Vec<String> {
    (home.shelves.iter())
        .find(|shelf| shelf.kind == kind)
        .map(|shelf| {
            shelf
                .tiles
                .iter()
                .map(|t| t.title.id.as_str().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn continue_watching_keeps_movies_started_lately_and_not_done() {
    let mut started = movie("started", 1);
    started.duration = Some(100);
    started.progress = Some(30 * 60_000);
    started.progress_modified = Some((NOW - DAY) as u64);
    let mut stale = started.clone();
    stale.id = "stale".into();
    stale.progress_modified = Some((NOW - 20 * DAY) as u64);
    let mut watched = started.clone();
    watched.id = "watched".into();
    watched.watched = Some(NOW - DAY);
    let mut done = started.clone();
    done.id = "done".into();
    done.progress = Some(99 * 60_000);
    let mut later = started.clone();
    later.id = "later".into();
    later.progress_modified = Some(NOW as u64);
    let mut no_file = started.clone();
    no_file.id = "no-file".into();
    let movies = [started, stale, watched, done, later, no_file];
    let catalog = Catalog::movies(
        movies.into_iter().map(plain).collect(),
        &[],
        links(&["started", "stale", "watched", "done", "later"], &[]),
        NOW,
    );
    let home = home_of(catalog, HomeKind::Movies);
    assert_eq!(
        shelf_ids(&home, ShelfKind::ContinueWatching),
        ["later", "started", "no-file"],
        "with a file or not"
    );
    let available: Vec<bool> = (home.shelves[0].tiles.iter())
        .map(|t| t.available)
        .collect();
    assert_eq!(available, [true, true, false]);
    let shelf = &home.shelves[0];
    assert_eq!(shelf.style, ShelfStyle::Landscape);
    let tile = &shelf.tiles[1];
    assert_eq!(tile.subtitle, "1h 10m left");
    assert_eq!(tile.progress, Some(0.3));
    let play = tile.play.as_ref().unwrap();
    assert_eq!(
        (play.label.as_str(), play.start),
        ("Resume 30:00", 30 * 60_000)
    );
}

#[test]
fn the_movies_home_has_its_shelves_and_features_titles_with_a_backdrop() {
    let mut a = movie("a", 3);
    a.backgroundv = 1;
    a.imdb_rating = Some(8.1);
    a.overview = Some("A film.".into());
    let mut b = movie("b", 2);
    b.watched = Some(NOW - DAY);
    b.cardv = 2;
    b.imdb_rating = Some(9.0);
    let c = movie("c", 1);
    let tags = [tag("drama", "Drama"), tag("rare", "Rare")];
    let catalog = Catalog::movies(
        vec![
            with_tags(a, &["drama", "rare"]),
            with_tags(b, &["drama"]),
            with_tags(c, &["drama"]),
        ],
        &tags,
        links(&["a", "b", "c"], &[]),
        NOW,
    );
    let home = home_of(catalog, HomeKind::Movies);
    let kinds: Vec<&ShelfKind> = home.shelves.iter().map(|s| &s.kind).collect();
    assert_eq!(
        kinds,
        [
            &ShelfKind::RecentlyAdded,
            &ShelfKind::Unwatched,
            &ShelfKind::TopRated,
            &ShelfKind::GenreName("drama".into()),
        ],
        "no empty shelf, a genre needs three titles"
    );
    assert_eq!(shelf_ids(&home, ShelfKind::Unwatched), ["a", "c"]);
    assert_eq!(shelf_ids(&home, ShelfKind::TopRated), ["b", "a"]);
    let genre = home.shelves.last().unwrap();
    assert_eq!(genre.heading, "Drama");
    // Unwatched and recent in turn; c has no backdrop.
    let featured: Vec<&str> = home.featured.iter().map(|f| f.title.id.as_str()).collect();
    assert_eq!(featured, ["a", "b"]);
    assert_eq!(home.featured[0].meta, "Drama, Rare");
    assert_eq!(home.featured[0].imdb.as_deref(), Some("8.1"));
    assert_eq!(home.featured[0].play.as_ref().unwrap().label, "Play");
    // A summary: what to draw, and the version of its images.
    let title = &home.featured[0].title;
    assert_eq!(title.kind, TitleKind::Movie);
    assert_eq!(title.eyebrow(), "Movie");
    assert_eq!(
        title.image,
        ItemImage::Movie {
            id: "a".into(),
            version: "0.1.0".into()
        }
    );
    assert_eq!(home.featured[0].overview.as_deref(), Some("A film."));
}

#[test]
fn every_title_in_its_order_and_by_what_was_watched() {
    let mut old = movie("old", 1);
    old.name = "Zulu".into();
    old.year = Some(1990);
    let mut new = movie("new", 2);
    new.name = "alpha".into();
    new.year = Some(2020);
    new.watched = Some(NOW);
    let undated = movie("undated", 3);
    let catalog = Catalog::movies(
        vec![plain(old), plain(new), plain(undated)],
        &[],
        FileLinks::default(),
        NOW,
    );
    let ids = |sort, filter| -> Vec<String> {
        (catalog.titles(sort, filter).into_iter())
            .map(|t| t.title.id.as_str().to_owned())
            .collect()
    };
    assert_eq!(
        ids(TitleSort::Name, WatchedFilter::All),
        ["new", "undated", "old"]
    );
    assert_eq!(
        ids(TitleSort::Released, WatchedFilter::All),
        ["new", "old", "undated"]
    );
    assert_eq!(
        ids(TitleSort::Added, WatchedFilter::Unwatched),
        ["undated", "old"]
    );
    assert_eq!(ids(TitleSort::Name, WatchedFilter::Watched), ["new"]);
    let tile = &catalog.titles(TitleSort::Name, WatchedFilter::All)[0];
    assert!(tile.watched && !tile.available);
    assert_eq!(tile.subtitle, "2020");
}

/// A movie with genres and a cast.
fn with_cast(movie: Movie, tags: &[&str], cast: &[(&str, &str)]) -> ItemWithRelations<Movie> {
    let mut item = with_tags(movie, tags);
    if let Some(relations) = &mut item.relations {
        relations.people_details = Some(
            (cast.iter())
                .map(|(id, name)| PersonWithRoles {
                    person: Person {
                        id: (*id).into(),
                        name: (*name).into(),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .collect(),
        );
    }
    item
}

#[test]
fn a_title_is_found_by_its_original_and_other_names() {
    let find = |catalog: &Catalog, text: &str| -> usize {
        let search = TitleSearch {
            text: text.into(),
            ..Default::default()
        };
        (catalog.search(TitleSort::Name, WatchedFilter::All, &search)).len()
    };
    let show = Serie {
        id: "show".into(),
        name: "Money Heist".into(),
        original: Some("La casa de papel".into()),
        alt: Some(vec!["Haus des Geldes".into(), "Le Château".into()]),
        ..Default::default()
    };
    let shows = Catalog::shows(
        vec![plain(show)],
        Vec::new(),
        &[],
        FileLinks::default(),
        NOW,
    );
    for text in ["heist", "CASA", "geldes", "chateau", ""] {
        assert_eq!(find(&shows, text), 1, "{text}");
    }
    assert_eq!(find(&shows, "breaking"), 0);
    let mut film = movie("film", 1);
    film.original = Some("Le Fabuleux Destin".into());
    let movies = Catalog::movies(vec![plain(film)], &[], FileLinks::default(), NOW);
    assert_eq!(find(&movies, "destin"), 1);
}

#[test]
fn a_page_s_genres_have_their_ids() {
    let tags = [tag("d", "Drama"), tag("c", "Crime")];
    // One with no name in the library is left out of both.
    let page = movie_page(
        with_tags(movie("heat", 1), &["c", "gone", "d"]),
        &tags,
        Vec::new(),
        &[],
        NOW,
    );
    assert_eq!(page.genres, ["Crime", "Drama"]);
    assert_eq!(page.genre_ids, ["c", "d"]);
    let mut show = plain(Serie {
        id: "show".into(),
        name: "Show".into(),
        ..Default::default()
    });
    show.relations = with_tags(movie("x", 1), &["d"]).relations;
    let page = show_page(show, Vec::new(), &tags, FileLinks::default(), NOW);
    assert_eq!(
        (page.genres, page.genre_ids),
        (vec!["Drama".into()], vec!["d".into()])
    );
}

#[test]
fn a_search_finds_titles_by_name_genre_and_person() {
    let mut heat = movie("heat", 1);
    heat.name = "Heat".into();
    let mut amelie = movie("amelie", 2);
    amelie.name = "Le Fabuleux Destin d'Amélie Poulain".into();
    let mut ronin = movie("ronin", 3);
    ronin.name = "Ronin".into();
    let catalog = Catalog::movies(
        vec![
            with_cast(
                heat,
                &["crime"],
                &[("deniro", "Robert De Niro"), ("pacino", "Al Pacino")],
            ),
            with_cast(amelie, &["comedy"], &[("tautou", "Audrey Tautou")]),
            with_cast(ronin, &["crime"], &[("deniro", "Robert De Niro")]),
        ],
        &[
            tag("crime", "Crime"),
            tag("comedy", "Comedy"),
            tag("unused", "Crimea"),
        ],
        FileLinks::default(),
        NOW,
    );
    let ids = |search: &TitleSearch| -> Vec<String> {
        (catalog
            .search(TitleSort::Name, WatchedFilter::All, search)
            .into_iter())
        .map(|t| t.title.id.as_str().to_owned())
        .collect()
    };
    let named = |relation: Relation, name: &str| NamedRelation {
        relation,
        name: name.into(),
    };
    // A text without case or accents.
    let text = TitleSearch {
        text: " AMELIE ".into(),
        ..Default::default()
    };
    assert_eq!(ids(&text), ["amelie"]);
    // A genre and a person, both.
    let crime = named(Relation::Tag("crime".into()), "Crime");
    let pacino = named(Relation::Person("pacino".into()), "Al Pacino");
    let search = TitleSearch {
        relations: vec![crime.clone()],
        ..Default::default()
    };
    assert_eq!(ids(&search), ["heat", "ronin"]);
    let mut search = TitleSearch {
        relations: vec![crime.clone(), pacino.clone()],
        ..Default::default()
    };
    assert_eq!(ids(&search), ["heat"]);
    assert_eq!(
        search.tokens(),
        [
            (Token::Relation(crime.relation.clone()), "Crime".to_owned()),
            (
                Token::Relation(pacino.relation.clone()),
                "Al Pacino".to_owned()
            ),
        ]
    );
    search.remove(&Token::Relation(pacino.relation.clone()));
    assert_eq!(search.relations, std::slice::from_ref(&crime));
    assert!(TitleSearch::default().is_empty());

    // Suggestions: the people, then the genres the titles have (not "Crimea"), the
    // ones picked left out.
    let names =
        |found: Vec<NamedRelation>| -> Vec<String> { found.into_iter().map(|n| n.name).collect() };
    assert_eq!(names(catalog.suggestions("cri", &[], 5)), ["Crime"]);
    assert_eq!(
        names(catalog.suggestions("ro", &[], 5)),
        ["Robert De Niro"],
        "titles are searched as text, not suggested"
    );
    assert_eq!(names(catalog.suggestions("au", &[], 5)), ["Audrey Tautou"]);
    assert!(catalog.suggestions("crime", &[crime], 5).is_empty());
    assert_eq!(
        catalog.person("pacino").map(|p| p.name.as_str()),
        Some("Al Pacino")
    );
}

#[test]
fn the_next_episode_follows_the_last_watched_or_the_one_started() {
    let watched = |mut e: Episode, at: i64| {
        e.watched = Some(at);
        e
    };
    let e = |s, n| episode("show", s, n);
    let pick = |episodes: &[Episode]| {
        let refs: Vec<&Episode> = episodes.iter().collect();
        next_episode(&refs).map(|e| (e.season, e.number))
    };
    // Nothing watched: the first.
    assert_eq!(pick(&[e(1, 1), e(1, 2)]), Some((1, 1)));
    // After the last watched, even with an earlier one left.
    assert_eq!(
        pick(&[e(1, 1), watched(e(1, 2), 5), e(1, 3), e(2, 1)]),
        Some((1, 3))
    );
    // The last watched is the latest date, not the latest episode.
    assert_eq!(
        pick(&[watched(e(1, 1), 9), watched(e(1, 2), 5), e(1, 3)]),
        Some((1, 3))
    );
    // One started wins.
    let mut started = e(2, 1);
    started.progress = Some(60_000);
    assert_eq!(pick(&[watched(e(1, 1), 5), e(1, 2), started]), Some((2, 1)));
    // Finished: none.
    assert_eq!(pick(&[watched(e(1, 1), 5), watched(e(1, 2), 6)]), None);
}

#[test]
fn up_next_shows_the_next_aired_episode_of_shows_started() {
    let serie = |id: &str| Serie {
        id: id.into(),
        name: format!("Show {id}"),
        ..Default::default()
    };
    let mut watched = episode("started", 1, 1);
    watched.watched = Some(NOW - 3 * DAY);
    let mut resumed = episode("resumed", 1, 2);
    resumed.progress = Some(20 * 60_000);
    resumed.progress_modified = Some((NOW - DAY) as u64);
    let mut unaired = episode("waiting", 1, 2);
    unaired.airdate = Some(NOW + DAY);
    let mut waited = episode("waiting", 1, 1);
    waited.watched = Some(NOW);
    let mut no_file = episode("no-file", 1, 1);
    no_file.watched = Some(NOW - 2 * DAY);
    // Seen long ago, but an episode after its next one just aired.
    let mut returning = episode("returning", 1, 1);
    returning.watched = Some(NOW - 90 * DAY);
    let mut just_aired = episode("returning", 1, 3);
    just_aired.airdate = Some(NOW - DAY / 2);
    let episodes = vec![
        watched,
        episode("started", 1, 2),
        episode("resumed", 1, 1),
        resumed,
        waited,
        unaired,
        no_file,
        episode("no-file", 1, 2),
        returning,
        episode("returning", 1, 2),
        just_aired,
        episode("untouched", 1, 1),
    ];
    let catalog = Catalog::shows(
        [
            "started",
            "resumed",
            "waiting",
            "no-file",
            "returning",
            "untouched",
        ]
        .into_iter()
        .map(|id| plain(serie(id)))
        .collect(),
        episodes,
        &[],
        links(
            &[],
            &[
                ("started", 1, 1, 2),
                ("resumed", 1, 2, 2),
                ("waiting", 1, 1, 2),
                ("untouched", 1, 1, 1),
            ],
        ),
        NOW,
    );
    let home = home_of(catalog, HomeKind::Shows);
    assert_eq!(
        shelf_ids(&home, ShelfKind::UpNext),
        ["returning", "resumed", "no-file", "started"]
    );
    let tiles = &home.shelves[0].tiles;
    assert!(!tiles[2].available && tiles[2].play.is_some(), "no file");
    let tiles = [&tiles[1], &tiles[3]];
    assert!(tiles[0].available && tiles[1].available);
    assert_eq!(tiles[0].title.kind, TitleKind::Show);
    let episode = tiles[0].episode.as_ref().expect("its episode");
    assert_eq!(
        (episode.season, episode.number, episode.watched),
        (1, 2, false)
    );
    assert_eq!(episode.id(), "resumedx1x2");
    assert!(matches!(&episode.image, ItemImage::Episode { serie, .. } if serie == "resumed"));
    assert_eq!(tiles[0].subtitle, "S1, E2 · 30 min left");
    assert_eq!(tiles[1].subtitle, "S1, E2 · Next episode");
    let play = tiles[0].play.as_ref().unwrap();
    assert_eq!(play.label, "Resume S1, E2");
    assert_eq!(
        play.target,
        Playable::Episode {
            serie: "resumed".into(),
            season: 1,
            number: 2
        }
    );
}

#[test]
fn a_show_page_groups_its_seasons_specials_last() {
    let serie = Serie {
        id: "show".into(),
        name: "Show".into(),
        year: Some(2008),
        ..Default::default()
    };
    let mut first = episode("show", 1, 1);
    first.name = Some("Pilot".into());
    first.watched = Some(NOW - DAY);
    first.imdb_rating = Some(8.26);
    first.overview = Some("It begins.".into());
    first.duration = Some(45);
    let mut upcoming = episode("show", 2, 2);
    upcoming.airdate = Some(NOW + DAY);
    let episodes = vec![
        upcoming,
        episode("show", 0, 1),
        episode("show", 2, 1),
        first,
        episode("show", 1, 2),
    ];
    let page = show_page(
        plain(serie),
        episodes,
        &[],
        links(&[], &[("show", 1, 1, 2)]),
        NOW,
    );
    let seasons: Vec<(&str, usize)> = (page.seasons.iter())
        .map(|s| (s.name.as_str(), s.episodes.len()))
        .collect();
    assert_eq!(seasons, [("Season 1", 2), ("Season 2", 2), ("Specials", 1)]);
    assert_eq!(page.meta, "2008 · 2 seasons");
    assert_eq!(page.current_season, Some(1));
    assert_eq!(page.play.as_ref().unwrap().label, "Play S1, E2");
    let season = &page.seasons[0];
    assert_eq!(season.episodes[0].name, "1. Pilot");
    assert_eq!(season.episodes[0].imdb.as_deref(), Some("8.3"));
    assert_eq!(season.episodes[1].imdb, None, "no rating");
    assert_eq!(season.episodes[0].overview.as_deref(), Some("It begins."));
    assert_eq!(
        season.episodes[0].runtime,
        Some(45),
        "in minutes, with a file"
    );
    assert_eq!(season.episodes[1].runtime, Some(50));
    assert_eq!(season.episodes[0].episode.id(), "showx1x1");
    assert_eq!(
        (page.title.id.as_str(), page.title.name.as_str()),
        ("show", "Show")
    );
    assert!(season.episodes[0].watched && !season.episodes[0].next);
    assert!(season.episodes[1].next && season.episodes[1].available);
    let later = &page.seasons[1].episodes;
    assert!(!later[0].available && later[0].play.is_none());
    assert!(later[1].upcoming);
    assert_eq!(later[1].name, "2. Episode 2");

    // No file: its runtime still shows; 0 is unknown.
    let mut no_file = episode("show", 1, 1);
    no_file.duration = Some(52);
    let mut zero = episode("show", 1, 2);
    zero.duration = Some(0);
    let serie = Serie {
        id: "show".into(),
        ..Default::default()
    };
    let page = show_page(
        plain(serie),
        vec![no_file, zero],
        &[],
        FileLinks::default(),
        NOW,
    );
    let rows = &page.seasons[0].episodes;
    assert!(!rows[0].available);
    assert_eq!(rows[0].runtime, Some(52));
    assert_eq!(rows[1].runtime, None);
}

#[test]
fn a_movie_page_resumes_or_starts_over() {
    let mut film = movie("film", 1);
    film.duration = Some(125);
    film.year = Some(2019);
    film.progress = Some(5 * 60_000);
    film.original = Some("Le Film".into());
    film.imdb_rating = Some(7.84);
    film.imdb_votes = Some(12_345);
    film.overview = Some("  ".into());
    film.lang = Some("fr".into());
    let page = movie_page(plain(film.clone()), &[], Vec::new(), &[], NOW);
    assert_eq!(page.lang.as_deref(), Some("fr"), "its original language");
    assert!(page.play.is_none(), "no file, nothing to play");
    assert_eq!(
        (page.title.id.as_str(), page.title.year),
        ("film", Some(2019))
    );
    assert_eq!(page.overview, None, "a blank overview");
    assert_eq!(page.meta, "2019 · 2h 5m");
    assert_eq!(page.imdb.as_deref(), Some("7.8"));
    assert_eq!(page.left.as_deref(), Some("2h left"));
    assert_eq!(page.runtime, Some(125), "in minutes, with no file");
    let fact = |label: &str, value: &str| Fact {
        label: label.to_owned(),
        value: value.to_owned(),
    };
    assert!(page.facts.contains(&fact("IMDb", "7.8 (12,345 votes)")));
    assert!(page.facts.contains(&fact("Original title", "Le Film")));

    let file: crate::library::MediaItem = serde_json::from_value(serde_json::json!({
        "id": "m1", "name": "film.mkv", "type": "video", "mimetype": "video/x-matroska",
        "size": 2_147_483_648u64, "height": 2160, "duration": 7500
    }))
    .unwrap();
    let page = movie_page(plain(film), &[], vec![file], &[], NOW);
    let play = page.play.unwrap();
    assert_eq!(
        (play.label.as_str(), play.start),
        ("Resume 5:00", 5 * 60_000)
    );
    let over = page.start_over.unwrap();
    assert_eq!((over.label.as_str(), over.start), ("Start Over", 0));
    assert_eq!(page.files[0].details, "2160p · 2 GB · 2:05:00");
    assert_eq!(page.files[0].id, "m1");
}

#[test]
fn a_title_page_gives_its_cast_by_rank_with_their_roles() {
    use crate::types::person::PersonType;
    let credit = |id: &str, rank: Option<u32>, roles: Vec<PersonType>, characters: &[&str]| {
        PersonWithRoles {
            person: Person {
                id: id.into(),
                name: id.into(),
                ..Default::default()
            },
            roles: Some(roles),
            characters: Some(characters.iter().map(|c| (*c).to_owned()).collect()),
            rank,
            ..Default::default()
        }
    };
    let mut film = with_tags(movie("film", 1), &[]);
    if let Some(relations) = &mut film.relations {
        relations.people_details = Some(vec![
            credit("crew", None, vec![PersonType::Director], &[]),
            credit("second", Some(2), vec![PersonType::Actor], &["Marla"]),
            credit("lead", Some(1), vec![PersonType::Actor], &["Tyler"]),
        ]);
    }
    // Tagged on its files: one credited already, two others.
    let tagged = |id: &str, name: &str| Person {
        id: id.into(),
        name: name.into(),
        ..Default::default()
    };
    let tagged = [
        tagged("zoe", "zoe"),
        tagged("lead", "lead"),
        tagged("amy", "Amy"),
    ];
    let page = movie_page(film, &[], Vec::new(), &tagged, NOW);
    let cast: Vec<(&str, Option<&str>)> = (page.cast.iter())
        .map(|member| (member.id.as_str(), member.role.as_deref()))
        .collect();
    assert_eq!(
        cast,
        [
            ("lead", Some("Actor · as Tyler")),
            ("second", Some("Actor · as Marla")),
            ("crew", Some("Director")),
            ("amy", None),
            ("zoe", None),
        ]
    );

    let mut serie = with_tags(Serie::default(), &[]);
    if let Some(relations) = &mut serie.relations {
        relations.people_details = Some(vec![credit("host", None, Vec::new(), &[])]);
    }
    let page = show_page(serie, Vec::new(), &[], FileLinks::default(), NOW);
    assert_eq!(page.cast.len(), 1);
    assert_eq!(page.cast[0].role, None, "named without a role");
}

/// The TV app's `formatPosition` and `formatTimeLeft` cases.
#[test]
fn play_says_where_it_resumes_and_cards_what_is_left() {
    assert_eq!(super::resume_label(0), "Play");
    assert_eq!(super::resume_label(12_000), "Resume 0:12");
    assert_eq!(super::resume_label(3_725_000), "Resume 1:02:05");
    let left = |progress, duration| super::minutes_left(Some(progress), duration);
    assert_eq!(left(28 * 60_000, Some(40)).as_deref(), Some("12 min left"));
    assert_eq!(left(10 * 60_000, Some(130)).as_deref(), Some("2h left"));
    assert_eq!(left(15 * 60_000, Some(85)).as_deref(), Some("1h 10m left"));
    assert_eq!(left(60_000, None), None, "length unknown");
}
