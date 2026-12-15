//! The homes and grids read with small queries equal those of whole catalogs, on
//! copies written here: a few titles at the rules' edges and generated libraries.

#![allow(deprecated)]

use std::sync::Arc;

use serde_json::{Value, json};

use super::{CombinedHome, LibrarySource};
use crate::app::ServerCopy;
use crate::app::catalog::{
    CatalogSource, CombinedCatalog, Home, HomeKind, RELEASE_WINDOW, RESUME_WINDOW, TitleKind,
    TitleSort, WatchedFilter,
};
use crate::mirror::tests::TempDir;
use crate::mirror::{Changes, Mirror, MirrorOptions, MirrorStore, SqliteStore};
use crate::types::ItemWithRelations;
use crate::types::episode::Episode;
use crate::types::library::ServerLibraryForRead;
use crate::types::movie::Movie;
use crate::types::serie::Serie;

pub(crate) const NOW: i64 = 1_800_000_000_000;
const DAY: i64 = 24 * 3600 * 1000;

const SORTS: [TitleSort; 4] = [
    TitleSort::Name,
    TitleSort::Added,
    TitleSort::Released,
    TitleSort::Rating,
];
const FILTERS: [WatchedFilter; 3] = [
    WatchedFilter::All,
    WatchedFilter::Unwatched,
    WatchedFilter::Watched,
];

/// A small deterministic generator.
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1))
    }

    fn next(&mut self) -> u64 {
        self.0 = (self.0)
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

/// Names that tie without case or accents, and some that differ.
const NAMES: [&str; 16] = [
    "Alpha", "alpha", "ALPHA", "Élan", "elan", "Elan", "Zeta", "zèta", "Beta", "beta 2", "The End",
    "  spaced", "Ωmega", "omega", "Ärger", "arger",
];

/// Genres: two spellings of one, an unnamed one, and one not in the tag list.
pub(crate) fn tags() -> Vec<Value> {
    let tag = |id: &str, name: &str| {
        json!({"id": id, "name": name, "modified": 0, "added": 0, "generated": false,
            "path": format!("/{id}")})
    };
    vec![
        tag("drama", "Drama"),
        tag("drama-2", "drama"),
        tag("comedy", "Comedy"),
        tag("action", "Action"),
        tag("scifi", "Sci-Fi"),
        tag("blank", "  "),
        tag("horror", "Horror"),
    ]
}

const TAG_IDS: [&str; 8] = [
    "drama", "drama-2", "comedy", "action", "scifi", "blank", "horror", "unknown",
];

fn relations(rng: &mut Rng) -> Value {
    let count = rng.below(4);
    let tags: Vec<Value> = (0..count)
        .map(|_| json!({"id": rng.pick(&TAG_IDS)}))
        .collect();
    json!({"tags": tags})
}

fn name(rng: &mut Rng) -> String {
    let base = *rng.pick(&NAMES);
    if rng.one_in(3) {
        base.to_owned()
    } else {
        format!("{base} {}", rng.below(40))
    }
}

/// Something at a rule's edge now and then, else anything in a range.
fn when(rng: &mut Rng, edges: &[i64], from: i64, to: i64) -> i64 {
    if rng.one_in(6) {
        *rng.pick(edges)
    } else {
        from + rng.below((to - from).max(1) as u64) as i64
    }
}

fn movie(rng: &mut Rng, id: String) -> ItemWithRelations<Movie> {
    let added = (NOW - rng.below(60) as i64 * DAY) as u64;
    let duration = match rng.below(5) {
        0 => None,
        1 => Some(0),
        _ => Some(60 + rng.below(120) as u32),
    };
    let progress = (!rng.one_in(3)).then(|| {
        let length = u64::from(duration.unwrap_or(100)) * 60_000;
        let share = *rng.pick(&[0.1, 0.5, 0.949, 0.95, 0.9505, 0.951, 0.99, 1.2]);
        (length as f64 * share) as u64
    });
    let progress = progress
        .filter(|_| !rng.one_in(4))
        .or(rng.one_in(5).then_some(0));
    let resume_edge = NOW - RESUME_WINDOW;
    let release_edges = [
        NOW,
        NOW + 1,
        NOW - 1,
        NOW - RELEASE_WINDOW,
        NOW - RELEASE_WINDOW - 1,
    ];
    let movie = Movie {
        id,
        name: name(rng),
        year: (!rng.one_in(5)).then(|| 1990 + rng.below(4) as u16),
        airdate: (!rng.one_in(4)).then(|| NOW - rng.below(30) as i64 * 365 * DAY),
        digitalairdate: (!rng.one_in(2))
            .then(|| when(rng, &release_edges, NOW - 60 * DAY, NOW + 60 * DAY)),
        duration,
        imdb_rating: match rng.below(8) {
            0 | 1 => None,
            2 => Some(7.25),
            3 => Some(7.249),
            4 => Some(0.),
            _ => Some(rng.below(100) as f32 / 10.),
        },
        modified: added + rng.below(3),
        added,
        watched: match rng.below(6) {
            0 => Some(0),
            1 | 2 => Some(NOW - rng.below(100) as i64 * DAY),
            _ => None,
        },
        progress,
        progress_modified: (!rng.one_in(4)).then(|| {
            when(
                rng,
                &[resume_edge, resume_edge - 1, NOW],
                NOW - 30 * DAY,
                NOW + DAY,
            ) as u64
        }),
        posterv: rng.below(2),
        backgroundv: rng.below(2),
        cardv: u64::from(rng.one_in(4)),
        overview: rng.one_in(2).then(|| "An overview".to_owned()),
        ..Default::default()
    };
    ItemWithRelations {
        item: movie,
        relations: serde_json::from_value(relations(rng)).ok(),
    }
}

fn serie(rng: &mut Rng, id: String) -> ItemWithRelations<Serie> {
    let added = (NOW - rng.below(60) as i64 * DAY) as u64;
    let serie = Serie {
        id,
        name: name(rng),
        year: (!rng.one_in(5)).then(|| 1990 + rng.below(4) as u16),
        imdb_rating: match rng.below(6) {
            0 | 1 => None,
            2 => Some(8.5),
            _ => Some(rng.below(100) as f32 / 10.),
        },
        modified: added + rng.below(3),
        added,
        posterv: rng.below(2),
        backgroundv: rng.below(2),
        cardv: u64::from(rng.one_in(4)),
        overview: rng.one_in(2).then(|| "A show".to_owned()),
        ..Default::default()
    };
    ItemWithRelations {
        item: serie,
        relations: serde_json::from_value(relations(rng)).ok(),
    }
}

/// A show's episodes: some seasons, the first ones watched when started, some
/// resumed, some not aired or with no air date.
fn episodes(rng: &mut Rng, serie: &str, size: (u64, u64), out: &mut Vec<Episode>) {
    let (seasons, numbers) = size;
    let seasons = rng.below(seasons);
    let started = rng.one_in(2);
    let mut watched_until = rng.below(12);
    for season in 0..=seasons {
        for number in 1..=(1 + rng.below(numbers)) as u32 {
            let airdate = match rng.below(12) {
                0 => None,
                1 => Some(NOW),
                2 | 3 => Some(NOW + rng.below(60) as i64 * DAY + 1),
                // Several episodes airing together.
                4 => Some(NOW + 7 * DAY),
                _ => Some(NOW - rng.below(400) as i64 * DAY),
            };
            let watched = if started && season > 0 && watched_until > 0 {
                watched_until -= 1;
                Some(NOW - rng.below(50) as i64 * DAY)
            } else if rng.one_in(10) {
                Some(*rng.pick(&[0, NOW - DAY]))
            } else {
                None
            };
            out.push(Episode {
                serie: serie.to_owned(),
                season: season as u32,
                number,
                name: match rng.below(4) {
                    0 => None,
                    1 => Some("  ".to_owned()),
                    _ => Some(format!("Episode {number}")),
                },
                airdate,
                duration: (!rng.one_in(4)).then(|| 20 + rng.below(40)),
                imdb_rating: rng.one_in(3).then(|| rng.below(100) as f32 / 10.),
                watched,
                progress: rng.one_in(8).then(|| rng.below(30) * 60_000),
                progress_modified: rng
                    .one_in(6)
                    .then(|| (NOW - rng.below(40) as i64 * DAY) as u64),
                modified: 1 + rng.below(10),
                ..Default::default()
            });
        }
    }
}

fn media(id: &str, video: bool, relations: Value) -> Value {
    let (kind, mimetype) = if video {
        ("video", "video/mp4")
    } else {
        ("photo", "image/jpeg")
    };
    json!({"id": id, "name": format!("{id}.bin"), "type": kind, "mimetype": mimetype,
        "added": 1, "created": 1, "modified": 1, "relations": relations})
}

/// A generated movies library: `count` movies, most with a file.
pub(crate) fn movies_library(seed: u64, count: usize) -> Changes {
    let mut rng = Rng::new(seed);
    let mut changes = Changes::default();
    let mut medias = Vec::new();
    for index in 0..count {
        let id = format!("movie-{index}");
        if rng.below(3) > 0 {
            let video = !rng.one_in(10);
            medias.push(media(
                &format!("file-{index}"),
                video,
                json!({"movies": [id]}),
            ));
        }
        changes.movies.push(movie(&mut rng, id));
    }
    changes.medias = (medias.into_iter())
        .filter_map(|m| serde_json::from_value(m).ok())
        .collect();
    changes.tags = tags()
        .into_iter()
        .filter_map(|t| serde_json::from_value(t).ok())
        .collect();
    changes
}

/// A generated shows library: `count` shows, their episodes, files of some of them
/// (some spanning several episodes), and an episode of no show.
pub(crate) fn shows_library(seed: u64, count: usize) -> Changes {
    shows_library_sized(seed, count, (4, 8))
}

/// [`shows_library`] with up to `size.0` seasons of up to `size.1` episodes a show.
pub(crate) fn shows_library_sized(seed: u64, count: usize, size: (u64, u64)) -> Changes {
    let mut rng = Rng::new(seed);
    let mut changes = Changes::default();
    let mut medias = Vec::new();
    for index in 0..count {
        let id = format!("show-{index}");
        let first = changes.episodes.len();
        episodes(&mut rng, &id, size, &mut changes.episodes);
        for (n, episode) in changes.episodes[first..].iter().enumerate() {
            if rng.below(3) == 0 {
                continue;
            }
            let mut link = json!({"id": id, "season": episode.season, "episode": episode.number});
            match rng.below(10) {
                0 => link["episodeTo"] = json!(episode.number + 2),
                1 => link["episodeTo"] = json!(episode.number.saturating_sub(1)),
                2 => {
                    link = json!({"id": id});
                }
                _ => {}
            }
            let video = !rng.one_in(12);
            let media_id = format!("file-{index}-{n}");
            medias.push(media(&media_id, video, json!({"series": [link]})));
        }
        changes.series.push(serie(&mut rng, id));
    }
    // An episode of no show.
    changes.episodes.push(Episode {
        serie: "gone".to_owned(),
        season: 1,
        number: 1,
        airdate: Some(NOW - DAY),
        watched: Some(NOW - DAY),
        ..Default::default()
    });
    changes.medias = (medias.into_iter())
        .filter_map(|m| serde_json::from_value(m).ok())
        .collect();
    changes.tags = tags()
        .into_iter()
        .filter_map(|t| serde_json::from_value(t).ok())
        .collect();
    changes
}

/// A library of a server, of `kind` ("movies" or "shows").
pub(crate) fn library(id: &str, kind: &str, crypt: bool) -> ServerLibraryForRead {
    serde_json::from_value(
        json!({"id": id, "name": format!("Library {id}"), "type": kind,
        "crypt": crypt, "roles": ["admin"], "passwordProtected": false}),
    )
    .expect("a library")
}

/// A copy holding `libraries`, offline.
pub(crate) async fn copy_of(
    dir: &TempDir,
    name: &str,
    libraries: Vec<(ServerLibraryForRead, Changes)>,
) -> ServerCopy {
    let path = dir.0.join(format!("{name}.db"));
    let store = SqliteStore::open(&path).expect("the store");
    let infos = libraries.iter().map(|(info, _)| info.clone()).collect();
    store.set_libraries(infos).await.expect("the libraries");
    for (info, changes) in libraries {
        store.apply(&info.id, 1, changes).await.expect("the items");
    }
    let mirror = Mirror::with_store(Arc::new(store), MirrorOptions::new(path))
        .await
        .expect("the mirror");
    let runtime = Arc::new(tokio::runtime::Handle::current());
    ServerCopy::with_mirror(mirror, runtime, |_: &_| {})
}

/// Both homes, shelf by shelf (a readable failure), then whole.
fn same_home(old: &Home, new: &Home, what: &str) {
    assert_eq!(old.featured, new.featured, "{what}: featured");
    let kinds = |home: &Home| {
        home.shelves
            .iter()
            .map(|s| s.kind.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(kinds(old), kinds(new), "{what}: shelves");
    for (old, new) in old.shelves.iter().zip(&new.shelves) {
        let ids = |shelf: &crate::app::catalog::Shelf| {
            (shelf.tiles.iter())
                .map(|t| format!("{} {}", t.title.id, t.subtitle))
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(old), ids(new), "{what}: {:?}", old.kind);
        assert_eq!(old, new, "{what}: {:?}", old.kind);
    }
    assert_eq!(old, new, "{what}");
}

/// A library's home and every grid, read whole and with queries.
pub(crate) async fn check_library(copy: &ServerCopy, library: &str, what: &str) {
    check_library_at(copy, library, what, NOW).await;
}

/// [`check_library`], the rules applied at `now`.
pub(crate) async fn check_library_at(copy: &ServerCopy, library: &str, what: &str, now: i64) {
    let catalog = (copy.catalog(library).await)
        .expect("the catalog")
        .expect("a catalog")
        .with_now(now);
    assert!(
        copy.mirror()
            .has_title_queries(library)
            .await
            .expect("asked"),
        "{what}: read with queries"
    );
    let new = copy
        .home_at(library, now)
        .await
        .expect("the home")
        .expect("a home");
    if std::env::var_os("SHOW_HOMES").is_some() {
        let shelves: Vec<String> = (new.shelves.iter())
            .map(|s| format!("{:?}={}", s.kind, s.tiles.len()))
            .collect();
        eprintln!(
            "{what}: {} featured, {}",
            new.featured.len(),
            shelves.join(" ")
        );
    }
    same_home(&catalog.home(), &new, what);
    for order in SORTS {
        for filter in FILTERS {
            let old = catalog.titles(order, filter);
            let page = (copy.titles_page_at(library, order, filter, 0, u64::MAX, now))
                .await
                .expect("the grid")
                .expect("a grid");
            assert_eq!(page.total, old.len() as u64, "{what}: {order:?} {filter:?}");
            assert_eq!(page.tiles, old, "{what}: {order:?} {filter:?}");
            let middle = (copy.titles_page_at(library, order, filter, 3, 7, now))
                .await
                .expect("the page")
                .expect("a page");
            let expected: Vec<_> = old.iter().skip(3).take(7).cloned().collect();
            assert_eq!(
                middle.tiles, expected,
                "{what}: page of {order:?} {filter:?}"
            );
        }
    }
}

/// Every combined home and grid of `sources`, read whole and with queries.
pub(crate) async fn check_combined(sources: &[LibrarySource], what: &str) {
    check_combined_at(sources, what, NOW).await;
}

/// [`check_combined`], the rules applied at `now`.
pub(crate) async fn check_combined_at(sources: &[LibrarySource], what: &str, now: i64) {
    let mut catalogs = Vec::new();
    for source in sources {
        if let Some(catalog) = source
            .copy
            .catalog(&source.library)
            .await
            .expect("a catalog")
        {
            catalogs.push(CatalogSource {
                server: source.server.clone(),
                library: source.library.clone(),
                catalog: catalog.with_now(now),
            });
        }
    }
    let old = CombinedCatalog::new(catalogs).with_utc_offset(3600);
    let new = CombinedHome::new(sources.to_vec())
        .with_now(now)
        .with_utc_offset(3600);
    for kind in HomeKind::ALL {
        let home = new.home(kind).await.expect("the home");
        if std::env::var_os("SHOW_HOMES").is_some() {
            let shelves: Vec<String> = (home.shelves.iter())
                .map(|s| format!("{:?}={}", s.kind, s.tiles.len()))
                .collect();
            eprintln!(
                "{what} {kind:?}: {} featured, {}",
                home.featured.len(),
                shelves.join(" ")
            );
        }
        same_home(&old.home(kind), &home, &format!("{what}: {kind:?}"));
    }
    for kind in [TitleKind::Movie, TitleKind::Show] {
        for order in SORTS {
            for filter in FILTERS {
                let tiles = new.titles(kind, order, filter).await.expect("the grid");
                let expected = old.titles(kind, order, filter);
                assert_eq!(tiles, expected, "{what}: {kind:?} {order:?} {filter:?}");
                let page = (new.titles_page(kind, order, filter, 5, 4))
                    .await
                    .expect("a page");
                assert_eq!(page.total, expected.len() as u64);
                let expected: Vec<_> = expected.into_iter().skip(5).take(4).collect();
                assert_eq!(page.tiles, expected, "{what}: page of {kind:?} {order:?}");
            }
        }
    }
}

fn source(server: &str, library: &str, copy: &ServerCopy) -> LibrarySource {
    LibrarySource {
        server: server.to_owned(),
        library: library.to_owned(),
        copy: copy.clone(),
    }
}

#[tokio::test]
async fn generated_libraries_have_the_homes_and_grids_of_whole_catalogs() {
    for seed in 1..=4 {
        let dir = TempDir::new();
        let copy = copy_of(
            &dir,
            "server",
            vec![
                (
                    library("movies", "movies", false),
                    movies_library(seed, 240),
                ),
                (library("shows", "shows", false), shows_library(seed, 50)),
            ],
        )
        .await;
        check_library(&copy, "movies", &format!("movies {seed}")).await;
        check_library(&copy, "shows", &format!("shows {seed}")).await;
        let sources = [source("s", "movies", &copy), source("s", "shows", &copy)];
        check_combined(&sources, &format!("combined {seed}")).await;
    }
}

#[tokio::test]
async fn several_servers_with_the_same_titles_have_the_combined_home_of_whole_catalogs() {
    let dir = TempDir::new();
    let first = copy_of(
        &dir,
        "first",
        vec![
            (library("movies", "movies", false), movies_library(7, 150)),
            (library("shows", "shows", false), shows_library(7, 30)),
            (library("films", "movies", false), movies_library(8, 90)),
        ],
    )
    .await;
    // The same libraries on another server (a copy of the first), and one more.
    let second = copy_of(
        &dir,
        "second",
        vec![
            (library("movies", "movies", false), movies_library(7, 150)),
            (library("shows", "shows", false), shows_library(9, 30)),
            (library("photos", "photos", false), Changes::default()),
        ],
    )
    .await;
    let sources = [
        source("a", "movies", &first),
        source("a", "shows", &first),
        source("b", "movies", &second),
        source("a", "films", &first),
        source("b", "shows", &second),
        source("b", "photos", &second),
    ];
    check_combined(&sources, "servers").await;
    // One kind only, or nothing.
    check_combined(&sources[..1], "movies only").await;
    check_combined(&sources[1..2], "shows only").await;
    check_combined(&[], "nothing").await;
}

/// Names encrypted with the library's text key, as the server keeps them.
fn encrypt(changes: &mut Changes, passphrase: &str) {
    let key = redseat_crypto::derive_text_key(passphrase);
    let seal = |text: &mut String| {
        if let Ok(sealed) = redseat_crypto::encrypt_text(&key, text) {
            *text = sealed;
        }
    };
    changes
        .movies
        .iter_mut()
        .for_each(|m| seal(&mut m.item.name));
    changes
        .series
        .iter_mut()
        .for_each(|s| seal(&mut s.item.name));
    for tag in &mut changes.tags {
        seal(&mut tag.name);
    }
}

#[tokio::test]
async fn encrypted_libraries_have_the_homes_and_grids_of_whole_catalogs() {
    let dir = TempDir::new();
    let mut movies = movies_library(11, 160);
    encrypt(&mut movies, "secret");
    let mut shows = shows_library(11, 30);
    encrypt(&mut shows, "secret");
    let copy = copy_of(
        &dir,
        "server",
        vec![
            (library("movies", "movies", true), movies),
            (library("shows", "shows", true), shows),
        ],
    )
    .await;
    // Before the passphrase, the names as stored; then decrypted.
    check_library(&copy, "movies", "sealed movies").await;
    for library in ["movies", "shows"] {
        copy.mirror()
            .set_passphrase(library, "secret")
            .await
            .expect("the key");
    }
    let catalog = copy
        .catalog("movies")
        .await
        .ok()
        .flatten()
        .expect("a catalog");
    assert!(
        (catalog.entries.iter()).any(|e| e.title.name().starts_with("Alpha")),
        "names decrypted"
    );
    check_library(&copy, "movies", "movies").await;
    check_library(&copy, "shows", "shows").await;
    let sources = [source("s", "movies", &copy), source("s", "shows", &copy)];
    check_combined(&sources, "combined").await;
}

#[tokio::test]
async fn edge_cases_have_the_homes_of_whole_catalogs() {
    let dir = TempDir::new();
    // Unwatched only: nothing started or watched.
    let mut unwatched = movies_library(21, 80);
    for movie in &mut unwatched.movies {
        movie.item.watched = None;
        movie.item.progress = None;
    }
    let mut fresh = shows_library(21, 20);
    for episode in &mut fresh.episodes {
        episode.watched = None;
        episode.progress = None;
    }
    // Not aired yet: every episode in the future, or without a date.
    let mut coming = shows_library(22, 20);
    for (n, episode) in coming.episodes.iter_mut().enumerate() {
        episode.airdate = (n % 3 > 0).then_some(NOW + (n as i64 + 1) * DAY);
    }
    // Few titles rated above 0, the others rated 0: Top Rated keeps a 0 rating.
    let mut zero_movies = movies_library(23, 30);
    for (n, movie) in zero_movies.movies.iter_mut().enumerate() {
        movie.item.imdb_rating = Some(if n < 5 { 6.0 + n as f32 / 10. } else { 0.0 });
    }
    let mut zero_shows = shows_library(23, 10);
    for serie in &mut zero_shows.series {
        serie.item.imdb_rating = Some(0.0);
    }
    let copy = copy_of(
        &dir,
        "server",
        vec![
            (library("zero-movies", "movies", false), zero_movies),
            (library("zero-shows", "shows", false), zero_shows),
            (library("empty-movies", "movies", false), Changes::default()),
            (library("empty-shows", "shows", false), Changes::default()),
            (library("unwatched", "movies", false), unwatched),
            (library("fresh", "shows", false), fresh),
            (library("coming", "shows", false), coming),
        ],
    )
    .await;
    for library in [
        "zero-movies",
        "zero-shows",
        "empty-movies",
        "empty-shows",
        "unwatched",
        "fresh",
        "coming",
    ] {
        check_library(&copy, library, library).await;
    }
    let sources: Vec<LibrarySource> = [
        "zero-movies",
        "zero-shows",
        "empty-movies",
        "empty-shows",
        "unwatched",
        "fresh",
        "coming",
    ]
    .iter()
    .map(|library| source("s", library, &copy))
    .collect();
    check_combined(&sources, "combined").await;
    check_combined(&sources[..2], "zero rated").await;
    check_combined(&sources[2..4], "empty").await;
    // Not a movies or shows library: no home.
    let photos = copy_of(
        &dir,
        "photos",
        vec![(library("p", "photos", false), Changes::default())],
    )
    .await;
    assert_eq!(photos.home_at("p", NOW).await.expect("read"), None);
    assert_eq!(
        photos
            .titles("p", TitleSort::Name, WatchedFilter::All)
            .await
            .expect("read"),
        None
    );
}

mod measures;

/// A library of the copy at `path` whose titles no longer read: their names are not
/// text.
fn break_library(path: &std::path::Path, table: &str, library: &str) {
    let db = rusqlite::Connection::open(path).expect("the store");
    db.execute(
        &format!(
            "UPDATE {table} SET data = json_set(data, '$.name', 5), name = x'ff' WHERE library = ?1"
        ),
        [library],
    )
    .expect("broken titles");
}

#[tokio::test]
async fn a_library_that_fails_is_left_out_of_combined_homes_and_grids() {
    let dir = TempDir::new();
    let copy = copy_of(
        &dir,
        "server",
        vec![
            (library("movies", "movies", false), movies_library(3, 80)),
            (library("shows", "shows", false), shows_library(3, 20)),
            (library("films", "movies", false), movies_library(4, 40)),
            (library("series", "shows", false), shows_library(4, 10)),
        ],
    )
    .await;
    let path = dir.0.join("server.db");
    break_library(&path, "movies", "films");
    break_library(&path, "series", "series");
    let all = [
        source("s", "movies", &copy),
        source("s", "films", &copy),
        source("s", "shows", &copy),
        source("s", "series", &copy),
    ];
    let readable = [source("s", "movies", &copy), source("s", "shows", &copy)];
    let home = |sources: &[LibrarySource]| CombinedHome::new(sources.to_vec()).with_now(NOW);

    // Each broken library fails alone.
    for broken in [&all[1], &all[3]] {
        let alone = home(std::slice::from_ref(broken));
        assert!(alone.home(HomeKind::MoviesAndShows).await.is_err());
    }
    // Together with others, it is left out.
    for kind in [HomeKind::MoviesAndShows, HomeKind::Movies, HomeKind::Shows] {
        let expected = home(&readable).home(kind).await.expect("a home");
        let got = home(&all).home(kind).await.expect("a home");
        same_home(
            &expected,
            &got,
            &format!("{kind:?} without the broken libraries"),
        );
    }
    for kind in [TitleKind::Movie, TitleKind::Show] {
        let expected = (home(&readable))
            .titles_page(kind, TitleSort::Name, WatchedFilter::All, 3, 10)
            .await
            .expect("a page");
        let got = (home(&all))
            .titles_page(kind, TitleSort::Name, WatchedFilter::All, 3, 10)
            .await
            .expect("a page");
        assert_eq!(got, expected, "{kind:?} grid without the broken libraries");
    }
    // Only broken libraries: an error.
    let broken = home(&[all[1].clone(), all[3].clone()]);
    assert!(broken.home(HomeKind::MoviesAndShows).await.is_err());
    let grid = broken.titles_page(TitleKind::Show, TitleSort::Name, WatchedFilter::All, 0, 10);
    assert!(grid.await.is_err());
}
