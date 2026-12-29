//! A server copy against the mirror's fake server.

#![allow(deprecated)]

use serde_json::json;

use super::*;
use crate::mirror::MirrorOptions;
use crate::mirror::tests::lock::vault;
use crate::mirror::tests::{
    FakeServer, TempDir, catalog_library, media, sample_library, server_api, until,
};

/// A listener that records the changes it is told.
fn recorder() -> (impl OnChange, Arc<Mutex<Vec<Change>>>) {
    let changes = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&changes);
    let listener = move |change: &Change| {
        kept.lock().unwrap().push(change.clone());
    };
    (listener, changes)
}

async fn open(dir: &TempDir) -> (ServerCopy, Arc<Mutex<Vec<Change>>>) {
    let (listener, changes) = recorder();
    let path = dir.0.join("server").join("mirror.db");
    let copy = ServerCopy::open(MirrorOptions::new(path), listener)
        .await
        .unwrap();
    (copy, changes)
}

fn connect(copy: &ServerCopy, fake: &Arc<FakeServer>) {
    let fake = Arc::clone(fake);
    copy.connect(async move { Ok::<_, Error>(server_api(fake)) });
}

/// The library's view once its sync ended.
async fn synced(copy: &ServerCopy, library: &str) -> LibraryView {
    until("the library synced", async || {
        !copy.library(library).await.unwrap().syncing
    })
    .await;
    copy.library(library).await.unwrap()
}

#[tokio::test]
async fn a_first_sync_shows_its_progress_then_the_medias() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, changes) = open(&dir).await;
    assert_eq!(copy.reach(), Reach::Disconnected);

    // The library's requests wait: its first sync stays under way.
    *fake.gated.lock().unwrap() = Some("photos".into());
    let gate = fake.gate.lock().await;
    copy.focus(Some("photos"));
    connect(&copy, &fake);
    let first = copy.library("photos").await.unwrap();
    assert!(first.syncing && first.copying, "{first:?}");
    assert_eq!((first.count, first.sync_detail.is_empty()), (0, false));
    assert_eq!(copy.mirror().priority().as_deref(), Some("photos"));
    // A read does not change what syncs first.
    copy.focus(None);
    copy.library("photos").await.unwrap();
    assert_eq!(copy.mirror().priority(), None);
    copy.focus(Some("photos"));

    drop(gate);
    let done = synced(&copy, "photos").await;
    assert_eq!(done.count, 3);
    assert!(!done.copying && done.sync_detail.is_empty() && done.sync_percent.is_none());
    assert!(done.revision > first.revision, "the grid reads its medias");
    assert_eq!(copy.reach(), Reach::Connected);

    // Read again, nothing changed: the same revision.
    assert_eq!(
        copy.library("photos").await.unwrap().revision,
        done.revision
    );
    let ids: Vec<String> = (copy
        .medias("photos", &grid_query(), 0, 10)
        .await
        .unwrap()
        .into_iter())
    .map(|m| m.item.id)
    .collect();
    assert_eq!(ids, ["m3", "m2", "m1"], "newest first");

    until("the changes told", async || {
        let changes = changes.lock().unwrap();
        changes.contains(&Change::Server)
            && (changes.iter())
                .any(|c| c.library() == Some("photos") && c.touches(SyncKind::Medias))
    })
    .await;
}

/// The fast scroller's positions are the grid's own, whatever its order and filters,
/// and the codecs offered are those that find something.
#[tokio::test]
async fn a_grids_timeline_and_codecs_come_from_the_copy() {
    use crate::app::filter::{MediaFilter, SortKey, Sorting, utc_day_start};

    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let day = 86_400_000;
    fake.edit("photos", |library| {
        library.medias = (0..60)
            .map(|n| {
                let mut item = media(&format!("m{n:02}"), 1_000 + n, json!({}));
                // Every fifth without a date, the others eleven days apart.
                item["created"] = if n % 5 == 0 {
                    json!(null)
                } else {
                    json!(n * 11 * day)
                };
                // Each its own shape, some turned, some without a size.
                if n % 7 != 0 {
                    item["width"] = json!(1_000 + n);
                    item["height"] = json!(2_000);
                    item["orientation"] = json!(if n % 3 == 0 { 6 } else { 1 });
                }
                if n % 2 == 0 {
                    item["relations"] = json!({"tags": [{"id": "cats"}]});
                    // The same codec, spelled two ways.
                    item["vcodecs"] = json!([if n % 4 == 0 { "hevc" } else { "hvc1" }, "MJPEG"]);
                }
                item
            })
            .collect();
    });
    let (copy, _) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "photos").await;
    assert_eq!(
        copy.video_codecs("photos").await.unwrap(),
        ["hevc", "mjpeg"]
    );

    let mut without_cats = MediaFilter::default();
    without_cats.leave_out(crate::app::filter::NamedTag {
        // The tag above theirs.
        id: "animals".into(),
        name: "Animals".into(),
    });
    let hevc = MediaFilter {
        video_codec: "HEVC".into(),
        ..Default::default()
    };
    for (filter, total) in [(MediaFilter::default(), 60), (without_cats, 30), (hevc, 30)] {
        for key in [SortKey::Taken, SortKey::Added] {
            for descending in [true, false] {
                let query = filter.query(Sorting { key, descending }, utc_day_start);
                let timeline = (copy.timeline("photos", &query, utc_day_start).await).unwrap();
                assert_eq!(copy.count("photos", &query).await.unwrap(), total);
                assert_eq!(timeline.total, total);
                let medias = copy.medias("photos", &query, 0, 100).await.unwrap();
                let shapes = copy.shapes("photos", &query).await.unwrap();
                let wanted = medias.iter().map(|m| crate::library::media_shape(&m.item));
                assert_eq!(shapes, wanted.collect::<Vec<_>>());
                let mut dated = 0;
                for year in &timeline.years {
                    let months: u64 = year.months.iter().map(|m| m.count).sum();
                    assert_eq!(months, year.count);
                    for month in &year.months {
                        dated += month.count;
                        for at in month.first..month.first + month.count {
                            let media = &medias[at as usize].item;
                            let date = match key {
                                SortKey::Taken => media.created,
                                _ => media.added,
                            };
                            let date = date.expect("a date") / 1000;
                            let date = time::OffsetDateTime::from_unix_timestamp(date).unwrap();
                            assert_eq!(
                                (date.year(), u8::from(date.month())),
                                (year.year, month.month)
                            );
                        }
                    }
                }
                let undated = match key {
                    SortKey::Taken => total / 5,
                    _ => 0,
                };
                assert_eq!(dated + undated, total, "{key:?}");
            }
        }
    }
    // Sorted by anything else: the medias alone.
    let by_name = MediaFilter::default().query(Sorting::by(SortKey::Name), utc_day_start);
    let timeline = (copy.timeline("photos", &by_name, utc_day_start).await).unwrap();
    assert_eq!((timeline.total, timeline.years.len()), (60, 0));
}

#[tokio::test]
async fn a_library_holds_still_while_it_syncs_again() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    connect(&copy, &fake);
    let before = synced(&copy, "photos").await;
    // As in `an_empty_library_syncing_again_shows_its_grid`.
    copy.mirror().wait_idle().await;

    *fake.gated.lock().unwrap() = Some("photos".into());
    let gate = fake.gate.lock().await;
    fake.edit("photos", |library| {
        library.medias.push(media("m4", 400, json!({})));
    });
    copy.mirror().sync_library("photos");
    until("the sync started", async || copy.syncing("photos")).await;
    let held = copy.library("photos").await.unwrap();
    assert!(held.syncing && !held.copying, "a small sync shows the grid");
    assert_eq!((held.count, held.revision), (before.count, before.revision));

    drop(gate);
    let after = synced(&copy, "photos").await;
    assert_eq!(after.count, 4);
    assert!(after.revision > before.revision);
}

#[tokio::test]
async fn a_sync_over_between_two_reads_brings_a_new_revision() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    connect(&copy, &fake);
    let before = synced(&copy, "photos").await;

    // Same count, another order: m1 becomes the newest.
    fake.edit("photos", |library| {
        library.medias[0] = media("m1", 400, json!({}));
    });
    copy.mirror().sync_library("photos");
    until("the copy has the edit", async || {
        copy.medias("photos", &grid_query(), 0, 1).await.unwrap()[0]
            .item
            .id
            == "m1"
    })
    .await;
    until("the sync ended", async || !copy.syncing("photos")).await;
    let after = copy.library("photos").await.unwrap();
    assert_eq!(after.count, before.count);
    assert!(after.revision > before.revision);
}

#[tokio::test]
async fn a_live_change_names_its_items() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, changes) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "photos").await;
    until("the event stream", async || fake.has_event_stream()).await;
    // The first sync's own change, told at the end of its burst; what is left of it comes
    // in the next one.
    until_told(&changes, "photos").await;
    tokio::time::sleep(BURST_WINDOW * 2).await;
    changes.lock().unwrap().clear();

    fake.send_event(
        "medias",
        "medias",
        json!({"library": "photos", "medias": [
            {"action": "updated", "media": media("m2", 500, json!({}))},
            {"action": "added", "media": media("m4", 500, json!({}))},
            {"action": "deleted", "media": media("m1", 500, json!({}))}
        ]}),
    );
    let told = until_told(&changes, "photos").await;
    let expected = ItemIds {
        added: ["m4".to_owned()].into(),
        updated: ["m2".to_owned()].into(),
        removed: ["m1".to_owned()].into(),
    };
    assert_eq!(
        told,
        BTreeMap::from([(SyncKind::Medias, Ids::Listed(expected))])
    );
    let change = Change::Library {
        library: "photos".into(),
        items: told,
    };
    assert!(change.ids(SyncKind::Medias).is_some() && change.ids(SyncKind::People).is_none());
    assert_eq!(Change::All.ids(SyncKind::People), Some(Ids::Many));
    assert_eq!(Change::Server.ids(SyncKind::Medias), None);
    let m2 = copy.media("photos", "m2").await.unwrap().unwrap();
    assert_eq!(m2.item.created, Some(500));
}

/// The items of the first [`Change::Library`] of `library` told.
async fn until_told(changes: &Mutex<Vec<Change>>, library: &str) -> BTreeMap<SyncKind, Ids> {
    let mut told = None;
    until("the change told", async || {
        told = (changes.lock().unwrap().iter()).find_map(|change| match change {
            Change::Library { library: l, items } if l == library && !items.is_empty() => {
                Some(items.clone())
            }
            _ => None,
        });
        told.is_some()
    })
    .await;
    told.unwrap()
}

#[test]
fn ids_merge_into_their_net_change() {
    let ids = |added: &[&str], updated: &[&str], removed: &[&str]| ItemIds {
        added: added.iter().map(|s| s.to_string()).collect(),
        updated: updated.iter().map(|s| s.to_string()).collect(),
        removed: removed.iter().map(|s| s.to_string()).collect(),
    };
    let mut burst = ids(&["new", "gone"], &["edited"], &["back"]);
    burst.merge(ids(&["back"], &["new", "edited"], &["gone", "edited"]));
    // Added then removed is nothing; removed then added again is updated; updated
    // then removed is removed.
    assert_eq!(burst, ids(&["new"], &["back"], &["edited"]));
    // Each id in one set at most.
    let mut odd = ids(&[], &["u"], &["r"]);
    odd.merge(ids(&["u"], &["r"], &[]));
    assert_eq!(odd, ids(&[], &["r", "u"], &[]));

    let mut listed = Ids::Listed(ItemIds::default());
    let many: Vec<String> = (0..=MAX_IDS).map(|i| i.to_string()).collect();
    listed.merge(ids(
        &[],
        &many.iter().map(String::as_str).collect::<Vec<_>>(),
        &[],
    ));
    assert_eq!(listed, Ids::Many);
}

#[tokio::test]
async fn a_failed_connection_waits_for_a_retry() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    copy.connect(async { Err::<ServerApi, _>("The server does not answer.") });
    until("offline", async || {
        matches!(copy.reach(), Reach::Offline { .. })
    })
    .await;
    assert_eq!(
        copy.reach(),
        Reach::Offline {
            reason: "The server does not answer.".into(),
            retry: true
        }
    );
    // Nothing to wait for: an empty copy answers at once.
    let started = std::time::Instant::now();
    copy.ready(None).await;
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(copy.libraries().await.unwrap().is_empty());

    connect(&copy, &fake);
    until("connected", async || copy.reach() == Reach::Connected).await;
    copy.ready(None).await;
    assert_eq!(copy.libraries().await.unwrap().len(), 1);

    copy.disconnect();
    assert_eq!(copy.reach(), Reach::Disconnected);
    assert!(copy.api().is_none());
}

/// A connection that never ends; `dropped` closes when it is dropped.
fn stalled() -> (
    impl Future<Output = Result<ServerApi>> + Send + 'static,
    tokio::sync::oneshot::Receiver<()>,
) {
    let (kept, dropped) = tokio::sync::oneshot::channel::<()>();
    let connecting = async move {
        let _kept = kept;
        std::future::pending::<Result<ServerApi>>().await
    };
    (connecting, dropped)
}

#[tokio::test]
async fn a_disconnect_while_connecting_is_told() {
    let dir = TempDir::new();
    let (copy, changes) = open(&dir).await;
    let (connecting, dropped) = stalled();
    copy.connect(connecting);
    until("the connection started", async || {
        !changes.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(copy.reach(), Reach::Connecting);
    changes.lock().unwrap().clear();

    copy.disconnect();
    assert_eq!(copy.reach(), Reach::Disconnected);
    until("the disconnect was told", async || {
        changes.lock().unwrap().contains(&Change::Server)
    })
    .await;
    // The connection under way stopped.
    assert!(dropped.await.is_err());
}

#[tokio::test]
async fn a_dropped_copy_stops_its_connection() {
    let dir = TempDir::new();
    let (copy, _) = open(&dir).await;
    let (connecting, dropped) = stalled();
    copy.connect(connecting);
    drop(copy);
    let stopped = tokio::time::timeout(Duration::from_secs(5), dropped).await;
    assert!(matches!(stopped, Ok(Err(_))), "the connection still runs");
}

#[tokio::test]
async fn files_are_located_on_the_base_url_without_a_connection() {
    let dir = TempDir::new();
    let (copy, _) = open(&dir).await;
    assert!(
        copy.locate("l", "m", &Default::default(), false)
            .await
            .is_none()
    );
    copy.set_base(AuthorizedUrl {
        url: "http://s".into(),
        token: "t".into(),
        expires: 0,
    });
    let query = MediaFileQuery {
        unsupported_mime: vec!["all".into()],
        ..Default::default()
    };
    let located = copy.locate("l", "m", &query, false).await.unwrap();
    assert_eq!(
        (located.url.as_str(), located.token.as_str()),
        ("http://s/libraries/l/medias/m?unsupportedMime=all", "t")
    );

    // After a disconnect, no file is located with the old token.
    copy.disconnect();
    assert!(copy.base().is_none());
    assert!(copy.locate("l", "m", &query, false).await.is_none());
}

#[tokio::test]
async fn a_library_gone_from_the_server_is_not_waited_for() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "photos").await;
    let started = std::time::Instant::now();
    let gone = copy.library("gone").await;
    assert!(matches!(gone, Err(Error::NotFound { .. })), "{gone:?}");
    assert!(started.elapsed() < Duration::from_secs(2), "waited for it");
}

#[tokio::test]
async fn an_empty_library_syncing_again_shows_its_grid() {
    let dir = TempDir::new();
    let mut empty = sample_library("movies");
    empty.medias.clear();
    let fake = FakeServer::new(vec![empty]);
    let (copy, _) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "movies").await;
    // Synced, it still reads what was watched elsewhere: held there, it would never
    // start again.
    copy.mirror().wait_idle().await;

    *fake.gated.lock().unwrap() = Some("movies".into());
    let gate = fake.gate.lock().await;
    copy.mirror().sync_library("movies");
    until("the sync started", async || copy.syncing("movies")).await;
    let view = copy.library("movies").await.unwrap();
    assert!(view.syncing && !view.copying, "{view:?}");
    drop(gate);
}

#[tokio::test]
async fn a_sync_with_nothing_new_tells_no_items() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, changes) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "photos").await;
    until_told(&changes, "photos").await;
    tokio::time::sleep(BURST_WINDOW * 2).await;
    changes.lock().unwrap().clear();

    // The server sends the last items again (its pages overlap): nothing changed.
    copy.mirror().sync_library("photos");
    synced(&copy, "photos").await;
    tokio::time::sleep(BURST_WINDOW * 2).await;
    let told: Vec<Change> = changes.lock().unwrap().clone();
    assert!(
        told.iter()
            .all(|c| !matches!(c, Change::Library { items, .. } if !items.is_empty())),
        "{told:?}"
    );
}

#[tokio::test]
async fn names_are_read_once_until_the_library_changes() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "photos").await;
    let names = copy.names("photos").await.unwrap();
    assert!(Arc::ptr_eq(&names, &copy.names("photos").await.unwrap()));
    let medias = copy.medias("photos", &grid_query(), 0, 10).await.unwrap();
    let m1 = medias.iter().find(|m| m.item.id == "m1").unwrap();
    let details = super::super::details::MediaDetails::new(m1, &names);
    assert_eq!(details.people[0].name, "Alice");
    let m3 = medias.iter().find(|m| m.item.id == "m3").unwrap();
    let details = super::super::details::MediaDetails::new(m3, &names);
    assert_eq!(details.series[0].name, "Show");
    assert_eq!(details.movie.unwrap().name, "Film");
    assert_eq!(names.book("book"), Some("Book"));
}

#[test]
fn names_read_before_a_change_are_not_kept() {
    let mut cache = NamesCache::default();
    let names = Arc::new(Names::default());
    let generation = cache.generation;
    // A person renamed while the names were read.
    cache.forget(Some("photos"));
    cache.keep("photos", generation, false, &names);
    assert!(cache.libraries.is_empty());
    cache.keep("photos", cache.generation, false, &names);
    assert!(cache.get("photos", false).is_some());
}

#[test]
fn names_read_while_locked_are_read_again_once_unlocked() {
    let mut cache = NamesCache::default();
    let encrypted = Arc::new(Names::default());
    cache.keep("vault", cache.generation, false, &encrypted);
    assert!(cache.get("vault", false).is_some());
    // The passphrase is set: the names kept are still encrypted.
    assert!(cache.get("vault", true).is_none());
    let decrypted = Arc::new(Names::default());
    cache.keep("vault", cache.generation, true, &decrypted);
    let kept = cache.get("vault", true).unwrap();
    assert!(Arc::ptr_eq(&kept, &decrypted));
}

#[test]
fn libraries_sort_by_type_then_name() {
    let library = |id: &str, name: &str, kind: &str| -> ServerLibraryForRead {
        serde_json::from_value(json!({"id": id, "name": name, "type": kind})).unwrap()
    };
    let mut libraries = vec![
        library("1", "Films", "movies"),
        library("2", "travel", "photos"),
        library("3", "Family", "photos"),
    ];
    sort_libraries(&mut libraries);
    let ids: Vec<&str> = libraries.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(ids, ["3", "2", "1"]);
    // References sort the same way.
    let mut refs: Vec<&ServerLibraryForRead> = libraries.iter().rev().collect();
    sort_libraries(&mut refs);
    assert_eq!(refs[0].id, "3");
}

#[test]
fn file_urls_escape_their_ids_and_carry_no_token() {
    assert_eq!(
        thumb_url("https://s.example:443", "lib 1", "m/2", 3),
        "https://s.example:443/libraries/lib%201/medias/m%2F2/image?size=thumb&v=3"
    );
    assert_eq!(
        media_file_url("http://s", "l", "m", &Default::default()),
        "http://s/libraries/l/medias/m"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_work_from_a_thread_outside_tokio() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    connect(&copy, &fake);
    // Its medias, not only no sync under way: the first may not have started yet.
    until("the medias copied", async || {
        copy.library("photos").await.unwrap().count == 3
    })
    .await;
    synced(&copy, "photos").await;

    // An app's UI thread: no tokio runtime there.
    let reader = copy.clone();
    let thread = std::thread::spawn(move || {
        crate::mirror::runtime::tests::block_on(async move {
            let view = reader.library("photos").await.unwrap();
            let medias = reader.medias("photos", &grid_query(), 0, 10).await.unwrap();
            let m1 = medias.iter().find(|m| m.item.id == "m1").unwrap();
            let related = reader.related("photos", m1).await.unwrap();
            let thumb = reader.mirror().thumb("photos", &m1.item).await.unwrap();
            (view.count, medias.len(), related.people.len(), thumb.len())
        })
    });
    let read = tokio::task::spawn_blocking(move || thread.join().unwrap())
        .await
        .unwrap();
    assert_eq!(read, (3, 3, 1, 10));
}

#[tokio::test]
async fn a_new_token_is_told_as_a_server_change() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, changes) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "photos").await;
    let first = copy.base().unwrap();

    // Read again, the same: nothing told.
    tokio::time::sleep(BURST_WINDOW * 2).await;
    changes.lock().unwrap().clear();
    copy.refresh_base().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!changes.lock().unwrap().contains(&Change::Server));

    copy.api().unwrap().client().set_token(crate::ServerToken {
        token: "renewed".into(),
        expires: i64::MAX,
    });
    copy.refresh_base().await;
    assert_eq!(copy.base().unwrap().token, "renewed");
    assert_ne!(copy.base().unwrap(), first);
    until("the change told", async || {
        changes.lock().unwrap().contains(&Change::Server)
    })
    .await;
}

#[tokio::test]
async fn a_shows_library_reads_as_a_catalog_and_its_pages() {
    use crate::app::catalog::{CatalogKind, Playable, TitleSort, WatchedFilter};

    let dir = TempDir::new();
    let mut library = sample_library("shows");
    library.info["type"] = json!("shows");
    // m3, linked to S1E2, as a video: a photo is no episode's file.
    let m3 = (library.medias.iter_mut())
        .find(|m| m["id"] == "m3")
        .unwrap();
    m3["type"] = json!("video");
    m3["mimetype"] = json!("video/mp4");
    // More images linked to it than a page of files, all sorting before its video.
    for i in 0..101 {
        let mut image = media(
            &format!("a{i:03}"),
            100,
            json!({"series": [{"id": "show", "season": 1, "episode": 2}]}),
        );
        image["name"] = json!(format!("a{i:03}.jpg"));
        library.medias.push(image);
    }
    let fake = FakeServer::new(vec![library, sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "shows").await;
    synced(&copy, "photos").await;

    assert!(copy.catalog("photos").await.unwrap().is_none());
    let catalog = copy.catalog("shows").await.unwrap().unwrap();
    assert_eq!((catalog.kind(), catalog.len()), (CatalogKind::Shows, 1));
    let titles = catalog.titles(TitleSort::Name, WatchedFilter::All);
    assert!(titles[0].available, "its episode has a file");

    let page = copy.show_page("shows", "show").await.unwrap().unwrap();
    assert_eq!(page.seasons.len(), 1);
    assert_eq!(page.play.as_ref().unwrap().label, "Play S1, E2");
    assert!(copy.show_page("shows", "nothing").await.unwrap().is_none());
    let episode = Playable::Episode {
        serie: "show".into(),
        season: 1,
        number: 2,
    };
    let files = copy.files("shows", &episode).await.unwrap();
    assert_eq!(files.len(), 1, "its video");

    // Stopped early: it resumes there. Near the end: watched.
    (copy.record_playback("shows", &episode, 30_000, 1_000_000))
        .await
        .unwrap();
    let page = copy.show_page("shows", "show").await.unwrap().unwrap();
    assert_eq!(page.play.as_ref().unwrap().start, 30_000);
    (copy.record_playback("shows", &episode, 950_000, 1_000_000))
        .await
        .unwrap();
    let page = copy.show_page("shows", "show").await.unwrap().unwrap();
    assert!(page.seasons[0].episodes[0].watched);
    assert!(page.play.is_none(), "nothing left to watch");
}

#[tokio::test]
async fn a_player_reads_its_files_the_next_episode_and_a_stream_url() {
    use crate::app::catalog::Playable;
    use crate::types::episode::Episode;

    let dir = TempDir::new();
    let mut library = sample_library("shows");
    library.info["type"] = json!("shows");
    library.episodes = (1..=3)
        .map(|number| {
            serde_json::to_value(Episode {
                serie: "show".into(),
                season: 1,
                number,
                modified: 10,
                ..Default::default()
            })
            .unwrap()
        })
        .collect();
    library.series[0]["lang"] = json!("ja");
    // m3, a video of episodes 1 and 2; v3, episode 3's.
    let m3 = (library.medias.iter_mut())
        .find(|m| m["id"] == "m3")
        .unwrap();
    m3["type"] = json!("video");
    m3["mimetype"] = json!("video/mp4");
    m3["fps"] = json!(23.976);
    m3["acodecs"] = json!(["eac3"]);
    m3["achan"] = json!([6]);
    m3["relations"]["series"] = json!([{"id": "show", "season": 1, "episode": 1, "episodeTo": 2}]);
    let mut v3 = media(
        "v3",
        400,
        json!({"series": [{"id": "show", "season": 1, "episode": 3}]}),
    );
    (v3["type"], v3["mimetype"]) = (json!("video"), json!("video/mp4"));
    library.medias.push(v3);
    let fake = FakeServer::new(vec![library]);
    *fake.plugins.lock().unwrap() = Some(Arc::new(|request: &crate::transport::Request| {
        (request.path == "/libraries/shows/medias/m3/sharetoken").then(|| {
            Ok(crate::transport::Response {
                status: 200,
                headers: Vec::new(),
                body: b"share".to_vec(),
            })
        })
    }));
    let (copy, _) = open(&dir).await;
    let offline = copy.stream_url("shows", "m3").await.unwrap_err();
    assert_eq!(
        offline.kind(),
        crate::ErrorKind::Network,
        "needs the server"
    );
    connect(&copy, &fake);
    synced(&copy, "shows").await;

    let first = Playable::Episode {
        serie: "show".into(),
        season: 1,
        number: 1,
    };
    let files = copy.play_files("shows", &first).await.unwrap();
    assert_eq!(files.len(), 1, "its video");
    let file = &files[0];
    assert_eq!((file.id.as_str(), file.fps), ("m3", Some(23.976)));
    assert_eq!(
        (file.acodecs.as_slice(), file.achan.as_slice()),
        (&["eac3".to_owned()][..], &[6][..])
    );
    assert!(!file.encrypted);
    let last = file.covers.last().unwrap();
    assert_eq!(file.covers.len(), 2, "episodes 1 and 2");
    let next = copy.episode_after("shows", last).await.unwrap().unwrap();
    assert_eq!(next.episode.number, 3);
    assert_eq!(next.play.unwrap().target, next.episode.playable());
    let after = copy.episode_after("shows", &next.episode.playable()).await;
    assert_eq!(after.unwrap(), None, "the last one");
    let movie = Playable::Movie("film".into());
    assert_eq!(copy.episode_after("shows", &movie).await.unwrap(), None);

    let page = copy.show_page("shows", "show").await.unwrap().unwrap();
    assert_eq!(page.lang.as_deref(), Some("ja"));
    let url = copy.stream_url("shows", "m3").await.unwrap();
    assert_eq!(
        url,
        "http://fake.test/libraries/shows/medias/m3?sharetoken=share"
    );
}

#[tokio::test]
async fn a_movies_page_casts_the_people_tagged_on_its_files() {
    let dir = TempDir::new();
    let mut library = sample_library("movies");
    library.info["type"] = json!("movies");
    // m3, the film's video, tagged with Alice.
    let m3 = (library.medias.iter_mut())
        .find(|m| m["id"] == "m3")
        .unwrap();
    m3["type"] = json!("video");
    m3["mimetype"] = json!("video/mp4");
    m3["relations"]["people"] = json!([{"id": "alice"}]);
    let fake = FakeServer::new(vec![library]);
    let (copy, _) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "movies").await;

    let page = copy.movie_page("movies", "film").await.unwrap().unwrap();
    assert_eq!(page.title.name, "Film");
    assert_eq!(page.files.len(), 1, "its video");
    let cast: Vec<(&str, &str, Option<&str>)> = (page.cast.iter())
        .map(|member| {
            (
                member.id.as_str(),
                member.name.as_str(),
                member.role.as_deref(),
            )
        })
        .collect();
    assert_eq!(cast, [("alice", "Alice", None)]);
}

#[tokio::test]
async fn a_change_of_the_users_is_told_as_a_change_of_its_library() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, changes) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "photos").await;
    // The media told as added first (a slow sync tells several bursts): in the same
    // burst, added then deleted is nothing.
    until("the medias told", async || {
        (changes.lock().unwrap().iter()).any(|change| {
            matches!(change.ids(SyncKind::Medias), Some(Ids::Listed(ids)) if ids.added.contains("m1"))
        })
    })
    .await;
    copy.disconnect();
    changes.lock().unwrap().clear();

    // Offline: gone from the copy at once, waiting for the server.
    copy.remove_medias("photos", &["m1".into()]).await.unwrap();
    until("the deletion told", async || {
        (changes.lock().unwrap().iter()).any(|change| {
            matches!(change.ids(SyncKind::Medias), Some(Ids::Listed(ids)) if ids.removed.contains("m1"))
        })
    })
    .await;
    assert_eq!(copy.library("photos").await.unwrap().count, 2);
    assert_eq!(copy.pending(Some("photos")).pending, 1);
    assert_eq!(copy.actions(None)[0].action.describe(), "Delete media");

    // Sent once connected: told again, with nothing waiting.
    changes.lock().unwrap().clear();
    connect(&copy, &fake);
    until("the deletion is sent", async || {
        copy.pending(None).total() == 0
    })
    .await;
    until("told", async || {
        (changes.lock().unwrap().iter()).any(|c| c.library() == Some("photos"))
    })
    .await;
}

#[tokio::test]
async fn creates_a_relation_on_the_server_when_connected() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    let offline = copy
        .create_relation("photos", RelationKind::Person, "Zoe")
        .await
        .unwrap_err();
    assert_eq!(offline.kind(), crate::ErrorKind::Network);

    connect(&copy, &fake);
    synced(&copy, "photos").await;
    let person = copy
        .create_relation("photos", RelationKind::Person, " Zoe ")
        .await
        .unwrap();
    let tag = copy
        .create_relation("photos", RelationKind::Tag, "dogs")
        .await
        .unwrap();
    let movie = copy
        .create_relation("photos", RelationKind::Movie, "Up")
        .await
        .unwrap();
    assert_eq!(
        (person.as_str(), tag.as_str(), movie.as_str()),
        ("new-people-3", "new-tags-4", "new-movies-2")
    );
    let posts: Vec<(String, serde_json::Value)> = (fake.requests().into_iter())
        .filter(|r| r.method == crate::transport::Method::Post)
        .map(|r| {
            let Some(crate::transport::Body::Json(body)) = r.body else {
                panic!("no body");
            };
            (r.path, body)
        })
        .collect();
    assert_eq!(posts[0].0, "/libraries/photos/people");
    assert_eq!(posts[0].1["name"], "Zoe");
    assert_eq!(posts[1].1["parent"], serde_json::Value::Null);
    assert!(
        copy.create_relation("photos", RelationKind::Book, " ")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn creates_a_person_of_a_media_s_account() {
    use rs_plugin_common_interfaces::url::RsLink;
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    let origin = RsLink {
        platform: "site".into(),
        id: "post-1".into(),
        user: Some("alice".into()),
        user_name: Some("Alice A.".into()),
        ..Default::default()
    };
    let person = crate::app::details::OriginAccount::new(&origin)
        .unwrap()
        .person();
    let offline = copy.create_person("photos", &person).await.unwrap_err();
    assert_eq!(offline.kind(), crate::ErrorKind::Network);

    connect(&copy, &fake);
    synced(&copy, "photos").await;
    let id = copy.create_person("photos", &person).await.unwrap();
    assert!(id.starts_with("new-people-"));
    let body = (fake.requests().into_iter())
        .filter(|r| r.method == crate::transport::Method::Post)
        .find_map(|r| match r.body {
            Some(crate::transport::Body::Json(body)) if r.path == "/libraries/photos/people" => {
                Some(body)
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(body["name"], "Alice A.");
    assert_eq!(body["socials"][0]["platform"], "site");
    assert_eq!(body["socials"][0]["id"], "alice");
    assert_eq!(body["socials"][0]["type"], "profile");
    let unnamed = crate::types::person::PersonForAdd::default();
    assert!(copy.create_person("photos", &unnamed).await.is_err());
}

#[tokio::test]
async fn a_person_s_page_reads_the_copy() {
    use crate::app::PersonChange;
    use crate::app::people::PeopleGrouping;
    use crate::app::person::PersonWorks;
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "photos").await;

    let page = copy.person_page("photos", "alice").await.unwrap().unwrap();
    assert_eq!(page.name, "Alice");
    let PersonWorks::Photos { count, recent } = &page.works else {
        panic!("a photos library shows photos: {:?}", page.works);
    };
    assert_eq!(*count, 1);
    assert_eq!(recent[0].item.id, "m1");
    assert_eq!(copy.person_page("photos", "nobody").await.unwrap(), None);

    // A link to a URL opens at once, without the server.
    let link = rs_plugin_common_interfaces::url::RsLink {
        platform: "link".into(),
        id: "https://example.com/alice".into(),
        ..Default::default()
    };
    let url = copy.social_url("photos", &link).await.unwrap();
    assert_eq!(url, "https://example.com/alice");

    // Changed: the page shows it at once.
    let change = PersonChange {
        name: Some("Alicia".into()),
        ..Default::default()
    };
    copy.update_person("photos", "alice", change).await.unwrap();
    let page = copy.person_page("photos", "alice").await.unwrap().unwrap();
    assert_eq!(page.name, "Alicia");

    // Tagged, then not: the page names the tag, with its folders.
    assert!(page.tags.is_empty());
    let tags = async || {
        let page = copy.person_page("photos", "alice").await.unwrap().unwrap();
        (page.tags.into_iter())
            .map(|tag| (tag.name, tag.detail))
            .collect::<Vec<_>>()
    };
    (copy.add_person_tag("photos", "alice", "cats").await).unwrap();
    assert_eq!(
        tags().await,
        [("cats".to_owned(), Some("/cats".to_owned()))]
    );
    // The people's list groups them by it, and knows how many medias they are in.
    let shelf = copy.people_shelf("photos").await.unwrap();
    let list = shelf.list("alicia", PeopleGrouping::Tag);
    let [group] = &list.groups[..] else {
        panic!("one group: {list:?}");
    };
    assert_eq!(group.name, "cats");
    assert_eq!(shelf.people()[group.people[0]].id, "alice");
    assert_eq!(shelf.medias(group.people[0]), 1);
    (copy.remove_person_tag("photos", "alice", "cats").await).unwrap();
    assert!(tags().await.is_empty());
}

/// The server and the copy order an encrypted library's items by names they cannot read.
#[tokio::test]
async fn an_encrypted_library_s_people_and_tags_come_by_their_names() {
    use crate::app::people::PeopleGrouping;
    let dir = TempDir::new();
    let key = redseat_crypto::derive_text_key("secret");
    let names = ["Alice", "bob", "Carol", "dave", "Erin", "Zoe"];
    let encrypted = |name: &str| {
        json!({"id": name, "name": redseat_crypto::encrypt_text(&key, name).unwrap(),
            "path": "/", "posterv": 0, "modified": 10, "added": 10, "generated": false})
    };
    let mut library = sample_library("vault");
    library.info["crypt"] = json!(true);
    library.medias.clear();
    library.people = names.map(encrypted).to_vec();
    library.tags = names.map(encrypted).to_vec();
    let fake = FakeServer::new(vec![library]);
    let (copy, _) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "vault").await;
    (copy.mirror().set_passphrase("vault", "secret").await).unwrap();

    let people = copy.people("vault").await.unwrap();
    assert_eq!(people.iter().map(|p| &p.name).collect::<Vec<_>>(), names);
    let tags = copy.tags("vault").await.unwrap();
    assert_eq!(tags.iter().map(|t| &t.name).collect::<Vec<_>>(), names);
    let shelf = copy.people_shelf("vault").await.unwrap();
    let list = shelf.list("", PeopleGrouping::None);
    let shown = (list.groups[0].people.iter()).map(|place| &shelf.people()[*place].name);
    assert_eq!(shown.collect::<Vec<_>>(), names);
}

/// Locked again, the names kept go, the screens are told, and a list read meanwhile
/// is not served once unlocked.
#[tokio::test]
async fn a_library_locked_again_reads_encrypted_and_tells_its_screens() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![vault("vault")]);
    let (copy, changes) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "vault").await;
    (copy.mirror().set_passphrase("vault", "secret").await).unwrap();
    let name = async || copy.media("vault", "e1").await.unwrap().unwrap().item.name;
    assert_eq!(name().await, "Holidays.jpg");
    let names = copy.names("vault").await.unwrap();
    assert_eq!(names.person("alice"), Some("Alice"));
    let revision = copy.library("vault").await.unwrap().revision;

    until("quiet", async || {
        changes.lock().unwrap().clear();
        tokio::time::sleep(BURST_WINDOW * 2).await;
        changes.lock().unwrap().is_empty()
    })
    .await;
    copy.forget_passphrase("vault");
    assert_ne!(name().await, "Holidays.jpg");
    assert!(lock(&copy.shared.names).libraries.is_empty());
    let locked = copy.names("vault").await.unwrap();
    assert_ne!(locked.person("alice"), Some("Alice"));
    until("told", async || {
        let changes = changes.lock().unwrap();
        (changes.iter()).any(|change| {
            change.library() == Some("vault")
                && change.ids(SyncKind::Medias) == Some(Ids::Many)
                && change.ids(SyncKind::People) == Some(Ids::Many)
        })
    })
    .await;
    assert!(copy.library("vault").await.unwrap().revision > revision);

    (copy.mirror().set_passphrase("vault", "secret").await).unwrap();
    let names = copy.names("vault").await.unwrap();
    assert_eq!(names.person("alice"), Some("Alice"));
}

#[tokio::test]
async fn titles_and_tags_are_edited_from_their_forms() {
    use crate::app::edit::{MovieForm, SerieForm, TagForm};
    use crate::types::element_type::ElementType;
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![catalog_library("shows")]);
    let (copy, _) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "lib").await;

    let film = copy.movie("lib", "film").await.unwrap().unwrap().item;
    let form = MovieForm {
        year: "1927".into(),
        ..MovieForm::new(&film)
    };
    (copy.update_movie("lib", "film", form.change(&film)).await).unwrap();
    let film = copy.movie("lib", "film").await.unwrap().unwrap().item;
    assert_eq!(film.year, Some(1927));

    let show = copy.serie("lib", "show").await.unwrap().unwrap().item;
    let form = SerieForm {
        name: "Renamed".into(),
        ..SerieForm::new(&show)
    };
    (copy.update_serie("lib", "show", form.change(&show)).await).unwrap();
    let show = copy.serie("lib", "show").await.unwrap().unwrap().item;
    assert_eq!(show.name, "Renamed");

    let tag = async |id: &str| {
        let tags = copy.tags("lib").await.unwrap();
        tags.into_iter().find(|tag| tag.id == id).unwrap()
    };
    let cats = tag("cats").await;
    let form = TagForm {
        name: "Felines".into(),
        ..TagForm::new(&cats)
    };
    (copy.update_tag("lib", "cats", form.change(&cats)).await).unwrap();
    assert_eq!(tag("cats").await.name, "Felines");
    let under_itself = TagForm {
        parent: Some("cats".into()),
        ..TagForm::new(&tag("animals").await)
    };
    let change = under_itself.change(&tag("animals").await);
    assert!(copy.update_tag("lib", "animals", change).await.is_err());

    (copy
        .remove_title("lib", &ElementType::Serie, "show", false)
        .await)
        .unwrap();
    assert_eq!(copy.serie("lib", "show").await.unwrap(), None);
    let person = copy.remove_title("lib", &ElementType::Person, "alice", false);
    assert!(person.await.is_err(), "not a title");
}

#[tokio::test]
async fn a_refused_token_asks_the_app_to_connect_again() {
    use std::sync::atomic::Ordering;
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    fake.refuse.store(true, Ordering::SeqCst);
    connect(&copy, &fake);
    until("the token refused", async || {
        matches!(copy.reach(), Reach::Offline { retry: true, .. })
    })
    .await;

    // Signed in again: the app connects again.
    fake.refuse.store(false, Ordering::SeqCst);
    connect(&copy, &fake);
    until("connected", async || copy.reach() == Reach::Connected).await;
    assert_eq!(synced(&copy, "photos").await.count, 3);
}

/// A connector giving the server `current` holds, counting its calls; it fails while
/// `failing` is above 0 (one less each call).
#[allow(clippy::type_complexity)]
fn counting_connector(
    current: &Arc<Mutex<Arc<FakeServer>>>,
    failing: usize,
) -> (
    impl Fn() -> futures_util::future::Ready<std::result::Result<ServerApi, String>>
    + Send
    + Sync
    + 'static,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::sync::atomic::Ordering;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let current = Arc::clone(current);
    let connector = move || {
        let call = counted.fetch_add(1, Ordering::SeqCst);
        futures_util::future::ready(if call < failing {
            Err("no address".to_owned())
        } else {
            Ok(server_api(Arc::clone(&current.lock().unwrap())))
        })
    };
    (connector, calls)
}

#[tokio::test]
async fn a_failed_connector_is_asked_again_until_it_connects() {
    use std::sync::atomic::Ordering;
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    let (connector, calls) = counting_connector(&Arc::new(Mutex::new(fake)), 2);
    copy.connect_with(connector);
    until("the copy retries by itself", async || {
        matches!(copy.reach(), Reach::Offline { retry: false, .. })
    })
    .await;
    until("connected", async || copy.reach() == Reach::Connected).await;
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(synced(&copy, "photos").await.count, 3);
}

#[tokio::test]
async fn a_broken_connection_moves_to_the_new_address_the_connector_gives() {
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let moved = FakeServer::new(vec![sample_library("photos")]);
    *moved.base_url.lock().unwrap() = Some("http://moved.test".into());
    let (copy, _) = open(&dir).await;
    let current = Arc::new(Mutex::new(Arc::clone(&fake)));
    let (connector, _) = counting_connector(&current, 0);
    copy.connect_with(connector);
    synced(&copy, "photos").await;
    until("the base read", async || {
        copy.base()
            .is_some_and(|base| base.url == "http://fake.test")
    })
    .await;

    // The server's address changed: the old one is gone.
    *current.lock().unwrap() = Arc::clone(&moved);
    fake.go_down();
    until("moved to the new address", async || {
        copy.base()
            .is_some_and(|base| base.url == "http://moved.test")
            && copy.reach() == Reach::Connected
    })
    .await;
    assert!(moved.has_event_stream());
}

#[tokio::test]
async fn a_broken_connection_at_the_same_address_is_left_to_the_mirror() {
    use std::sync::atomic::Ordering;
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    // Another server at the same address: never connected to.
    let other = FakeServer::new(vec![sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    let current = Arc::new(Mutex::new(Arc::clone(&fake)));
    let (connector, calls) = counting_connector(&current, 0);
    copy.connect_with(connector);
    synced(&copy, "photos").await;

    *current.lock().unwrap() = Arc::clone(&other);
    fake.go_down();
    until("the connector asked twice more", async || {
        calls.load(Ordering::SeqCst) >= 3
    })
    .await;
    assert!(other.requests().is_empty() && !other.has_event_stream());
    assert!(matches!(copy.reach(), Reach::Offline { retry: false, .. }));

    // Back up: the mirror reconnects by itself.
    fake.down.store(false, Ordering::SeqCst);
    until("connected again", async || copy.reach() == Reach::Connected).await;
    assert!(other.requests().is_empty());
}

#[tokio::test]
async fn a_refused_token_stops_the_connectors_retries() {
    use std::sync::atomic::Ordering;
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    fake.refuse.store(true, Ordering::SeqCst);
    let (copy, _) = open(&dir).await;
    let (connector, calls) = counting_connector(&Arc::new(Mutex::new(fake)), 0);
    copy.connect_with(connector);
    until("the token refused", async || {
        matches!(copy.reach(), Reach::Offline { retry: true, .. })
    })
    .await;
    // Longer than the longest delay, twice.
    tokio::time::sleep(MAX_RECONNECT_DELAY * 2 + RECONNECT_DELAY).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(matches!(copy.reach(), Reach::Offline { retry: true, .. }));
}

#[tokio::test]
async fn a_token_refused_while_the_connector_runs_stays_refused() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let moved = FakeServer::new(vec![sample_library("photos")]);
    *moved.base_url.lock().unwrap() = Some("http://moved.test".into());
    let (copy, _) = open(&dir).await;
    // The first call connects to `fake`; the next ones wait for `gate`, then give
    // `moved`, at another address.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let connector = {
        let (fake, moved, gate, calls) = (
            Arc::clone(&fake),
            Arc::clone(&moved),
            Arc::clone(&gate),
            Arc::clone(&calls),
        );
        move || {
            let call = calls.fetch_add(1, Ordering::SeqCst);
            let (fake, moved, gate) = (Arc::clone(&fake), Arc::clone(&moved), Arc::clone(&gate));
            async move {
                if call == 0 {
                    return Ok::<_, String>(server_api(fake));
                }
                let _permit = gate.acquire().await.map_err(|e| e.to_string())?;
                Ok(server_api(moved))
            }
        }
    };
    copy.connect_with(connector);
    synced(&copy, "photos").await;

    // The connection breaks: the connector is asked, and waits.
    fake.go_down();
    until("the connector asked again", async || {
        calls.load(Ordering::SeqCst) >= 2
    })
    .await;
    // Meanwhile the server comes back and refuses the token.
    fake.refuse.store(true, Ordering::SeqCst);
    fake.down.store(false, Ordering::SeqCst);
    until("the token refused", async || {
        matches!(copy.reach(), Reach::Offline { retry: true, .. })
    })
    .await;

    // The connector's answer, at another address, comes after: it changes nothing.
    gate.add_permits(10);
    tokio::time::sleep(MAX_RECONNECT_DELAY * 2 + RECONNECT_DELAY).await;
    assert!(matches!(copy.reach(), Reach::Offline { retry: true, .. }));
    assert!(moved.requests().is_empty() && !moved.has_event_stream());
}

#[tokio::test]
async fn a_disconnect_stops_the_connectors_retries() {
    use std::sync::atomic::Ordering;
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    let (connector, calls) = counting_connector(&Arc::new(Mutex::new(fake)), usize::MAX);
    copy.connect_with(connector);
    until("asked again", async || calls.load(Ordering::SeqCst) >= 2).await;
    copy.disconnect();
    let asked = calls.load(Ordering::SeqCst);
    tokio::time::sleep(MAX_RECONNECT_DELAY * 2 + RECONNECT_DELAY).await;
    assert_eq!(calls.load(Ordering::SeqCst), asked);
    assert_eq!(copy.reach(), Reach::Disconnected);

    // Dropping the copy stops them too.
    let (copy, _) = open(&TempDir::new()).await;
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (connector, calls) = counting_connector(&Arc::new(Mutex::new(fake)), usize::MAX);
    copy.connect_with(connector);
    until("asked again", async || calls.load(Ordering::SeqCst) >= 2).await;
    drop(copy);
    let asked = calls.load(Ordering::SeqCst);
    tokio::time::sleep(MAX_RECONNECT_DELAY * 2 + RECONNECT_DELAY).await;
    assert_eq!(calls.load(Ordering::SeqCst), asked);
}

#[tokio::test]
async fn a_closed_copy_stops_and_never_connects_again() {
    use std::sync::atomic::Ordering;
    let dir = TempDir::new();
    let fake = FakeServer::new(vec![sample_library("photos")]);
    let (copy, changes) = open(&dir).await;
    let (connector, calls) = counting_connector(&Arc::new(Mutex::new(Arc::clone(&fake))), 1);
    copy.connect_with(connector);
    until("asked again", async || calls.load(Ordering::SeqCst) >= 2).await;
    synced(&copy, "photos").await;

    copy.close().await;
    assert_eq!(copy.reach(), Reach::Disconnected);
    assert!(!copy.mirror().is_connected());
    let told = changes.lock().unwrap().len();
    let asked = calls.load(Ordering::SeqCst);
    // Neither a new connection nor the retries, and nothing told: a task that still
    // tells a change after close (here, a disconnect's) is silenced.
    connect(&copy, &fake);
    copy.disconnect();
    fake.go_down();
    tokio::time::sleep(MAX_RECONNECT_DELAY * 2 + RECONNECT_DELAY).await;
    assert_eq!(copy.reach(), Reach::Disconnected);
    assert_eq!(calls.load(Ordering::SeqCst), asked);
    assert_eq!(changes.lock().unwrap().len(), told, "no change told");
    let error = copy.count("photos", &grid_query()).await.unwrap_err();
    assert_eq!(error.kind(), crate::ErrorKind::Storage);
    copy.close().await;

    let path = dir.0.join("server").join("mirror.db");
    Mirror::delete_local_data(&path).await.unwrap();
    assert!(!path.exists());
}

#[test]
fn a_librarys_sync_reads_as_its_ui_shows_it() {
    use crate::mirror::SyncProgress;
    let progress = |kind, total| {
        LibrarySyncState::Syncing(SyncProgress {
            library: "l".into(),
            kind,
            fetched: 50,
            total: Some(total),
            full: false,
        })
    };
    assert_eq!(LibrarySync::new(None, false), LibrarySync::Idle);
    assert_eq!(
        LibrarySync::new(Some(&LibrarySyncState::Queued), true),
        LibrarySync::Queued
    );
    assert_eq!(
        LibrarySync::new(Some(&LibrarySyncState::Synced(7)), true),
        LibrarySync::Synced { at: 7 }
    );
    assert_eq!(
        LibrarySync::new(Some(&LibrarySyncState::Failed("down".into())), true),
        LibrarySync::Failed {
            reason: "down".into()
        }
    );
    // A small sync of a library copied once shows it; a first one or a big one copies.
    let small = progress(SyncKind::Medias, 100);
    assert_eq!(
        LibrarySync::new(Some(&small), true),
        LibrarySync::Syncing {
            detail: "Syncing medias: 50 of 100".into(),
            percent: Some(50.),
            copying: false,
        }
    );
    assert!(matches!(
        LibrarySync::new(Some(&small), false),
        LibrarySync::Syncing { copying: true, .. }
    ));
    let big = progress(SyncKind::Medias, BIG_SYNC + 1);
    assert!(matches!(
        LibrarySync::new(Some(&big), true),
        LibrarySync::Syncing { copying: true, .. }
    ));
    let tags = progress(SyncKind::Tags, BIG_SYNC + 1);
    assert!(matches!(
        LibrarySync::new(Some(&tags), true),
        LibrarySync::Syncing { copying: false, .. }
    ));
}

#[tokio::test]
async fn library_statuses_tell_each_librarys_sync_in_the_sidebars_order() {
    let dir = TempDir::new();
    let mut films = sample_library("films");
    films.info["type"] = json!("movies");
    films.info["name"] = json!("Films");
    let fake = FakeServer::new(vec![films, sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    assert!(copy.library_statuses().await.unwrap().is_empty());

    // The films' first sync stays under way; the photos sync.
    *fake.gated.lock().unwrap() = Some("films".into());
    let gate = fake.gate.lock().await;
    connect(&copy, &fake);
    until("the photos synced, the films syncing", async || {
        let status = copy.mirror().status();
        matches!(
            status.libraries.get("photos"),
            Some(LibrarySyncState::Synced(_))
        ) && matches!(
            status.libraries.get("films"),
            Some(LibrarySyncState::Syncing(_))
        )
    })
    .await;
    let statuses = copy.library_statuses().await.unwrap();
    let ids: Vec<&str> = statuses.iter().map(|s| s.library.id.as_str()).collect();
    assert_eq!(ids, ["photos", "films"], "photos first");
    let photos = &statuses[0];
    assert!(matches!(photos.sync, LibrarySync::Synced { at } if at > 0));
    assert!(photos.synced_once);
    assert_eq!(photos.library.kind, LibraryKind::Photos);
    let films = &statuses[1];
    assert_eq!(
        films.library,
        LibrarySummary {
            id: "films".into(),
            name: "Films".into(),
            kind: LibraryKind::Movies,
            crypt: false,
            hidden: false,
        }
    );
    assert!(!films.synced_once);
    assert!(
        matches!(&films.sync, LibrarySync::Syncing { copying: true, detail, .. } if !detail.is_empty()),
        "{:?}",
        films.sync
    );
    assert_eq!(
        copy.library_status("films").await.unwrap().as_ref(),
        Some(films)
    );
    assert_eq!(copy.library_status("nope").await.unwrap(), None);

    drop(gate);
    until("the films synced", async || {
        copy.library_status("films")
            .await
            .unwrap()
            .is_some_and(|s| s.synced_once && matches!(s.sync, LibrarySync::Synced { .. }))
    })
    .await;
}

#[tokio::test]
async fn a_catalog_is_kept_until_what_it_reads_changes() {
    use crate::app::catalog::{Playable, TitleSort, WatchedFilter};
    use crate::mirror::tests::sync_again;

    let dir = TempDir::new();
    let mut movies = sample_library("movies");
    movies.info["type"] = json!("movies");
    let fake = FakeServer::new(vec![movies, sample_library("photos")]);
    let (copy, _) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "movies").await;
    synced(&copy, "photos").await;
    copy.mirror().wait_idle().await;

    let first = copy.catalog("movies").await.unwrap().unwrap();
    let second = copy.catalog("movies").await.unwrap().unwrap();
    assert!(second.same_titles(&first), "kept");
    assert!(second.now() >= first.now(), "applied now");

    // Another library, or a kind it does not read: kept.
    fake.edit("photos", |library| {
        library.medias.push(media("m4", 400, json!({})));
    });
    sync_again(copy.mirror(), "photos").await;
    let people = copy.mirror().write_count("movies", &[SyncKind::People]);
    fake.edit("movies", |library| {
        library.people[0]["name"] = json!("Alicia");
        library.people[0]["modified"] = json!(500);
    });
    sync_again(copy.mirror(), "movies").await;
    assert!(copy.mirror().write_count("movies", &[SyncKind::People]) > people);
    let kept = copy.catalog("movies").await.unwrap().unwrap();
    assert!(kept.same_titles(&first), "nothing it reads changed");

    // The user's change: read again at once, with it.
    let film = Playable::Movie("film".into());
    copy.set_watched("movies", &film, true).await.unwrap();
    let watched = copy.catalog("movies").await.unwrap().unwrap();
    assert!(!watched.same_titles(&first));
    let unwatched = watched.titles(TitleSort::Name, WatchedFilter::Unwatched);
    assert!(unwatched.is_empty(), "{unwatched:?}");

    // The server's change, by a sync.
    fake.edit("movies", |library| {
        library.movies[0]["name"] = json!("Film Two");
        library.movies[0]["modified"] = json!(600);
    });
    sync_again(copy.mirror(), "movies").await;
    let renamed = copy.catalog("movies").await.unwrap().unwrap();
    assert!(!renamed.same_titles(&watched));
    let titles = renamed.titles(TitleSort::Name, WatchedFilter::All);
    assert_eq!(titles[0].title.name, "Film Two");
    assert!(
        copy.catalog("movies")
            .await
            .unwrap()
            .unwrap()
            .same_titles(&renamed)
    );
}

#[test]
fn a_catalog_read_overtaken_by_a_write_is_not_kept() {
    use crate::app::catalog::{Catalog, CatalogCache};
    use crate::mirror::FileLinks;

    let catalog = Catalog::movies(Vec::new(), &[], FileLinks::default(), 0);
    let mut cache = CatalogCache::default();
    // A write came while it was read.
    cache.keep("movies", (1, 2), false, &catalog);
    assert!(cache.get("movies", 1, false).is_none());
    assert!(cache.get("movies", 2, false).is_none());
    cache.keep("movies", (2, 2), false, &catalog);
    assert!(cache.get("movies", 2, false).unwrap().same_titles(&catalog));
    // Unlocked since: its names were read encrypted.
    assert!(cache.get("movies", 2, true).is_none());
    // Another write: read again.
    assert!(cache.get("movies", 3, false).is_none());
}

#[tokio::test]
async fn each_connection_reads_again_once_what_the_user_watched() {
    use crate::app::catalog::{Catalog, TitleSort, WatchedFilter};
    use crate::mirror::tests::sync_again;
    use crate::types::movie::Movie;

    let dir = TempDir::new();
    let mut movies = sample_library("movies");
    movies.info["type"] = json!("movies");
    // A movie added later: the film is behind the watermark, as on a real server.
    let later = Movie {
        id: "later".into(),
        name: "Later".into(),
        modified: 50,
        ..Default::default()
    };
    movies.movies.push(serde_json::to_value(later).unwrap());
    let fake = FakeServer::new(vec![movies, sample_library("photos")]);
    // The movies read in full: a first sync, or a refresh (a sync from a watermark
    // asks with `after`).
    let full_reads = || {
        (fake.requests().iter())
            .filter(|r| r.path.ends_with("/movies/movies"))
            .filter(|r| !r.query.iter().any(|(key, _)| key == "after"))
            .count()
    };
    let (copy, changes) = open(&dir).await;
    connect(&copy, &fake);
    synced(&copy, "movies").await;
    copy.mirror().wait_idle().await;
    assert_eq!(full_reads(), 1, "the first sync read them all: no refresh");
    // The first sync's burst told: the refresh's change is not merged into it.
    until_told(&changes, "movies").await;
    let unwatched = |catalog: &Catalog| {
        (catalog
            .titles(TitleSort::Name, WatchedFilter::Unwatched)
            .into_iter())
        .map(|tile| tile.title.id)
        .collect::<Vec<_>>()
    };
    let before = copy.catalog("movies").await.unwrap().unwrap();
    assert_eq!(unwatched(&before), ["film", "later"]);

    // Watched on another device: the server keeps it per user, `modified` stays, so
    // a sync does not bring it.
    fake.edit("movies", |library| {
        library.movies[0]["watched"] = json!(1234);
        library.movies[0]["progress"] = json!(5000);
    });
    sync_again(copy.mirror(), "movies").await;
    copy.mirror().wait_idle().await;
    let film = copy.movie("movies", "film").await.unwrap().unwrap().item;
    assert_eq!(film.watched, None);
    assert_eq!(full_reads(), 1);

    // Connected again: read again after the catch-up, told as a change of its movies.
    copy.disconnect();
    changes.lock().unwrap().clear();
    connect(&copy, &fake);
    until("the film watched", async || {
        let film = copy.movie("movies", "film").await.unwrap().unwrap().item;
        film.watched == Some(1234)
    })
    .await;
    until("its change told", async || {
        (changes.lock().unwrap().iter()).any(|change| {
            change.library() == Some("movies")
                && matches!(change.ids(SyncKind::Movies), Some(Ids::Listed(ids)) if ids.updated.contains("film"))
        })
    })
    .await;
    let after = copy.catalog("movies").await.unwrap().unwrap();
    assert_eq!(unwatched(&after), ["later"]);
    copy.mirror().wait_idle().await;
    assert_eq!(full_reads(), 2, "once");

    // Synced again on the same connection: not read again.
    sync_again(copy.mirror(), "movies").await;
    copy.mirror().wait_idle().await;
    assert_eq!(full_reads(), 2);
}
