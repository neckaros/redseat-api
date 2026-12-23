//! Downloads against the mirror's fake server.

mod queue;
mod storage;

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::{
    CHUNK, CopyState, Downloads, DownloadsEvent, OfflineId, OfflineSource, OfflineState,
    TransferEvent, TransferJob, TransferOutcome, file_name,
};
use crate::app::ServerCopy;
use crate::app::catalog::Playable;
use crate::client::{ClientOptions, RedseatClient, ServerTokenSource};
use crate::cloud::ServerToken;
use crate::mirror::MirrorOptions;
use crate::mirror::tests::{FakeLibrary, FakeServer, TempDir, sample_library, server_api, until};
use crate::server::ServerApi;
use crate::transport::{Request, Transport as _};
use crate::types::media::Media;
use crate::{Error, ErrorKind};

/// A file of `len` bytes that tells its bytes apart.
fn bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

struct Setup {
    dir: TempDir,
    fake: Arc<FakeServer>,
    copy: ServerCopy,
    events: Arc<Mutex<Vec<DownloadsEvent>>>,
}

impl Setup {
    /// A copy of the sample library, synced, its media `m3` (of the movie `film`)
    /// served as `file`.
    async fn new(file: Vec<u8>) -> Setup {
        Setup::of(sample_library("photos"), [("m3", file)].into()).await
    }

    /// A copy of `library` ("photos"), synced, its medias' files served.
    async fn of(library: FakeLibrary, files: HashMap<&str, Vec<u8>>) -> Setup {
        let dir = TempDir::new();
        let medias = library.medias.len() as u64;
        let fake = FakeServer::new(vec![library]);
        for (media, file) in files {
            fake.files.lock().unwrap().insert(media.to_owned(), file);
        }
        let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
            .await
            .unwrap();
        let setup = Setup {
            dir,
            fake,
            copy,
            events: Arc::default(),
        };
        setup.connect();
        until("synced", async || {
            let query = Default::default();
            setup.copy.count("photos", &query).await.unwrap() == medias
        })
        .await;
        setup
    }

    fn connect(&self) {
        let fake = Arc::clone(&self.fake);
        self.copy
            .connect(async move { Ok::<_, Error>(server_api(fake)) });
    }

    async fn downloads(&self) -> Downloads {
        let events = Arc::clone(&self.events);
        Downloads::open(self.copy.clone(), self.folder(), move |event| {
            events.lock().unwrap().push(event)
        })
        .await
        .unwrap()
    }

    async fn native_downloads(&self) -> (Downloads, Arc<Mutex<Vec<TransferEvent>>>) {
        let events = Arc::clone(&self.events);
        let transfers: Arc<Mutex<Vec<TransferEvent>>> = Arc::default();
        let captured = Arc::clone(&transfers);
        let downloads = Downloads::open_native(
            self.copy.clone(),
            self.folder(),
            move |event| events.lock().unwrap().push(event),
            move |event| captured.lock().unwrap().push(event),
        )
        .await
        .unwrap();
        (downloads, transfers)
    }

    fn folder(&self) -> PathBuf {
        self.dir.0.join("downloads")
    }

    async fn media(&self) -> Media {
        self.copy.media("photos", "m3").await.unwrap().unwrap().item
    }
}

fn film() -> Playable {
    Playable::Movie("film".into())
}

async fn available(downloads: &Downloads, id: &OfflineId) {
    until("available", async || {
        downloads
            .offline_file(&id.library, &id.media)
            .is_some_and(|f| f.state == OfflineState::Available)
    })
    .await;
}

#[tokio::test]
async fn keeps_a_file_offline_by_ranges_and_plays_it() {
    let file = bytes(2 * CHUNK as usize + 1000);
    let setup = Setup::new(file.clone()).await;
    let downloads = setup.downloads().await;
    let media = setup.media().await;
    downloads.keep_offline("photos", &media, &film()).unwrap();
    let id = OfflineId::new("photos", "m3");
    available(&downloads, &id).await;

    let kept = downloads.offline_file("photos", "m3").unwrap();
    assert_eq!(kept.total, Some(file.len() as u64));
    assert_eq!(kept.received, file.len() as u64);
    assert_eq!(kept.status(), "16 MB · Available offline");
    assert_eq!(downloads.offline_files_of("photos", &film()), vec![kept]);
    // Three ranges of a chunk each.
    assert_eq!(setup.fake.ranges.lock().unwrap().len(), 3);
    until("told", async || {
        let events = setup.events.lock().unwrap().clone();
        events.contains(&DownloadsEvent::Available(id.clone()))
    })
    .await;

    let Some(OfflineSource::File(path)) = downloads.source("photos", "m3").await.unwrap() else {
        panic!("a plain file");
    };
    assert_eq!(std::fs::read(&path).unwrap(), file);

    let page = downloads.page().await.unwrap();
    assert_eq!(page.available.len(), 1);
    let row = &page.available[0];
    assert_eq!(
        (row.title.as_str(), row.file_name.as_str()),
        ("Film", "m3.jpg")
    );
    assert!(row.movie.is_some());
    assert_eq!(page.summary.as_deref(), Some("1 movie · 16 MB"));

    // Removed: its file is gone, the media stays in the library.
    downloads.remove(&id).await.unwrap();
    assert!(!path.exists());
    assert!(downloads.offline_files().is_empty());
    assert!(downloads.source("photos", "m3").await.unwrap().is_none());
    assert!(setup.copy.media("photos", "m3").await.unwrap().is_some());
}

#[tokio::test]
async fn waits_for_the_server_then_goes_on_where_it_stopped() {
    let file = bytes(CHUNK as usize + 500);
    let setup = Setup::new(file.clone()).await;
    setup.copy.disconnect();
    let media = setup.media().await;
    {
        let downloads = setup.downloads().await;
        downloads.keep_offline("photos", &media, &film()).unwrap();
        let kept = downloads.offline_file("photos", "m3").unwrap();
        assert_eq!(kept.state, OfflineState::Queued);
        assert_eq!(kept.status(), "Waiting to download");
    }
    // The app closed with part of the file written.
    let part = setup
        .folder()
        .join("files")
        .join(file_name("photos", &media, false));
    std::fs::write(&part, &file[..1000]).unwrap();

    let downloads = setup.downloads().await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().received,
        1000
    );
    setup.connect();
    available(&downloads, &OfflineId::new("photos", "m3")).await;
    assert_eq!(std::fs::read(&part).unwrap(), file);
    let ranges = setup.fake.ranges.lock().unwrap().clone();
    assert_eq!(ranges[0], format!("bytes=1000-{}", 1000 + CHUNK - 1));
}

#[tokio::test]
async fn a_paused_download_resumes_and_a_missing_file_says_so() {
    let file = bytes(3000);
    let setup = Setup::new(file.clone()).await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    setup.copy.disconnect();
    let downloads = setup.downloads().await;
    downloads.keep_offline("photos", &media, &film()).unwrap();
    downloads.pause(&id);
    let paused = downloads.offline_file("photos", "m3").unwrap();
    assert_eq!(
        (paused.status(), paused.state),
        ("Paused".into(), OfflineState::Paused)
    );
    // Paused, the connection does not start it.
    setup.connect();
    until("connected", async || setup.copy.api().is_some()).await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Paused
    );
    downloads.resume(&id).unwrap();
    available(&downloads, &id).await;

    // Its file removed behind the app's back: missing, and kept again on demand.
    let path = (setup.folder().join("files")).join(file_name("photos", &media, false));
    std::fs::remove_file(&path).unwrap();
    assert!(downloads.source("photos", "m3").await.unwrap().is_none());
    let missing = downloads.offline_file("photos", "m3").unwrap();
    assert_eq!(missing.state, OfflineState::Missing);
    assert_eq!(missing.status(), "File missing · Download again");
    let page = downloads.page().await.unwrap();
    assert_eq!((page.attention.len(), page.available.len()), (1, 0));
    downloads.keep_offline("photos", &media, &film()).unwrap();
    available(&downloads, &id).await;
    assert_eq!(std::fs::read(&path).unwrap(), file);
}

#[tokio::test]
async fn saves_a_copy_where_the_user_chose() {
    let file = bytes(5000);
    let setup = Setup::new(file.clone()).await;
    let downloads = setup.downloads().await;
    let media = setup.media().await;
    let target = setup.dir.0.join("Saved film.jpg");
    std::fs::write(&target, b"replaced once saved").unwrap();
    let id = downloads
        .save_copy("photos", &media, target.clone())
        .unwrap();
    until("saved", async || {
        downloads
            .copies()
            .first()
            .is_some_and(|c| c.state == CopyState::Saved)
    })
    .await;
    assert_eq!(std::fs::read(&target).unwrap(), file);
    // No partial file left.
    let leftovers: Vec<_> = std::fs::read_dir(&setup.dir.0)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
        .collect();
    assert!(leftovers.is_empty());
    let copy = downloads.copies()[0].clone();
    assert_eq!(
        (copy.id, copy.received, copy.status()),
        (id, 5000, "4.9 KB".into())
    );
    let ended = setup
        .events
        .lock()
        .unwrap()
        .iter()
        .any(|event| matches!(event, DownloadsEvent::CopyEnded(ended) if ended.id == id));
    assert!(ended);

    // Kept between runs, and forgotten on demand.
    drop(downloads);
    let downloads = setup.downloads().await;
    assert_eq!(downloads.copies().len(), 1);
    downloads.clear_copies();
    assert!(downloads.copies().is_empty());

    // Offline, a copy cannot start.
    setup.copy.disconnect();
    assert!(downloads.save_copy("photos", &media, target).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn plays_and_removes_from_a_thread_outside_tokio() {
    let file = bytes(3000);
    let setup = Setup::new(file.clone()).await;
    let downloads = setup.downloads().await;
    let media = setup.media().await;
    downloads.keep_offline("photos", &media, &film()).unwrap();
    let id = OfflineId::new("photos", "m3");
    available(&downloads, &id).await;
    let path = (setup.folder().join("files")).join(file_name("photos", &media, false));

    // An app's UI thread: no tokio runtime there.
    let app = downloads.clone();
    let thread = std::thread::spawn(move || {
        crate::mirror::runtime::tests::block_on(async move {
            let played = app.source("photos", "m3").await.unwrap().is_some();
            app.remove(&OfflineId::new("photos", "m3")).await.unwrap();
            played
        })
    });
    let played = tokio::task::spawn_blocking(move || thread.join().unwrap())
        .await
        .unwrap();
    assert!(played);
    assert!(!path.exists());
    assert!(downloads.offline_files().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_that_cannot_start_says_so() {
    let setup = Setup::new(bytes(100)).await;
    let downloads = setup.downloads().await;
    let media = setup.media().await;
    // A folder that does not exist: its partial file fails at once.
    let target = setup.dir.0.join("missing").join("film.jpg");
    for _ in 0..20 {
        downloads
            .save_copy("photos", &media, target.clone())
            .unwrap();
    }
    until("ended", async || {
        !downloads.is_saving("m3") && !downloads.busy()
    })
    .await;
    let copies = downloads.copies();
    assert_eq!(copies.len(), 20);
    assert!(
        copies
            .iter()
            .all(|c| matches!(c.state, CopyState::Failed(_)))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn paused_and_resumed_at_once_the_file_stays_whole() {
    let file = bytes(4 * CHUNK as usize + 1000);
    let setup = Setup::new(file.clone()).await;
    let downloads = setup.downloads().await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    downloads.keep_offline("photos", &media, &film()).unwrap();
    // Each time a part lands, while its write may still run.
    let mut seen = 0;
    while let Some(kept) = downloads.offline_file("photos", "m3")
        && kept.state != OfflineState::Available
    {
        if kept.received != seen {
            seen = kept.received;
            downloads.pause(&id);
            downloads.resume(&id).unwrap();
        }
        tokio::task::yield_now().await;
    }
    available(&downloads, &id).await;
    let Some(OfflineSource::File(path)) = downloads.source("photos", "m3").await.unwrap() else {
        panic!("a plain file");
    };
    assert!(std::fs::read(&path).unwrap() == file, "the file is whole");
}

#[tokio::test]
async fn a_file_that_cannot_be_removed_stays_listed() {
    let file = bytes(3000);
    let setup = Setup::new(file).await;
    let downloads = setup.downloads().await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    downloads.keep_offline("photos", &media, &film()).unwrap();
    available(&downloads, &id).await;

    // A folder in its place cannot be removed as a file.
    let path = (setup.folder().join("files")).join(file_name("photos", &media, false));
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("inside"), b"x").unwrap();
    assert!(downloads.remove(&id).await.is_err());
    assert!(
        downloads.offline_file("photos", "m3").is_some(),
        "still listed"
    );

    // Once it can be, removed.
    std::fs::remove_dir_all(&path).unwrap();
    downloads.remove(&id).await.unwrap();
    assert!(downloads.offline_files().is_empty());
}

#[tokio::test]
async fn a_file_longer_than_the_servers_downloads_again() {
    let setup = Setup::new(bytes(3000)).await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    let path = (setup.folder().join("files")).join(file_name("photos", &media, false));
    {
        let downloads = setup.downloads().await;
        downloads.keep_offline("photos", &media, &film()).unwrap();
        available(&downloads, &id).await;
    }
    // Grown behind the app's back: missing once reopened, kept again on demand.
    std::fs::write(&path, bytes(3500)).unwrap();
    let downloads = setup.downloads().await;
    let missing = downloads.offline_file("photos", "m3").unwrap();
    assert_eq!(missing.state, OfflineState::Missing);
    downloads.keep_offline("photos", &media, &film()).unwrap();
    available(&downloads, &id).await;
    assert!(
        std::fs::read(&path).unwrap() == bytes(3000),
        "the server's file"
    );
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().total,
        Some(3000)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_listener_hears_on_the_runtime_whoever_calls() {
    let setup = Setup::new(bytes(3000)).await;
    let media = setup.media().await;
    let (heard, outside) = (Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
    let downloads = {
        let (heard, outside) = (Arc::clone(&heard), Arc::clone(&outside));
        Downloads::open(setup.copy.clone(), setup.folder(), move |_| {
            *heard.lock().unwrap() += 1;
            if tokio::runtime::Handle::try_current().is_err() {
                *outside.lock().unwrap() += 1;
            }
        })
        .await
        .unwrap()
    };
    let id = OfflineId::new("photos", "m3");
    // From a thread of the app's, outside tokio.
    let calling = downloads.clone();
    std::thread::spawn(move || {
        calling.keep_offline("photos", &media, &film()).unwrap();
        calling.pause(&id);
        calling.resume(&id).unwrap();
    })
    .join()
    .unwrap();
    until("heard", async || *heard.lock().unwrap() >= 3).await;
    assert_eq!(*outside.lock().unwrap(), 0, "always on the runtime");
}

#[tokio::test]
async fn a_download_cut_by_the_network_goes_on_by_itself() {
    let file = bytes(2 * CHUNK as usize + 100);
    let setup = Setup::new(file.clone()).await;
    let downloads = setup.downloads().await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    // Its first part lost, the copy still connected.
    *setup.fake.failing_files.lock().unwrap() = 1;
    downloads.keep_offline("photos", &media, &film()).unwrap();
    available(&downloads, &id).await;
    let path = (setup.folder().join("files")).join(file_name("photos", &media, false));
    assert!(std::fs::read(&path).unwrap() == file, "the file is whole");
}

// --- Native transfers

struct CountingSource {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl ServerTokenSource for CountingSource {
    async fn server_token(&self, server_id: &str) -> crate::Result<ServerToken> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(ServerToken {
            token: format!("{server_id}-t{n}"),
            expires: i64::MAX,
        })
    }
}

fn request_for(job: &TransferJob) -> Request {
    let parsed = url::Url::parse(&job.source.url).unwrap();
    let mut request = Request::get(parsed.path());
    for (name, value) in job.headers() {
        request = request.header(name, value);
    }
    request
}

/// Plays a native downloader: fetches `job` from `fake` starting at `job.offset`
/// (with `job.headers()`), appends the bytes to `job.path`, and reports progress.
async fn fetch_native_job(fake: &FakeServer, downloads: &Downloads, job: &TransferJob) {
    let response = fake.request(request_for(job)).await.unwrap();
    let total = match response.status {
        206 => super::content_range_total(response.header("content-range")).unwrap(),
        200 => response.body.len() as u64,
        other => panic!("unexpected status {other}"),
    };
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&job.path)
        .unwrap();
    file.write_all(&response.body).unwrap();
    let written = job.offset + response.body.len() as u64;
    downloads.transferred(&job.id, job.run, written, Some(total));
}

async fn next_start(transfers: &Arc<Mutex<Vec<TransferEvent>>>, seen: &mut usize) -> TransferJob {
    until("transfer start", async || {
        let events = transfers.lock().unwrap();
        events[*seen..]
            .iter()
            .any(|event| matches!(event, TransferEvent::Start(_)))
    })
    .await;
    let events = transfers.lock().unwrap();
    for (offset, event) in events[*seen..].iter().enumerate() {
        if let TransferEvent::Start(job) = event {
            *seen += offset + 1;
            return job.clone();
        }
    }
    unreachable!()
}

#[tokio::test]
async fn native_transfer_completes_and_becomes_available() {
    let file = bytes(6000);
    let setup = Setup::new(file.clone()).await;
    let (downloads, transfers) = setup.native_downloads().await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    let mut seen = 0;

    downloads.keep_offline("photos", &media, &film()).unwrap();
    let job = next_start(&transfers, &mut seen).await;
    assert_eq!(job.id, id);
    assert_eq!(job.offset, 0);
    assert!(job.path.is_absolute());
    assert!(job.source.url.ends_with("/libraries/photos/medias/m3"));
    assert_eq!(
        job.headers(),
        vec![("Authorization".to_owned(), job.source.authorization())]
    );
    assert_eq!(downloads.pending_transfers(), vec![job.clone()]);

    // Fetch in two chunks from the fake server and report progress.
    let parsed = url::Url::parse(&job.source.url).unwrap();
    let part1 = setup
        .fake
        .request(
            Request::get(parsed.path())
                .header("Authorization", job.source.authorization())
                .header("Range", "bytes=0-2999"),
        )
        .await
        .unwrap();
    let mut handle = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&job.path)
        .unwrap();
    handle.write_all(&part1.body).unwrap();
    downloads.transferred(&job.id, job.run, 3000, Some(6000));
    let mid = downloads.offline_file("photos", "m3").unwrap();
    assert_eq!(mid.state, OfflineState::Downloading);
    assert_eq!((mid.received, mid.total), (3000, Some(6000)));
    assert_eq!(mid.progress(), Some(0.5));

    let part2 = setup
        .fake
        .request(
            Request::get(parsed.path())
                .header("Authorization", job.source.authorization())
                .header("Range", "bytes=3000-5999"),
        )
        .await
        .unwrap();
    handle.write_all(&part2.body).unwrap();
    drop(handle);
    downloads.transferred(&job.id, job.run, 6000, Some(6000));
    downloads
        .transfer_ended(&job.id, job.run, TransferOutcome::Completed)
        .await;

    let kept = downloads.offline_file("photos", "m3").unwrap();
    assert_eq!(kept.state, OfflineState::Available);
    assert_eq!((kept.received, kept.total), (6000, Some(6000)));
    assert!(downloads.pending_transfers().is_empty());
    until("available event", async || {
        setup
            .events
            .lock()
            .unwrap()
            .contains(&DownloadsEvent::Available(id.clone()))
    })
    .await;

    let Some(OfflineSource::File(path)) = downloads.source("photos", "m3").await.unwrap() else {
        panic!("a plain file");
    };
    assert_eq!(std::fs::read(&path).unwrap(), file);
    let page = downloads.page().await.unwrap();
    assert_eq!(page.available.len(), 1);
}

#[tokio::test]
async fn native_transfer_resumes_from_offset() {
    let file = bytes(4000);
    let setup = Setup::new(file.clone()).await;
    setup.copy.disconnect();
    let media = setup.media().await;
    {
        let (downloads, _) = setup.native_downloads().await;
        downloads.keep_offline("photos", &media, &film()).unwrap();
        assert!(downloads.pending_transfers().is_empty());
    }
    // Partial file left on disk from an earlier run.
    let part = setup
        .folder()
        .join("files")
        .join(file_name("photos", &media, false));
    std::fs::write(&part, &file[..1000]).unwrap();

    let (downloads, transfers) = setup.native_downloads().await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().received,
        1000
    );
    setup.connect();
    let mut seen = 0;
    let job = next_start(&transfers, &mut seen).await;
    assert_eq!(job.offset, 1000);
    assert!(
        job.headers()
            .contains(&("Range".to_owned(), "bytes=1000-".to_owned()))
    );

    fetch_native_job(&setup.fake, &downloads, &job).await;
    downloads
        .transfer_ended(&job.id, job.run, TransferOutcome::Completed)
        .await;

    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Available
    );
    assert_eq!(std::fs::read(&part).unwrap(), file);
    assert_eq!(
        setup.fake.ranges.lock().unwrap().last().map(String::as_str),
        Some("bytes=1000-")
    );
}

#[tokio::test]
async fn native_stale_reports_after_pause_and_resume_are_ignored() {
    let file = bytes(3000);
    let setup = Setup::new(file.clone()).await;
    let (downloads, transfers) = setup.native_downloads().await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    let mut seen = 0;

    downloads.keep_offline("photos", &media, &film()).unwrap();
    let job1 = next_start(&transfers, &mut seen).await;

    downloads.pause(&id);
    until("cancelled", async || {
        transfers.lock().unwrap().contains(&TransferEvent::Cancel {
            id: id.clone(),
            run: job1.run,
        })
    })
    .await;

    // Late progress, completion and refresh from the paused run are all ignored.
    std::fs::write(&job1.path, &file).unwrap();
    downloads.transferred(&id, job1.run, 1500, Some(3000));
    downloads
        .transfer_ended(&id, job1.run, TransferOutcome::Completed)
        .await;
    assert!(!downloads.refresh_transfer(&id, job1.run).await.unwrap());
    let paused = downloads.offline_file("photos", "m3").unwrap();
    assert_eq!(paused.state, OfflineState::Paused);
    assert_eq!((paused.received, paused.total), (0, None));
    assert!(
        !setup
            .events
            .lock()
            .unwrap()
            .contains(&DownloadsEvent::Available(id.clone()))
    );

    // Resume starts a newer run; late failure from run 1 does not affect run 2.
    std::fs::remove_file(&job1.path).unwrap();
    downloads.resume(&id).unwrap();
    let job2 = next_start(&transfers, &mut seen).await;
    assert!(job2.run > job1.run);
    downloads.transferred(&id, job1.run, 500, Some(3000));
    downloads
        .transfer_ended(&id, job1.run, TransferOutcome::Failed("cancelled".into()))
        .await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Queued
    );
    assert_eq!(downloads.pending_transfers(), vec![job2.clone()]);

    fetch_native_job(&setup.fake, &downloads, &job2).await;
    downloads
        .transfer_ended(&job2.id, job2.run, TransferOutcome::Completed)
        .await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Available
    );
}

#[tokio::test]
async fn native_401_gives_a_fresh_job_with_new_token_and_offset() {
    let file = bytes(4000);
    let setup = Setup::new(file.clone()).await;
    let source = Arc::new(CountingSource {
        calls: AtomicUsize::new(0),
    });
    let fake = Arc::clone(&setup.fake);
    let token_source = Arc::clone(&source);
    setup.copy.connect(async move {
        let client =
            RedseatClient::new(ClientOptions::new(fake).with_token_source("srv", token_source));
        Ok::<_, Error>(ServerApi::new(client))
    });
    until("reconnected with source", async || {
        setup
            .copy
            .api()
            .is_some_and(|api| api.client().server_id() == Some("srv"))
    })
    .await;

    // First token issued is rejected by the server with 401.
    *setup.fake.rejected_token.lock().unwrap() = Some("srv-t1".into());
    let (downloads, transfers) = setup.native_downloads().await;
    let media = setup.media().await;
    let mut seen = 0;

    downloads.keep_offline("photos", &media, &film()).unwrap();
    let job1 = next_start(&transfers, &mut seen).await;
    assert_eq!(job1.source.token, "srv-t1");
    // Debug must never leak the token.
    assert!(!format!("{job1:?}").contains(&job1.source.token));

    // Simulate 500 bytes written before the server rejects the expired token.
    std::fs::write(&job1.path, &file[..500]).unwrap();
    let refused = setup.fake.request(request_for(&job1)).await.unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Unauthorized);

    assert!(
        downloads
            .refresh_transfer(&job1.id, job1.run)
            .await
            .unwrap()
    );
    let job2 = next_start(&transfers, &mut seen).await;
    // The previous run is cancelled before its replacement starts.
    {
        let events = transfers.lock().unwrap();
        let cancel_pos = events
            .iter()
            .position(|e| {
                *e == TransferEvent::Cancel {
                    id: job1.id.clone(),
                    run: job1.run,
                }
            })
            .expect("cancel for previous run");
        let start2_pos = events
            .iter()
            .position(|e| *e == TransferEvent::Start(job2.clone()))
            .expect("start for replacement run");
        assert!(cancel_pos < start2_pos);
    }
    assert_eq!(job2.source.token, "srv-t2");
    assert!(job2.run > job1.run);
    assert_eq!(job2.offset, 500);
    assert_eq!(downloads.pending_transfers(), vec![job2.clone()]);
    assert_eq!(source.calls.load(Ordering::SeqCst), 2);

    // Late error from the superseded run is ignored.
    downloads
        .transfer_ended(&job1.id, job1.run, TransferOutcome::Failed("401".into()))
        .await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Downloading
    );

    fetch_native_job(&setup.fake, &downloads, &job2).await;
    downloads
        .transfer_ended(&job2.id, job2.run, TransferOutcome::Completed)
        .await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Available
    );
    assert_eq!(std::fs::read(&job2.path).unwrap(), file);
}

#[tokio::test]
async fn native_network_loss_requeues_and_resumes_from_disk() {
    let file = bytes(4000);
    let setup = Setup::new(file.clone()).await;
    let (downloads, transfers) = setup.native_downloads().await;
    let media = setup.media().await;
    let mut seen = 0;

    downloads.keep_offline("photos", &media, &film()).unwrap();
    let job1 = next_start(&transfers, &mut seen).await;
    assert_eq!(job1.offset, 0);

    // Partial write before the network drops.
    std::fs::write(&job1.path, &file[..1200]).unwrap();
    downloads
        .transfer_ended(&job1.id, job1.run, TransferOutcome::NetworkLost)
        .await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Queued
    );
    assert!(downloads.pending_transfers().is_empty());

    // After RETRY_AFTER, a new job resumes from 1200 bytes.
    let job2 = next_start(&transfers, &mut seen).await;
    assert!(job2.run > job1.run);
    assert_eq!(job2.offset, 1200);

    fetch_native_job(&setup.fake, &downloads, &job2).await;
    downloads
        .transfer_ended(&job2.id, job2.run, TransferOutcome::Completed)
        .await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Available
    );
    assert_eq!(std::fs::read(&job2.path).unwrap(), file);
}

#[tokio::test]
async fn native_failure_and_incomplete_file_are_reported() {
    let file = bytes(3000);
    let setup = Setup::new(file.clone()).await;
    let (downloads, transfers) = setup.native_downloads().await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    let mut seen = 0;

    downloads.keep_offline("photos", &media, &film()).unwrap();
    let job1 = next_start(&transfers, &mut seen).await;
    downloads
        .transfer_ended(&id, job1.run, TransferOutcome::Failed("disk full".into()))
        .await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Failed("disk full".into())
    );

    // Resuming tries again; claiming completion with a truncated file fails.
    downloads.resume(&id).unwrap();
    let job2 = next_start(&transfers, &mut seen).await;
    std::fs::write(&job2.path, &file[..1000]).unwrap();
    downloads.transferred(&id, job2.run, 1000, Some(3000));
    downloads
        .transfer_ended(&id, job2.run, TransferOutcome::Completed)
        .await;
    assert!(matches!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Failed(_)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn native_listener_runs_on_runtime_and_callbacks_work_outside_tokio() {
    let file = bytes(2000);
    let setup = Setup::new(file.clone()).await;
    let media = setup.media().await;
    let (heard, outside) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(0)));
    let downloads = {
        let (heard, outside) = (Arc::clone(&heard), Arc::clone(&outside));
        Downloads::open_native(
            setup.copy.clone(),
            setup.folder(),
            |_| {},
            move |event| {
                if tokio::runtime::Handle::try_current().is_err() {
                    *outside.lock().unwrap() += 1;
                }
                heard.lock().unwrap().push(event);
            },
        )
        .await
        .unwrap()
    };
    let mut seen = 0;
    downloads.keep_offline("photos", &media, &film()).unwrap();
    let job = next_start(&heard, &mut seen).await;
    std::fs::write(&job.path, &file).unwrap();

    // Complete from an app thread outside tokio.
    let app = downloads.clone();
    let done_job = job.clone();
    let thread = std::thread::spawn(move || {
        crate::mirror::runtime::tests::block_on(async move {
            app.transferred(&done_job.id, done_job.run, 2000, Some(2000));
            app.transfer_ended(&done_job.id, done_job.run, TransferOutcome::Completed)
                .await;
        })
    });
    tokio::task::spawn_blocking(move || thread.join().unwrap())
        .await
        .unwrap();

    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Available
    );
    assert_eq!(*outside.lock().unwrap(), 0, "always on the runtime");
}

#[tokio::test]
async fn native_file_finished_while_closed_becomes_available_on_reopen() {
    let file = bytes(3000);
    let setup = Setup::new(file.clone()).await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    let path = {
        let (downloads, transfers) = setup.native_downloads().await;
        let mut seen = 0;
        downloads.keep_offline("photos", &media, &film()).unwrap();
        let job = next_start(&transfers, &mut seen).await;
        // Progress learned total, then the app closed while the OS kept going.
        std::fs::write(&job.path, &file[..1000]).unwrap();
        downloads.transferred(&id, job.run, 1000, Some(3000));
        job.path
    };
    // The OS finished writing the file while the app was closed and has no
    // remaining active task.
    std::fs::write(&path, &file).unwrap();

    let (downloads, transfers) = setup.native_downloads().await;
    // Before reconciliation, the persisted run is kept active without a duplicate Start.
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Downloading
    );
    downloads.reconcile_transfers(&[]);
    available(&downloads, &id).await;
    assert!(transfers.lock().unwrap().is_empty());
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().total,
        Some(3000)
    );
}

#[tokio::test]
async fn native_reopen_preserves_surviving_transfer_without_duplicate_start() {
    let file = bytes(3000);
    let setup = Setup::new(file.clone()).await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    let job1 = {
        let (downloads, transfers) = setup.native_downloads().await;
        let mut seen = 0;
        downloads.keep_offline("photos", &media, &film()).unwrap();
        next_start(&transfers, &mut seen).await
    };

    // App reopens while the OS transfer for job1 is still alive.
    let (downloads, transfers) = setup.native_downloads().await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Queued
    );
    downloads.reconcile_transfers(&[(id.clone(), job1.run)]);
    // Yield so any spurious Start/Cancel would have arrived.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(transfers.lock().unwrap().is_empty());

    // Surviving OS task finishes and reports back using its original run, even offline.
    setup.copy.disconnect();
    std::fs::write(&job1.path, &file).unwrap();
    downloads.transferred(&id, job1.run, 3000, Some(3000));
    downloads
        .transfer_ended(&id, job1.run, TransferOutcome::Completed)
        .await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Available
    );
    assert_eq!(std::fs::read(&job1.path).unwrap(), file);
}

#[tokio::test]
async fn native_reconcile_restarts_dropped_transfer_with_higher_run_and_cancels_orphans() {
    let file = bytes(4000);
    let setup = Setup::new(file.clone()).await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    let job1 = {
        let (downloads, transfers) = setup.native_downloads().await;
        let mut seen = 0;
        downloads.keep_offline("photos", &media, &film()).unwrap();
        let job = next_start(&transfers, &mut seen).await;
        std::fs::write(&job.path, &file[..1000]).unwrap();
        job
    };

    let (downloads, transfers) = setup.native_downloads().await;
    let orphan = OfflineId::new("photos", "m1");
    let mut seen = 0;
    // OS dropped m3 and still holds an orphaned task for m1 (run 7).
    downloads.reconcile_transfers(&[(orphan.clone(), 7)]);
    until("orphan cancelled", async || {
        transfers.lock().unwrap().contains(&TransferEvent::Cancel {
            id: orphan.clone(),
            run: 7,
        })
    })
    .await;

    let job2 = next_start(&transfers, &mut seen).await;
    assert_eq!(job2.id, id);
    assert!(job2.run > job1.run);
    assert!(job2.run > 7);
    assert_eq!(job2.offset, 1000);

    // Late callback from job1's run cannot interfere with job2.
    downloads
        .transfer_ended(&id, job1.run, TransferOutcome::Failed("stale".into()))
        .await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Downloading
    );

    fetch_native_job(&setup.fake, &downloads, &job2).await;
    downloads
        .transfer_ended(&job2.id, job2.run, TransferOutcome::Completed)
        .await;
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Available
    );
    assert_eq!(std::fs::read(&job2.path).unwrap(), file);
}

#[tokio::test(flavor = "multi_thread")]
async fn native_concurrent_pause_never_delivers_cancel_before_start() {
    let setup = Setup::new(bytes(2000)).await;
    let (downloads, transfers) = setup.native_downloads().await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");

    downloads.keep_offline("photos", &media, &film()).unwrap();
    for _ in 0..40 {
        downloads.pause(&id);
        downloads.resume(&id).unwrap();
        tokio::task::yield_now().await;
    }
    downloads.pause(&id);
    // Let the ordered transfer dispatcher drain every queued event.
    drop(downloads);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let mut started = std::collections::HashSet::new();
    let mut cancelled = std::collections::HashSet::new();
    for event in transfers.lock().unwrap().iter() {
        match event {
            TransferEvent::Start(job) => {
                assert!(
                    started.insert(job.run),
                    "duplicate start for run {}",
                    job.run
                );
            }
            TransferEvent::Cancel { run, .. } => {
                assert!(
                    started.contains(run),
                    "Cancel arrived before Start for run {run}"
                );
                assert!(cancelled.insert(*run), "duplicate cancel for run {run}");
            }
        }
    }
}

#[tokio::test]
async fn native_file_finished_without_progress_becomes_available_on_reopen() {
    let file = bytes(3000);
    let setup = Setup::new(file.clone()).await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    let path = {
        let (downloads, transfers) = setup.native_downloads().await;
        let mut seen = 0;
        downloads.keep_offline("photos", &media, &film()).unwrap();
        // App closes before any `transferred` call persisted `total`.
        next_start(&transfers, &mut seen).await.path
    };
    // OS finished writing the whole file while the app was closed.
    std::fs::write(&path, &file).unwrap();

    let (downloads, transfers) = setup.native_downloads().await;
    assert_eq!(downloads.offline_file("photos", "m3").unwrap().total, None);
    downloads.reconcile_transfers(&[]);
    available(&downloads, &id).await;
    assert!(transfers.lock().unwrap().is_empty());
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().total,
        Some(3000)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn native_refresh_and_pause_never_delivers_cancel_before_start() {
    let setup = Setup::new(bytes(2000)).await;
    let source = Arc::new(CountingSource {
        calls: AtomicUsize::new(0),
    });
    let fake = Arc::clone(&setup.fake);
    let token_source = Arc::clone(&source);
    setup.copy.connect(async move {
        let client =
            RedseatClient::new(ClientOptions::new(fake).with_token_source("srv", token_source));
        Ok::<_, Error>(ServerApi::new(client))
    });
    until("reconnected with source", async || {
        setup
            .copy
            .api()
            .is_some_and(|api| api.client().server_id() == Some("srv"))
    })
    .await;

    let (downloads, transfers) = setup.native_downloads().await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    let mut seen = 0;
    downloads.keep_offline("photos", &media, &film()).unwrap();
    let mut current = next_start(&transfers, &mut seen).await;

    for _ in 0..20 {
        let refreshing = downloads.clone();
        let pausing = downloads.clone();
        let id_r = id.clone();
        let id_p = id.clone();
        let run = current.run;
        let h1 = tokio::spawn(async move { refreshing.refresh_transfer(&id_r, run).await });
        let h2 = tokio::spawn(async move { pausing.pause(&id_p) });
        let _ = h1.await.unwrap();
        h2.await.unwrap();
        downloads.resume(&id).unwrap();
        current = next_start(&transfers, &mut seen).await;
    }
    downloads.pause(&id);
    drop(downloads);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let mut started = std::collections::HashSet::new();
    let mut cancelled = std::collections::HashSet::new();
    for event in transfers.lock().unwrap().iter() {
        match event {
            TransferEvent::Start(job) => {
                assert!(
                    started.insert(job.run),
                    "duplicate start for run {}",
                    job.run
                );
            }
            TransferEvent::Cancel { run, .. } => {
                assert!(
                    started.contains(run),
                    "Cancel arrived before Start for run {run}"
                );
                assert!(cancelled.insert(*run), "duplicate cancel for run {run}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn native_remove_flushes_delayed_listener_before_deleting_file() {
    let setup = Setup::new(bytes(2000)).await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    let path = setup
        .folder()
        .join("files")
        .join(file_name("photos", &media, false));
    let events: Arc<Mutex<Vec<TransferEvent>>> = Arc::default();
    let captured = Arc::clone(&events);
    let downloads = Downloads::open_native(
        setup.copy.clone(),
        setup.folder(),
        |_| {},
        move |ev| {
            if let TransferEvent::Start(job) = &ev {
                // Simulate a delayed listener that creates the destination on Start.
                std::thread::sleep(std::time::Duration::from_millis(60));
                std::fs::write(&job.path, b"partial").unwrap();
            }
            captured.lock().unwrap().push(ev);
        },
    )
    .await
    .unwrap();

    downloads.keep_offline("photos", &media, &film()).unwrap();
    // Wait until the job is active (Start queued on the delayed listener).
    until("job queued", async || {
        !downloads.pending_transfers().is_empty()
    })
    .await;
    let run = downloads.pending_transfers()[0].run;

    // Remove immediately while the delayed listener is still handling Start.
    downloads.remove(&id).await.unwrap();

    // By the time remove() returns, Cancel has been processed and the file is gone.
    assert!(
        events
            .lock()
            .unwrap()
            .contains(&TransferEvent::Cancel { id, run })
    );
    assert!(!path.exists());
    assert!(downloads.offline_files().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn native_pause_and_resume_flushes_cancel_before_reading_offset() {
    let file = bytes(4000);
    let setup = Setup::new(file.clone()).await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    let path = setup
        .folder()
        .join("files")
        .join(file_name("photos", &media, false));
    let events: Arc<Mutex<Vec<TransferEvent>>> = Arc::default();
    let captured = Arc::clone(&events);
    let cancel_bytes = file[..1500].to_vec();
    let cancel_path = path.clone();
    let downloads = Downloads::open_native(
        setup.copy.clone(),
        setup.folder(),
        |_| {},
        move |ev| {
            if let TransferEvent::Cancel { .. } = &ev {
                // Simulate in-flight bytes written while stopping the previous OS task.
                std::thread::sleep(std::time::Duration::from_millis(60));
                std::fs::write(&cancel_path, &cancel_bytes).unwrap();
            }
            captured.lock().unwrap().push(ev);
        },
    )
    .await
    .unwrap();

    let mut seen = 0;
    downloads.keep_offline("photos", &media, &film()).unwrap();
    let job1 = next_start(&events, &mut seen).await;
    assert_eq!(job1.offset, 0);

    // Pause and immediately resume: the resumed job must see the bytes written
    // while Cancel was processed rather than a stale 0 offset.
    downloads.pause(&id);
    downloads.resume(&id).unwrap();
    let job2 = next_start(&events, &mut seen).await;
    assert!(job2.run > job1.run);
    assert_eq!(job2.offset, 1500);
}

#[tokio::test]
async fn native_refresh_detects_file_already_completed_on_disk() {
    let file = bytes(3000);
    let setup = Setup::new(file.clone()).await;
    let source = Arc::new(CountingSource {
        calls: AtomicUsize::new(0),
    });
    let fake = Arc::clone(&setup.fake);
    let token_source = Arc::clone(&source);
    setup.copy.connect(async move {
        let client =
            RedseatClient::new(ClientOptions::new(fake).with_token_source("srv", token_source));
        Ok::<_, Error>(ServerApi::new(client))
    });
    until("reconnected with source", async || {
        setup
            .copy
            .api()
            .is_some_and(|api| api.client().server_id() == Some("srv"))
    })
    .await;

    let (downloads, transfers) = setup.native_downloads().await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    let mut seen = 0;
    downloads.keep_offline("photos", &media, &film()).unwrap();
    let job1 = next_start(&transfers, &mut seen).await;

    // The existing transfer finishes writing the whole file while a proactive
    // token refresh runs, even before any progress callback set `total`.
    std::fs::write(&job1.path, &file).unwrap();
    let started_replacement = downloads
        .refresh_transfer(&job1.id, job1.run)
        .await
        .unwrap();
    assert!(!started_replacement);
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().state,
        OfflineState::Available
    );
    assert_eq!(
        downloads.offline_file("photos", "m3").unwrap().total,
        Some(3000)
    );
    assert!(downloads.pending_transfers().is_empty());
    // No replacement Start was emitted (only Cancel for job1).
    assert!(
        !transfers.lock().unwrap()[seen..]
            .iter()
            .any(|e| matches!(e, TransferEvent::Start(_)))
    );
    until("available event", async || {
        setup
            .events
            .lock()
            .unwrap()
            .contains(&DownloadsEvent::Available(id.clone()))
    })
    .await;
}

#[tokio::test]
async fn native_persists_run_before_publishing_start() {
    let setup = Setup::new(bytes(3000)).await;
    let source = Arc::new(CountingSource {
        calls: AtomicUsize::new(0),
    });
    let fake = Arc::clone(&setup.fake);
    let token_source = Arc::clone(&source);
    setup.copy.connect(async move {
        let client =
            RedseatClient::new(ClientOptions::new(fake).with_token_source("srv", token_source));
        Ok::<_, Error>(ServerApi::new(client))
    });
    until("reconnected with source", async || {
        setup
            .copy
            .api()
            .is_some_and(|api| api.client().server_id() == Some("srv"))
    })
    .await;

    let offline_json = setup.folder().join("offline.json");
    let seen_runs = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&seen_runs);
    let transfers: Arc<Mutex<Vec<TransferEvent>>> = Arc::default();
    let captured = Arc::clone(&transfers);
    let downloads = Downloads::open_native(
        setup.copy.clone(),
        setup.folder(),
        |_| {},
        move |ev| {
            if let TransferEvent::Start(job) = &ev {
                // Read offline.json immediately as Start arrives: transferRun must
                // already be persisted on disk.
                let text = std::fs::read_to_string(&offline_json).unwrap();
                let list: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
                let persisted = list
                    .iter()
                    .find(|r| r["media"] == job.id.media)
                    .and_then(|r| r["transferRun"].as_u64());
                recorded.lock().unwrap().push((job.run, persisted));
            }
            captured.lock().unwrap().push(ev);
        },
    )
    .await
    .unwrap();

    let media = setup.media().await;
    let mut seen = 0;
    downloads.keep_offline("photos", &media, &film()).unwrap();
    let job1 = next_start(&transfers, &mut seen).await;
    assert!(
        downloads
            .refresh_transfer(&job1.id, job1.run)
            .await
            .unwrap()
    );
    let job2 = next_start(&transfers, &mut seen).await;

    assert_eq!(
        *seen_runs.lock().unwrap(),
        vec![(job1.run, Some(job1.run)), (job2.run, Some(job2.run))]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn native_superseded_refresh_does_not_truncate_resumed_file() {
    let setup = Setup::new(bytes(3000)).await;
    let source = Arc::new(CountingSource {
        calls: AtomicUsize::new(0),
    });
    let fake = Arc::clone(&setup.fake);
    let token_source = Arc::clone(&source);
    setup.copy.connect(async move {
        let client =
            RedseatClient::new(ClientOptions::new(fake).with_token_source("srv", token_source));
        Ok::<_, Error>(ServerApi::new(client))
    });
    until("reconnected with source", async || {
        setup
            .copy
            .api()
            .is_some_and(|api| api.client().server_id() == Some("srv"))
    })
    .await;

    let (downloads, transfers) = setup.native_downloads().await;
    let media = setup.media().await;
    let id = OfflineId::new("photos", "m3");
    let mut seen = 0;
    downloads.keep_offline("photos", &media, &film()).unwrap();
    let job1 = next_start(&transfers, &mut seen).await;

    // File has 3000 bytes on disk while the server's file shrank to 2000 bytes,
    // so `settled_offset` will want to truncate after `remote_len`.
    std::fs::write(&job1.path, bytes(3000)).unwrap();
    setup
        .fake
        .files
        .lock()
        .unwrap()
        .insert("m3".into(), bytes(2000));

    // Gate file requests so `refresh_transfer` suspends inside `remote_len`.
    let gate_guard = setup.fake.gate.lock().await;
    setup.fake.gate_files.store(true, Ordering::SeqCst);

    let refreshing = downloads.clone();
    let refresh_id = id.clone();
    let refresh_task =
        tokio::spawn(async move { refreshing.refresh_transfer(&refresh_id, job1.run).await });

    // Wait until refresh_transfer has cancelled job1 and entered remote_len.
    until("job1 cancelled by refresh", async || {
        transfers.lock().unwrap().contains(&TransferEvent::Cancel {
            id: id.clone(),
            run: job1.run,
        })
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    // Pause, ungate file requests for the resumed run, resume, and write new bytes.
    downloads.pause(&id);
    std::fs::write(&job1.path, b"new-resumed-data").unwrap();
    setup.fake.gate_files.store(false, Ordering::SeqCst);
    downloads.resume(&id).unwrap();
    let job2 = next_start(&transfers, &mut seen).await;
    assert_eq!(job2.offset, b"new-resumed-data".len() as u64);

    // Release the gate so the superseded refresh wakes from `remote_len`.
    drop(gate_guard);
    assert!(!refresh_task.await.unwrap().unwrap());

    // The superseded refresh must NOT have truncated the resumed file.
    assert_eq!(std::fs::read(&job2.path).unwrap(), b"new-resumed-data");
}

/// Locked again: a copy being saved stops and leaves nothing, a file being downloaded
/// goes on (it is kept encrypted) and is read once unlocked.
#[tokio::test]
async fn a_library_locked_again_stops_what_decrypts_only() {
    use crate::mirror::tests::lock::{PLAIN, serve_vault_file, vault};
    let setup = Setup::of(vault("photos"), HashMap::new()).await;
    serve_vault_file(&setup.fake, "photos");
    let mirror = setup.copy.mirror();
    until("connected", async || mirror.library_api("photos").is_some()).await;
    mirror.set_passphrase("photos", "secret").await.unwrap();
    let e1 = (mirror.media("photos", "e1").await.unwrap().unwrap()).item;
    let downloads = setup.downloads().await;
    let target = setup.dir.0.join("saved.jpg");

    setup.fake.gate_files.store(true, Ordering::SeqCst);
    let gate = setup.fake.gate.lock().await;
    downloads.keep_offline("photos", &e1, &film()).unwrap();
    downloads.save_copy("photos", &e1, target.clone()).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    setup.copy.forget_passphrase("photos");
    drop(gate);
    until("the copy ended", async || !downloads.is_saving("e1")).await;
    let copy = downloads.copies()[0].clone();
    assert!(matches!(copy.state, CopyState::Failed(_)), "{copy:?}");
    assert!(!target.exists());
    available(&downloads, &OfflineId::new("photos", "e1")).await;

    let error = downloads.source("photos", "e1").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::PassphraseRequired);
    mirror.set_passphrase("photos", "secret").await.unwrap();
    let Some(OfflineSource::Encrypted(reader)) = downloads.source("photos", "e1").await.unwrap()
    else {
        panic!("kept offline");
    };
    assert_eq!(reader.read_at(0, 100).await.unwrap(), PLAIN);
    setup.copy.forget_passphrase("photos");
    let error = reader.read_at(0, 100).await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::PassphraseRequired);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_kept_offline_survives_its_library_s_cache_cleared() {
    use crate::mirror::tests::lock::{PLAIN, serve_vault_file, vault};
    let setup = Setup::of(vault("photos"), HashMap::new()).await;
    serve_vault_file(&setup.fake, "photos");
    let mirror = setup.copy.mirror();
    until("connected", async || mirror.library_api("photos").is_some()).await;
    mirror.set_passphrase("photos", "secret").await.unwrap();
    let e1 = (mirror.media("photos", "e1").await.unwrap().unwrap()).item;
    let downloads = setup.downloads().await;
    downloads.keep_offline("photos", &e1, &film()).unwrap();
    available(&downloads, &OfflineId::new("photos", "e1")).await;

    setup.copy.clear_library_images("photos").await.unwrap();
    setup.copy.reread_library("photos").unwrap();
    mirror.wait_idle().await;
    let source = downloads.source("photos", "e1").await.unwrap();
    let Some(OfflineSource::Encrypted(reader)) = source else {
        panic!("kept offline");
    };
    assert_eq!(reader.read_at(0, 100).await.unwrap(), PLAIN);
}
