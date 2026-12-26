//! The combined catalogs, on items built here: the TV app's cases
//! (`apps/tv/src/catalog/__tests__/rows.test.ts` and `helpers.test.ts`).

#![allow(deprecated)]

use crate::app::catalog::{
    Catalog, CatalogSource, CombinedCatalog, Home, HomeKind, Location, ShelfKind, ShelfStyle, Tile,
    TitleKind, TitleSort, WatchedFilter, next_episode,
};
use crate::mirror::FileLinks;
use crate::types::episode::Episode;
use crate::types::media::MediaItemReference;
use crate::types::movie::Movie;
use crate::types::serie::Serie;
use crate::types::tag::Tag;
use crate::types::{ItemWithRelations, Relations};

/// 2027-01-15 08:00 UTC.
const NOW: i64 = 1_800_000_000_000;
const DAY: i64 = 24 * 3600 * 1000;
const MINUTE: u64 = 60_000;

/// Midnight UTC, `days` from today: an air or release date.
fn day(days: i64) -> i64 {
    NOW.div_euclid(DAY) * DAY + days * DAY
}

fn movie(id: &str, added: u64) -> Movie {
    Movie {
        id: id.into(),
        name: id.into(),
        year: Some(2020),
        added,
        posterv: 1,
        ..Default::default()
    }
}

fn serie(id: &str, name: &str, added: u64) -> Serie {
    Serie {
        id: id.into(),
        name: name.into(),
        added,
        posterv: 1,
        ..Default::default()
    }
}

fn episode(serie: &str, season: u32, number: u32, airdate: i64) -> Episode {
    Episode {
        serie: serie.into(),
        season,
        number,
        airdate: Some(airdate),
        ..Default::default()
    }
}

fn tagged<T>(item: T, tags: &[&str]) -> ItemWithRelations<T> {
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

fn tag(id: &str, name: &str) -> Tag {
    serde_json::from_value(serde_json::json!({
        "id": id, "name": name, "modified": 0, "added": 0, "generated": false, "path": "/"
    }))
    .unwrap()
}

/// The TV test's libraries: home/films and office/more-films (movies), home/shows.
struct Fixture {
    films: Vec<ItemWithRelations<Movie>>,
    more_films: Vec<ItemWithRelations<Movie>>,
    series: Vec<ItemWithRelations<Serie>>,
    episodes: Vec<Episode>,
}

impl Fixture {
    fn new() -> Fixture {
        let mut a_old = movie("a-old", 100);
        a_old.imdb_rating = Some(6.);
        a_old.backgroundv = 1;
        let mut a_new = movie("a-new", 400);
        a_new.imdb_rating = Some(9.);
        a_new.progress = Some(10 * MINUTE);
        a_new.duration = Some(100);
        a_new.modified = 50;
        let mut a_seen = movie("a-seen", 300);
        a_seen.watched = Some(5);
        a_seen.backgroundv = 2;
        let mut b_mid = movie("b-mid", 200);
        b_mid.imdb_rating = Some(7.5);
        b_mid.progress = Some(5 * MINUTE);
        b_mid.duration = Some(90);
        b_mid.modified = 80;
        b_mid.backgroundv = 3;
        let mut started = serie("started", "Started", 250);
        started.imdb_rating = Some(8.);
        started.backgroundv = 1;
        let fresh = serie("fresh", "Fresh", 350);
        let mut watched = episode("started", 1, 1, NOW - 10 * DAY);
        watched.watched = Some(60);
        Fixture {
            films: vec![
                tagged(a_old, &["drama-home"]),
                tagged(a_new, &["drama-home"]),
                tagged(a_seen, &[]),
            ],
            more_films: vec![tagged(b_mid, &["drama-office"])],
            series: vec![tagged(started, &["drama-shows"]), tagged(fresh, &[])],
            episodes: vec![
                watched,
                episode("started", 1, 2, NOW - 9 * DAY),
                episode("fresh", 1, 1, NOW - DAY),
            ],
        }
    }

    fn sources(&self) -> Vec<CatalogSource> {
        let source = |server: &str, library: &str, catalog| CatalogSource {
            server: server.into(),
            library: library.into(),
            catalog,
        };
        vec![
            source(
                "home",
                "films",
                Catalog::movies(
                    self.films.clone(),
                    &[tag("drama-home", "Drama")],
                    FileLinks::default(),
                    NOW,
                ),
            ),
            source(
                "office",
                "more-films",
                Catalog::movies(
                    self.more_films.clone(),
                    &[tag("drama-office", "drama")],
                    FileLinks::default(),
                    NOW,
                ),
            ),
            source(
                "home",
                "shows",
                Catalog::shows(
                    self.series.clone(),
                    self.episodes.clone(),
                    &[tag("drama-shows", "Drama")],
                    FileLinks::default(),
                    NOW,
                ),
            ),
        ]
    }

    fn combined(&self) -> CombinedCatalog {
        CombinedCatalog::new(self.sources())
    }

    fn movie(&mut self, movie: Movie) {
        self.films.push(tagged(movie, &[]));
    }

    fn film(&mut self, id: &str) -> &mut Movie {
        let found = self.films.iter_mut().find(|m| m.item.id == id);
        &mut found.expect("a film of the fixture").item
    }
}

/// A tile's key, as the TV app's: `server/library/kind/id`, an episode's
/// `server/library/episode/serie/season/number`.
fn key(tile: &Tile) -> String {
    let Location { server, library } = &tile.location;
    match (&tile.episode, tile.title.kind) {
        (Some(e), _) => format!(
            "{server}/{library}/episode/{}/{}/{}",
            e.serie, e.season, e.number
        ),
        (None, TitleKind::Movie) => format!("{server}/{library}/movie/{}", tile.title.id),
        (None, TitleKind::Show) => format!("{server}/{library}/series/{}", tile.title.id),
    }
}

fn shelf(home: &Home, kind: ShelfKind) -> Vec<Tile> {
    (home.shelves.iter())
        .find(|shelf| shelf.kind == kind)
        .map(|shelf| shelf.tiles.clone())
        .unwrap_or_default()
}

fn keys(tiles: &[Tile]) -> Vec<String> {
    tiles.iter().map(key).collect()
}

#[test]
fn a_home_merges_libraries_by_recency_and_keeps_titles_apart_by_server_and_library() {
    let home = Fixture::new().combined().home(HomeKind::MoviesAndShows);
    let recent = shelf(&home, ShelfKind::RecentlyAddedMovies);
    assert_eq!(
        keys(&recent),
        [
            "home/films/movie/a-new",
            "home/films/movie/a-seen",
            "office/more-films/movie/b-mid",
            "home/films/movie/a-old",
        ]
    );
    assert_eq!(
        recent[2].location,
        Location {
            server: "office".into(),
            library: "more-films".into()
        }
    );
    assert_eq!(recent[2].title.kind, TitleKind::Movie);
    // The IMDb badge, and the watched mark.
    assert_eq!(recent[0].imdb.as_deref(), Some("9.0"));
    assert!(recent[1].watched && recent[1].imdb.is_none());
}

#[test]
fn up_next_has_movies_to_resume_and_started_shows_the_latest_first() {
    let home = Fixture::new().combined().home(HomeKind::MoviesAndShows);
    let up_next = shelf(&home, ShelfKind::UpNext);
    // The show's unwatched episode aired after the movies were resumed.
    assert_eq!(
        keys(&up_next),
        [
            "home/shows/episode/started/1/2",
            "office/more-films/movie/b-mid",
            "home/films/movie/a-new",
        ]
    );
    let first = &up_next[0];
    assert_eq!(
        (first.title.id.as_str(), first.title.kind),
        ("started", TitleKind::Show)
    );
    assert_eq!(first.subtitle, "S1, E2 · Next episode");
    assert!(!first.available, "played from its sources");
    assert_eq!(
        first.play.as_ref().map(|p| p.label.as_str()),
        Some("Play S1, E2")
    );
    let movie = &up_next[1];
    assert_eq!(movie.subtitle, "1h 25m left");
    assert_eq!(
        movie.play.as_ref().map(|p| (p.label.as_str(), p.start)),
        Some(("Resume 5:00", 5 * MINUTE))
    );
    assert_eq!(home.shelves[0].style, ShelfStyle::Landscape);
}

#[test]
fn up_next_puts_what_just_came_out_first() {
    let mut fixture = Fixture::new();
    let mut released = movie("a-released", 10);
    released.digitalairdate = Some(NOW - 2 * DAY);
    fixture.movie(released);
    let mut long_ago = movie("a-released-long-ago", 10);
    long_ago.digitalairdate = Some(NOW - 300 * DAY);
    fixture.movie(long_ago);
    // Resumed long ago, released since: shown once, with its position.
    fixture.film("a-new").digitalairdate = Some(NOW - 3 * DAY);
    fixture.episodes.push(episode("started", 1, 3, NOW - DAY));

    let home = fixture.combined().home(HomeKind::MoviesAndShows);
    let up_next = shelf(&home, ShelfKind::UpNext);
    assert_eq!(
        keys(&up_next),
        [
            "home/shows/episode/started/1/2",
            "home/films/movie/a-released",
            "home/films/movie/a-new",
            "office/more-films/movie/b-mid",
        ]
    );
    assert_eq!(
        (up_next[1].progress, up_next[1].subtitle.as_str()),
        (None, "New release")
    );
    assert_eq!(up_next[2].progress, Some(0.1));
}

#[test]
fn coming_next_lists_upcoming_episodes_and_digital_releases_the_soonest_first() {
    let mut fixture = Fixture::new();
    let mut soon = movie("a-soon", 10);
    soon.digitalairdate = Some(day(3));
    fixture.movie(soon);
    let mut released = movie("a-released", 10);
    released.digitalairdate = Some(NOW - DAY);
    fixture.movie(released);
    let mut finale = episode("started", 1, 3, day(1));
    finale.name = Some("Finale".into());
    fixture.episodes.push(finale);
    fixture.episodes.push(episode("started", 1, 4, day(8)));
    fixture.episodes.push(episode("fresh", 1, 2, day(20)));

    let combined = fixture.combined();
    let home = combined.home(HomeKind::MoviesAndShows);
    let coming = shelf(&home, ShelfKind::ComingNext);
    assert_eq!(
        keys(&coming),
        [
            "home/shows/episode/started/1/3",
            "home/films/movie/a-soon",
            "home/shows/episode/fresh/1/2",
        ]
    );
    let finale = &coming[0];
    assert_eq!(finale.subtitle, "S1, E3 · Finale");
    assert_eq!(finale.when.as_deref(), Some("Tomorrow"));
    assert!(finale.upcoming && finale.progress.is_none() && finale.play.is_none());
    assert_eq!(
        finale.episode.as_ref().and_then(|e| e.name.as_deref()),
        Some("Finale")
    );
    assert_eq!(coming[1].subtitle, "Digital release");
    assert_eq!(coming[1].when.as_deref(), Some("In 3 days"));
    assert_eq!(coming[2].when.as_deref(), Some("Feb 4"));

    let movies = combined.home(HomeKind::Movies);
    assert_eq!(
        keys(&shelf(&movies, ShelfKind::ComingNext)),
        ["home/films/movie/a-soon"]
    );
    // Where the user is, it is already the next day.
    let east = fixture.combined().with_utc_offset(17 * 3600);
    let coming = shelf(&east.home(HomeKind::Shows), ShelfKind::ComingNext);
    assert_eq!(coming[0].when.as_deref(), Some("Today"));
}

#[test]
fn on_deck_has_the_first_unwatched_aired_episode_of_every_show() {
    let mut fixture = Fixture::new();
    // Skipped: before the last watched, still the first unwatched.
    let mut later = episode("started", 1, 3, NOW - 8 * DAY);
    later.watched = Some(70);
    fixture.episodes.push(later);
    // Not aired, or no air date: left out.
    fixture.episodes.push(episode("started", 1, 4, NOW + DAY));
    let mut undated = episode("fresh", 0, 1, 0);
    undated.airdate = None;
    fixture.episodes.push(undated);

    let home = fixture.combined().home(HomeKind::Shows);
    let deck = shelf(&home, ShelfKind::OnDeck);
    assert_eq!(
        keys(&deck),
        [
            "home/shows/episode/fresh/1/1",
            "home/shows/episode/started/1/2",
        ]
    );
    assert_eq!(deck[0].subtitle, "S1, E1");
    assert!(deck[0].play.is_none(), "opens its show");
    // Up Next goes on after the last watched.
    assert_eq!(
        keys(&shelf(&home, ShelfKind::UpNext)),
        Vec::<String>::new(),
        "the next one has not aired"
    );
}

#[test]
fn genres_match_by_name_across_libraries_and_kinds() {
    let home = Fixture::new().combined().home(HomeKind::MoviesAndShows);
    let drama = (home.shelves.iter())
        .find(|shelf| shelf.kind == ShelfKind::GenreName("drama".into()))
        .expect("a Drama shelf");
    assert_eq!(drama.heading, "Drama", "the spelling most titles have");
    let mut found = keys(&drama.tiles);
    found.sort();
    assert_eq!(
        found,
        [
            "home/films/movie/a-new",
            "home/films/movie/a-old",
            "home/shows/series/started",
            "office/more-films/movie/b-mid",
        ]
    );
    // A genre needs three titles: none on the Shows page, one title there.
    let shows = Fixture::new().combined().home(HomeKind::Shows);
    assert!(!(shows.shelves.iter()).any(|shelf| matches!(shelf.kind, ShelfKind::GenreName(_))));
}

#[test]
fn featured_titles_have_a_backdrop_from_each_list_in_turn() {
    let home = Fixture::new().combined().home(HomeKind::MoviesAndShows);
    // Unwatched movies, recent shows, recent movies in turn, each once.
    let featured: Vec<(&str, &str)> = (home.featured.iter())
        .map(|f| (f.location.library.as_str(), f.title.id.as_str()))
        .collect();
    assert_eq!(
        featured,
        [
            ("more-films", "b-mid"),
            ("shows", "started"),
            ("films", "a-seen"),
            ("films", "a-old"),
        ]
    );
    let started = &home.featured[1];
    assert_eq!(started.meta, "Drama · 1 season");
    assert_eq!(started.imdb.as_deref(), Some("8.0"));
    let play = started.play.as_ref().expect("its next episode");
    assert_eq!(play.label, "Play S1, E2");
    assert!(!started.available);
    let b_mid = &home.featured[0];
    assert_eq!(b_mid.meta, "2020 · drama · 1h 30m");
    assert_eq!(
        b_mid.play.as_ref().map(|p| p.label.as_str()),
        Some("Resume 5:00")
    );
}

#[test]
fn featured_titles_are_found_past_a_shelfs_worth() {
    let mut fixture = Fixture::new();
    // 25 movies added after every other, none with a backdrop.
    for index in 0..25 {
        fixture.movie(movie(&format!("plain-{index}"), 1000 + index));
    }
    let home = fixture.combined().home(HomeKind::Movies);
    let featured: Vec<&str> = home.featured.iter().map(|f| f.title.id.as_str()).collect();
    assert!(featured.contains(&"a-old"), "{featured:?}");
    assert!(featured.contains(&"b-mid"), "{featured:?}");
    // The shelves still hold a shelf's worth.
    assert_eq!(shelf(&home, ShelfKind::RecentlyAdded).len(), 20);
}

#[test]
fn empty_shelves_are_left_out() {
    let sources = Fixture::new().sources().into_iter().take(1).collect();
    let home = CombinedCatalog::new(sources).home(HomeKind::MoviesAndShows);
    let kinds: Vec<ShelfKind> = home.shelves.iter().map(|s| s.kind.clone()).collect();
    assert_eq!(
        kinds,
        [
            ShelfKind::UpNext,
            ShelfKind::RecentlyAddedMovies,
            ShelfKind::Unwatched,
            ShelfKind::TopRated,
        ]
    );
    assert_eq!(home.shelves[2].heading, "Unwatched Movies");
}

#[test]
fn a_page_reads_only_the_libraries_of_its_kind() {
    let combined = Fixture::new().combined();
    let movies = combined.home(HomeKind::Movies);
    let kinds: Vec<&str> = movies.shelves.iter().map(|s| s.heading.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "Continue Watching",
            "Recently Added",
            "Unwatched",
            "Top Rated",
            "Drama",
        ]
    );
    assert!(
        (movies.shelves.iter().flat_map(|s| &s.tiles)).all(|t| t.title.kind == TitleKind::Movie)
    );
    assert_eq!(
        keys(&shelf(&movies, ShelfKind::ContinueWatching)),
        ["office/more-films/movie/b-mid", "home/films/movie/a-new"]
    );
    let shows = combined.home(HomeKind::Shows);
    let recent: Vec<String> = (shelf(&shows, ShelfKind::RecentlyAdded).iter())
        .map(|t| t.title.id.clone())
        .collect();
    assert_eq!(recent, ["fresh", "started"]);
    let headings: Vec<&str> = shows.shelves.iter().map(|s| s.heading.as_str()).collect();
    assert_eq!(
        headings,
        ["Up Next", "On Deck", "Recently Added Shows", "Top Rated"]
    );
}

#[test]
fn the_all_grid_sorts_and_filters_across_libraries() {
    let combined = Fixture::new().combined();
    let grid = |kind, sort, filter| keys(&combined.titles(kind, sort, filter));
    assert_eq!(
        grid(TitleKind::Movie, TitleSort::Rating, WatchedFilter::All),
        [
            "home/films/movie/a-new",
            "office/more-films/movie/b-mid",
            "home/films/movie/a-old",
            "home/films/movie/a-seen",
        ]
    );
    assert_eq!(
        grid(TitleKind::Movie, TitleSort::Name, WatchedFilter::Watched),
        ["home/films/movie/a-seen"]
    );
    assert_eq!(
        grid(TitleKind::Show, TitleSort::Name, WatchedFilter::All),
        ["home/shows/series/fresh", "home/shows/series/started"]
    );
}

#[test]
fn the_all_grid_sorts_names_without_case_or_accents() {
    let mut fixture = Fixture::new();
    let mut elan = movie("elan", 1);
    elan.name = "Élan".into();
    fixture.movie(elan);
    let mut zulu = movie("zulu", 1);
    zulu.name = "zulu".into();
    fixture.movie(zulu);
    let names: Vec<String> = (fixture.combined())
        .titles(TitleKind::Movie, TitleSort::Name, WatchedFilter::All)
        .into_iter()
        .map(|t| t.title.name)
        .collect();
    assert_eq!(names, ["a-new", "a-old", "a-seen", "b-mid", "Élan", "zulu"]);
}

/// `helpers.test.ts`: Up Next's and Coming Next's subtitles, the meta line.
#[test]
fn cards_say_what_is_left_or_what_comes() {
    let mut fixture = Fixture::new();
    // 28 minutes of 40 watched: 12 left.
    let mut short = movie("short", 1);
    short.progress = Some(28 * MINUTE);
    short.duration = Some(40);
    short.modified = 90;
    fixture.movie(short);
    // Started, its length unknown.
    let mut unknown = movie("unknown", 1);
    unknown.progress = Some(MINUTE);
    unknown.modified = 70;
    fixture.movie(unknown);
    // 28 minutes into a 40-minute episode.
    let mut resumed = episode("fresh", 1, 1, NOW - DAY);
    resumed.duration = Some(40);
    resumed.progress = Some(28 * MINUTE);
    resumed.progress_modified = Some(NOW as u64);
    fixture.episodes.retain(|e| e.serie != "fresh");
    fixture.episodes.push(resumed);

    let up_next = shelf(
        &fixture.combined().home(HomeKind::MoviesAndShows),
        ShelfKind::UpNext,
    );
    let subtitle = |id: &str| {
        (up_next.iter())
            .find(|t| t.title.id == id)
            .map(|t| t.subtitle.clone())
    };
    assert_eq!(subtitle("fresh").as_deref(), Some("S1, E1 · 12 min left"));
    assert_eq!(subtitle("short").as_deref(), Some("12 min left"));
    assert_eq!(subtitle("unknown").as_deref(), Some("Resume"));
    assert_eq!(subtitle("a-new").as_deref(), Some("1h 30m left"));
}

#[test]
fn the_meta_line_leaves_out_what_is_missing() {
    let mut film = movie("film", 1);
    film.year = Some(2024);
    film.imdb_rating = Some(7.84);
    film.duration = Some(125);
    film.backgroundv = 1;
    let tags = [tag("d", "Drama"), tag("c", "Comedy"), tag("w", "War")];
    let catalog = Catalog::movies(
        vec![tagged(film, &["d", "c", "w"])],
        &tags,
        FileLinks::default(),
        NOW,
    );
    let source = CatalogSource {
        server: "s".into(),
        library: "l".into(),
        catalog,
    };
    let home = CombinedCatalog::new(vec![source]).home(HomeKind::Movies);
    let featured = &home.featured[0];
    assert_eq!(featured.meta, "2024 · Drama, Comedy · 2h 5m");
    assert_eq!(featured.imdb.as_deref(), Some("7.8"), "IMDb beside it");
}

/// `helpers.test.ts`'s `pickNextEpisode` cases.
#[test]
fn the_next_episode_skips_specials() {
    let e = |season, number| episode("s", season, number, NOW - DAY);
    let watched = |mut episode: Episode, at| {
        episode.watched = Some(at);
        episode
    };
    let pick = |episodes: Vec<Episode>| {
        let regular: Vec<&Episode> = episodes.iter().filter(|e| e.season > 0).collect();
        next_episode(&regular).map(|e| (e.season, e.number))
    };
    assert_eq!(
        pick(vec![
            watched(e(1, 1), 10),
            watched(e(1, 2), 30),
            e(1, 3),
            e(2, 1)
        ]),
        Some((1, 3))
    );
    let mut started = e(1, 2);
    started.progress = Some(5000);
    assert_eq!(pick(vec![e(1, 1), started]), Some((1, 2)));
    assert_eq!(pick(vec![e(0, 1), e(1, 1)]), Some((1, 1)));
    assert_eq!(pick(vec![watched(e(1, 1), 5)]), None);
}

#[test]
fn a_catalogs_tiles_say_where_they_live_once_told() {
    let fixture = Fixture::new();
    let links = FileLinks {
        movies: ["a-old", "a-new", "a-seen"].map(String::from).into(),
        ..Default::default()
    };
    let catalog = Catalog::movies(fixture.films.clone(), &[], links, NOW);
    let first = |catalog: &Catalog| {
        let all = catalog.search(TitleSort::Name, WatchedFilter::All, &Default::default());
        all[0].location.clone()
    };
    assert_eq!(first(&catalog), Location::default());
    let location = first(&catalog.at("home", "films"));
    assert_eq!(location.server, "home");
    assert_eq!(location.library, "films");
}
