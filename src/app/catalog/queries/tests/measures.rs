//! Time and allocations of a home and a grid, read whole (a [`Catalog`]) and with
//! queries, on a generated library of 5000 movies and 800 shows (~40,000 episodes) or
//! on a copy given in `REDSEAT_COPY`. Run alone, in release:
//!
//! ```text
//! cargo test --release --all-features --lib measures -- --ignored --nocapture --test-threads=1
//! ```
//!
//! The allocator counts every thread's allocations (the store reads on tokio's
//! blocking threads): run nothing else meanwhile.

use std::alloc::{GlobalAlloc, Layout, System};
use std::future::Future;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use super::*;
use crate::app::catalog::Catalog;
use crate::client::now_ms;

struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicI64 = AtomicI64::new(0);
static PEAK: AtomicI64 = AtomicI64::new(0);

fn grew(by: usize) {
    ALLOCATIONS.fetch_add(1, Relaxed);
    BYTES.fetch_add(by as u64, Relaxed);
    let live = LIVE.fetch_add(by as i64, Relaxed) + by as i64;
    PEAK.fetch_max(live, Relaxed);
}

// SAFETY: every call goes to `System` unchanged; only counters are added.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as `System.alloc`, with the caller's layout.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            grew(layout.size());
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as `System.alloc_zeroed`, with the caller's layout.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            grew(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller's pointer, allocated by `System` with this layout.
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size() as i64, Relaxed);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller's pointer, allocated by `System` with this layout.
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            LIVE.fetch_sub(layout.size() as i64, Relaxed);
            grew(size);
        }
        moved
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// What a step cost: its time (the median of a few runs), and in its last run the
/// allocations, the bytes allocated and the most bytes held at once above the start.
struct Cost {
    time: Duration,
    allocations: u64,
    bytes: u64,
    peak: i64,
}

async fn measure<T, F: Future<Output = T>>(runs: usize, mut step: impl FnMut() -> F) -> (T, Cost) {
    let mut times = Vec::new();
    let mut last = None;
    let mut cost = (0, 0, 0);
    for _ in 0..runs.max(1) {
        drop(last.take());
        let live = LIVE.load(Relaxed);
        PEAK.store(live, Relaxed);
        let (allocations, bytes) = (ALLOCATIONS.load(Relaxed), BYTES.load(Relaxed));
        let start = Instant::now();
        let value = step().await;
        times.push(start.elapsed());
        cost = (
            ALLOCATIONS.load(Relaxed) - allocations,
            BYTES.load(Relaxed) - bytes,
            PEAK.load(Relaxed) - live,
        );
        last = Some(value);
    }
    times.sort();
    let (allocations, bytes, peak) = cost;
    let cost = Cost {
        time: times[times.len() / 2],
        allocations,
        bytes,
        peak,
    };
    (last.expect("one run"), cost)
}

fn report(what: &str, cost: &Cost) {
    println!(
        "| {what} | {:.1} ms | {} | {:.1} MB | {:.1} MB |",
        cost.time.as_secs_f64() * 1000.,
        cost.allocations,
        cost.bytes as f64 / 1e6,
        cost.peak as f64 / 1e6,
    );
}

fn header(title: &str) {
    println!("\n{title}\n\n| Step | Time | Allocations | Allocated | Peak held |");
    println!("|---|---|---|---|---|");
}

/// What a catalog read whole keeps (the copy's cache holds it until a write).
async fn kept(copy: &ServerCopy, library: &str) -> Catalog {
    copy.catalogs().forget(Some(library));
    let before = LIVE.load(Relaxed);
    let catalog = copy
        .catalog(library)
        .await
        .ok()
        .flatten()
        .expect("a catalog");
    println!(
        "| catalog of `{library}` kept | | | | {:.1} MB |",
        (LIVE.load(Relaxed) - before) as f64 / 1e6
    );
    catalog
}

/// A copy's movies and shows libraries: home and grid, old and new.
async fn compare(copy: &ServerCopy, movies: &str, shows: &str, now: i64) {
    const RUNS: usize = 5;
    for library in [movies, shows] {
        header(&format!("Library `{library}`"));
        // Read whole each time (as after a write), then from the kept catalog.
        let (catalog, cost) = measure(RUNS, || async {
            copy.catalogs().forget(Some(library));
            copy.catalog(library)
                .await
                .ok()
                .flatten()
                .expect("a catalog")
        })
        .await;
        report("old: catalog read whole", &cost);
        let catalog = catalog.with_now(now);
        let (_, cost) = measure(RUNS, || async { catalog.home() }).await;
        report("old: home of the catalog", &cost);
        let (_, cost) = measure(RUNS, || async {
            catalog.titles(TitleSort::Added, WatchedFilter::Unwatched)
        })
        .await;
        report("old: grid (added, unwatched) of the catalog", &cost);
        let (_, cost) = measure(RUNS, || async {
            catalog.titles(TitleSort::Name, WatchedFilter::All)
        })
        .await;
        report("old: grid (name) of the catalog", &cost);
        drop(catalog);
        let (_, cost) = measure(RUNS, || async {
            copy.home_at(library, now)
                .await
                .ok()
                .flatten()
                .expect("a home")
        })
        .await;
        report("new: home", &cost);
        let grid = |order, filter, limit| async move {
            (copy
                .titles_page_at(library, order, filter, 0, limit, now)
                .await)
                .ok()
                .flatten()
                .expect("a grid")
        };
        let (_, cost) = measure(RUNS, || {
            grid(TitleSort::Added, WatchedFilter::Unwatched, u64::MAX)
        })
        .await;
        report("new: grid (added, unwatched)", &cost);
        let (_, cost) = measure(RUNS, || grid(TitleSort::Name, WatchedFilter::All, u64::MAX)).await;
        report("new: grid (name)", &cost);
        let (_, cost) = measure(RUNS, || grid(TitleSort::Added, WatchedFilter::All, 60)).await;
        report("new: first page of 60 (added)", &cost);
        drop(kept(copy, library).await);
    }

    header("Combined home (movies and shows)");
    let sources = [source("s", movies, copy), source("s", shows, copy)];
    let (_, cost) = measure(RUNS, || async {
        copy.catalogs().forget(Some(movies));
        copy.catalogs().forget(Some(shows));
        let mut catalogs = Vec::new();
        for source in &sources {
            let catalog = source.copy.catalog(&source.library).await.ok().flatten();
            catalogs.push(CatalogSource {
                server: source.server.clone(),
                library: source.library.clone(),
                catalog: catalog.expect("a catalog").with_now(now),
            });
        }
        CombinedCatalog::new(catalogs).home(HomeKind::MoviesAndShows)
    })
    .await;
    report("old: catalogs read whole, then the home", &cost);
    let combined = CombinedHome::new(sources.to_vec()).with_now(now);
    let (_, cost) = measure(RUNS, || async {
        combined
            .home(HomeKind::MoviesAndShows)
            .await
            .expect("a home")
    })
    .await;
    report("new: home", &cost);
    let (_, cost) = measure(RUNS, || async {
        (combined.titles_page(
            TitleKind::Movie,
            TitleSort::Rating,
            WatchedFilter::All,
            0,
            60,
        ))
        .await
        .expect("a page")
    })
    .await;
    report("new: first page of 60 (movies by rating)", &cost);
}

/// The time migration 6 takes on the generated library, written by this version then
/// taken back to the previous one.
async fn migration(dir: &TempDir) {
    let path = dir.0.join("previous.db");
    {
        let store = SqliteStore::open(&path).expect("the store");
        let libraries = vec![
            library("movies", "movies", false),
            library("shows", "shows", false),
        ];
        store.set_libraries(libraries).await.expect("the libraries");
        store
            .apply("movies", 1, movies_library(42, 5000))
            .await
            .expect("the movies");
        let shows = shows_library_sized(42, 800, (5, 32));
        store.apply("shows", 1, shows).await.expect("the shows");
        store.close().await;
    }
    let conn = rusqlite::Connection::open(&path).expect("opened");
    conn.execute_batch(crate::mirror::UNDO_MIGRATIONS_6_TO_12)
        .expect("taken back");
    conn.pragma_update(None, "user_version", 5)
        .expect("the version");
    conn.execute_batch("VACUUM").expect("vacuumed");
    drop(conn);
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let started = Instant::now();
    let store = SqliteStore::open(&path).expect("migrated");
    println!(
        "migration 6 of a {:.0} MB copy of the previous version: {:.0} ms",
        size as f64 / 1e6,
        started.elapsed().as_secs_f64() * 1000.
    );
    store.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "measures, run alone in release"]
async fn measures_on_a_generated_library() {
    let dir = TempDir::new();
    let started = Instant::now();
    let movies = movies_library(42, 5000);
    let shows = shows_library_sized(42, 800, (5, 32));
    println!(
        "{} movies, {} shows, {} episodes, {} files",
        movies.movies.len(),
        shows.series.len(),
        shows.episodes.len(),
        movies.medias.len() + shows.medias.len()
    );
    let copy = copy_of(
        &dir,
        "server",
        vec![
            (library("movies", "movies", false), movies),
            (library("shows", "shows", false), shows),
        ],
    )
    .await;
    println!("written in {:.1} s", started.elapsed().as_secs_f64());
    migration(&dir).await;
    check_library(&copy, "movies", "movies").await;
    check_library(&copy, "shows", "shows").await;
    let sources = [source("s", "movies", &copy), source("s", "shows", &copy)];
    check_combined(&sources, "combined").await;
    println!("same homes and grids");
    compare(&copy, "movies", "shows", NOW).await;
}

/// The copy at `REDSEAT_COPY` (a `mirror.db`), copied first: migrated, then its homes
/// and grids compared and measured, its rules applied now.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a copy in REDSEAT_COPY"]
async fn measures_on_a_real_copy() {
    let Some(path) = std::env::var_os("REDSEAT_COPY") else {
        println!("REDSEAT_COPY not set");
        return;
    };
    let dir = TempDir::new();
    let copied = dir.0.join("mirror.db");
    std::fs::copy(&path, &copied).expect("copied");
    let started = Instant::now();
    let store = SqliteStore::open(&copied).expect("opened");
    println!(
        "opened (migrated) in {:.0} ms",
        started.elapsed().as_secs_f64() * 1000.
    );
    let libraries = store.libraries().await.expect("the libraries");
    let mirror = Mirror::with_store(Arc::new(store), MirrorOptions::new(&copied))
        .await
        .expect("the mirror");
    let runtime = Arc::new(tokio::runtime::Handle::current());
    let copy = ServerCopy::with_mirror(mirror, runtime, |_: &_| {});
    let now = now_ms();
    let kind = |kind| {
        (libraries.iter())
            .find(|l| l.kind == kind)
            .map(|l| l.id.clone())
    };
    use crate::types::library::LibraryType;
    let mut sources = Vec::new();
    for library in libraries
        .iter()
        .filter(|l| matches!(l.kind, LibraryType::Movies | LibraryType::Shows))
    {
        check_library_at(&copy, &library.id, &library.id, now).await;
        check_library_at(&copy, &library.id, &library.id, NOW).await;
        sources.push(source("s", &library.id, &copy));
    }
    check_combined_at(&sources, "combined", now).await;
    check_combined_at(&sources, "combined", NOW).await;
    println!("same homes and grids in {} libraries", sources.len());
    if let (Some(movies), Some(shows)) = (kind(LibraryType::Movies), kind(LibraryType::Shows)) {
        compare(&copy, &movies, &shows, now).await;
    }
}
