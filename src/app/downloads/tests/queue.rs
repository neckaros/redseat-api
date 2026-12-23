//! A long queue: given whole to the system in native mode, two at a time in-process.

use super::*;
use crate::app::downloads::{CONCURRENT, DownloadSettings};
use crate::mirror::tests::media;

const FILES: usize = 12;

fn name(n: usize) -> String {
    format!("q{n:02}")
}

fn id(n: usize) -> OfflineId {
    OfflineId::new("photos", &name(n))
}

/// A library of `FILES` medias, each file a little longer than the one before.
async fn long() -> Setup {
    let mut library = sample_library("photos");
    library.medias = (0..FILES)
        .map(|n| media(&name(n), 100 + n as i64, serde_json::json!({})))
        .collect();
    let setup = Setup::of(library, HashMap::new()).await;
    for n in 0..FILES {
        let mut files = setup.fake.files.lock().unwrap();
        files.insert(name(n), bytes(1000 + n));
    }
    setup
}

async fn keep_all(setup: &Setup, downloads: &Downloads) {
    for n in 0..FILES {
        let media = setup.copy.media("photos", &name(n)).await.unwrap().unwrap();
        downloads
            .keep_offline("photos", &media.item, &film())
            .unwrap();
    }
}

fn state(downloads: &Downloads, n: usize) -> OfflineState {
    downloads.offline_file("photos", &name(n)).unwrap().state
}

fn starts(transfers: &Mutex<Vec<TransferEvent>>) -> Vec<TransferJob> {
    (transfers.lock().unwrap().iter())
        .filter_map(|event| match event {
            TransferEvent::Start(job) => Some(job.clone()),
            TransferEvent::Cancel { .. } => None,
        })
        .collect()
}

async fn started(transfers: &Mutex<Vec<TransferEvent>>, count: usize) -> Vec<TransferJob> {
    until("the transfers started", async || {
        starts(transfers).len() >= count
    })
    .await;
    let jobs = starts(transfers);
    assert_eq!(jobs.len(), count);
    jobs
}

async fn finish(setup: &Setup, downloads: &Downloads, job: &TransferJob) {
    fetch_native_job(&setup.fake, downloads, job).await;
    downloads
        .transfer_ended(&job.id, job.run, TransferOutcome::Completed)
        .await;
}

/// The whole queue goes to the system, in the order asked, so that it goes on with the
/// app closed; opened again, only what the system lost is given again.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_queue_is_the_systems_and_goes_on_without_the_app() {
    let setup = long().await;
    let jobs = {
        let (downloads, transfers) = setup.native_downloads().await;
        keep_all(&setup, &downloads).await;
        let jobs = started(&transfers, FILES).await;
        let order: Vec<OfflineId> = jobs.iter().map(|job| job.id.clone()).collect();
        assert_eq!(order, (0..FILES).map(id).collect::<Vec<_>>());
        assert_eq!(downloads.pending_transfers().len(), FILES);
        // In line until the system starts them.
        assert_eq!(state(&downloads, 0), OfflineState::Queued);
        downloads.transferred(&jobs[0].id, jobs[0].run, 10, None);
        assert_eq!(state(&downloads, 0), OfflineState::Downloading);
        assert_eq!(state(&downloads, 1), OfflineState::Queued);
        finish(&setup, &downloads, &jobs[1]).await;
        assert_eq!(state(&downloads, 1), OfflineState::Available);
        jobs
    };

    // The app is killed. The system finishes 2 and 3 (its reports of 3 are lost), drops 4
    // and 5, and still has the others.
    for job in &jobs[2..4] {
        let n: usize = job.id.media[1..].parse().unwrap();
        std::fs::write(&job.path, bytes(1000 + n)).unwrap();
    }
    let (downloads, transfers) = setup.native_downloads().await;
    downloads
        .transfer_ended(&jobs[2].id, jobs[2].run, TransferOutcome::Completed)
        .await;
    assert_eq!(state(&downloads, 2), OfflineState::Available);
    let mut alive = vec![(jobs[0].id.clone(), jobs[0].run)];
    alive.extend(jobs[6..].iter().map(|job| (job.id.clone(), job.run)));
    downloads.reconcile_transfers(&alive);
    let again = started(&transfers, 2).await;
    assert_eq!((&again[0].id, &again[1].id), (&id(4), &id(5)));
    let last_run = jobs.iter().map(|job| job.run).max().unwrap();
    assert!(again.iter().all(|job| job.run > last_run));
    available(&downloads, &id(3)).await;

    // The rest ends, the ones of before with their own runs.
    for job in again.iter().chain([&jobs[0]]).chain(&jobs[6..]) {
        finish(&setup, &downloads, job).await;
    }
    for n in 0..FILES {
        assert_eq!(state(&downloads, n), OfflineState::Available, "{n}");
        let Some(OfflineSource::File(path)) = (downloads.source("photos", &name(n)).await).unwrap()
        else {
            panic!("a plain file");
        };
        assert_eq!(std::fs::read(path).unwrap(), bytes(1000 + n));
    }
    assert!(!downloads.busy());
    assert_eq!(starts(&transfers).len(), 2);
}

/// Asked without the server, the queue is given once it is reached. Then pausing,
/// resuming and removing touch their own file alone.
#[tokio::test]
async fn a_file_of_a_long_queue_is_paused_resumed_and_removed() {
    let setup = long().await;
    setup.copy.disconnect();
    let (downloads, transfers) = setup.native_downloads().await;
    keep_all(&setup, &downloads).await;
    assert!(transfers.lock().unwrap().is_empty());
    assert_eq!(state(&downloads, 0), OfflineState::Queued);
    setup.connect();
    let jobs = started(&transfers, FILES).await;
    let cancelled = || -> Vec<(OfflineId, u64)> {
        (transfers.lock().unwrap().iter())
            .filter_map(|event| match event {
                TransferEvent::Cancel { id, run } => Some((id.clone(), *run)),
                TransferEvent::Start(_) => None,
            })
            .collect()
    };

    downloads.pause(&id(4));
    downloads.resume(&id(4)).unwrap();
    let again = started(&transfers, FILES + 1).await;
    let resumed = again.last().unwrap();
    assert_eq!(resumed.id, id(4));
    assert!(resumed.run > jobs[4].run);

    std::fs::write(&jobs[7].path, b"partial").unwrap();
    downloads.remove(&id(7)).await.unwrap();
    assert!(!jobs[7].path.exists());
    assert!(downloads.offline_file("photos", &name(7)).is_none());
    assert_eq!(cancelled(), [(id(4), jobs[4].run), (id(7), jobs[7].run)]);
    assert_eq!(downloads.pending_transfers().len(), FILES - 1);
}

/// The tokens of a long queue expire together, also those given before the app was
/// killed: one new token serves them all.
#[tokio::test]
async fn refused_transfers_share_one_new_token() {
    let setup = long().await;
    let source = Arc::new(CountingSource {
        calls: AtomicUsize::new(0),
    });
    let connect = || {
        let (fake, source) = (Arc::clone(&setup.fake), Arc::clone(&source));
        setup.copy.connect(async move {
            let client =
                RedseatClient::new(ClientOptions::new(fake).with_token_source("srv", source));
            Ok::<_, Error>(ServerApi::new(client))
        });
    };
    connect();
    until("connected with a token source", async || {
        (setup.copy.api()).is_some_and(|api| api.client().server_id() == Some("srv"))
    })
    .await;

    let jobs = {
        let (downloads, transfers) = setup.native_downloads().await;
        keep_all(&setup, &downloads).await;
        let jobs = started(&transfers, FILES).await;
        assert!(jobs.iter().all(|job| job.source.token == "srv-t1"));
        for job in &jobs[..4] {
            assert!(downloads.refresh_transfer(&job.id, job.run).await.unwrap());
        }
        let again = started(&transfers, FILES + 4).await;
        assert!((again[FILES..].iter()).all(|job| job.source.token == "srv-t2"));
        assert_eq!(source.calls.load(Ordering::SeqCst), 2);
        jobs
    };

    // Opened again: the transfers of before were given with a token nobody kept.
    let (downloads, transfers) = setup.native_downloads().await;
    for job in &jobs[4..] {
        assert!(downloads.refresh_transfer(&job.id, job.run).await.unwrap());
    }
    let again = started(&transfers, FILES - 4).await;
    assert!(again.iter().all(|job| job.source.token == "srv-t3"));
    assert_eq!(source.calls.load(Ordering::SeqCst), 3);
}

/// In-process, the others wait for one of the two under way to end.
#[tokio::test]
async fn in_process_two_files_download_at_once() {
    let setup = long().await;
    setup.fake.gate_files.store(true, Ordering::SeqCst);
    let gate = setup.fake.gate.lock().await;
    let downloads = setup.downloads().await;
    keep_all(&setup, &downloads).await;
    let downloading = || {
        (downloads.offline_files().iter())
            .filter(|file| file.state == OfflineState::Downloading)
            .count()
    };
    assert_eq!(downloading(), CONCURRENT);
    drop(gate);
    for n in 0..FILES {
        available(&downloads, &id(n)).await;
    }
    assert_eq!(downloading(), 0);
}

/// Wi-Fi only goes with each transfer; changed, it is for those given already too.
#[tokio::test]
async fn wifi_only_goes_to_the_system() {
    let setup = Setup::new(bytes(4000)).await;
    let media = setup.media().await;
    let mut seen = 0;
    {
        let (downloads, transfers) = setup.native_downloads().await;
        assert!(downloads.settings().wifi_only, "as at first");
        downloads.keep_offline("photos", &media, &film()).unwrap();
        let job = next_start(&transfers, &mut seen).await;
        assert!(job.wifi_only);
        std::fs::write(&job.path, &bytes(4000)[..1000]).unwrap();

        let settings = DownloadSettings {
            wifi_only: false,
            ..downloads.settings()
        };
        downloads.set_settings(settings);
        let again = next_start(&transfers, &mut seen).await;
        assert!(!again.wifi_only);
        assert_eq!(again.offset, 1000);
        let cancelled = TransferEvent::Cancel {
            id: job.id.clone(),
            run: job.run,
        };
        assert!(transfers.lock().unwrap().contains(&cancelled));
        // Set again, or the limit alone changed: nothing moves.
        downloads.set_settings(settings);
        downloads.set_settings(DownloadSettings {
            storage_limit: Some(1 << 30),
            ..settings
        });
        assert_eq!(downloads.pending_transfers(), std::slice::from_ref(&again));
    }
    // Kept between runs.
    let (downloads, _) = setup.native_downloads().await;
    let settings = downloads.settings();
    assert_eq!(settings.storage_limit, Some(1 << 30));
    assert!(!settings.wifi_only);
}
