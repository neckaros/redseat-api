//! Photos sent by the system, with a fake one that holds the jobs.

use super::*;

/// The system's transfers.
type Jobs = Arc<Mutex<Vec<TransferEvent>>>;

struct NativeSetup {
    setup: Setup,
    jobs: Jobs,
}

impl std::ops::Deref for NativeSetup {
    type Target = Setup;
    fn deref(&self) -> &Setup {
        &self.setup
    }
}

async fn open_native(setup: &Setup) -> (PhotoBackup, Heard, Jobs) {
    let (heard, jobs) = (Heard::default(), Jobs::default());
    let (hears, given) = (Arc::clone(&heard), Arc::clone(&jobs));
    let backup = PhotoBackup::open_native(
        setup.copy.clone(),
        setup.dir.0.join("bodies"),
        Arc::clone(&setup.phone) as _,
        None,
        move |event| hears.lock().unwrap().push(event),
        move |event| given.lock().unwrap().push(event),
    )
    .await
    .unwrap();
    (backup, heard, jobs)
}

impl NativeSetup {
    async fn new(phone: Arc<Phone>, crypt: bool) -> NativeSetup {
        NativeSetup::with(phone, &[("photos", crypt)]).await
    }

    async fn with(phone: Arc<Phone>, libraries: &[(&str, bool)]) -> NativeSetup {
        let mut setup = Setup::new(phone, libraries).await;
        let jobs;
        (setup.backup, setup.heard, jobs) = open_native(&setup).await;
        NativeSetup { setup, jobs }
    }

    async fn restart(mut self) -> NativeSetup {
        self.setup.stop().await;
        self.setup.copy = open_copy(&self.setup.dir, &self.setup.fake).await;
        (self.setup.backup, self.setup.heard, self.jobs) = open_native(&self.setup).await;
        self
    }

    async fn background(&self) -> BackupPass {
        self.backup.run(BackupMode::Background).await.unwrap()
    }

    /// The events told since the last call, once there are `count`.
    async fn told(&self, count: usize) -> Vec<TransferEvent> {
        until("jobs", async || self.jobs.lock().unwrap().len() >= count).await;
        std::mem::take(&mut *self.jobs.lock().unwrap())
    }

    async fn started(&self, count: usize) -> Vec<TransferJob> {
        (self.told(count).await.into_iter())
            .map(|event| match event {
                TransferEvent::Start(job) => job,
                other => panic!("{other:?}"),
            })
            .collect()
    }

    /// The system sends a job and reports the server's answer.
    async fn send(&self, job: &TransferJob, answer: Answer) {
        let body = std::fs::read(&job.body).unwrap();
        let end = match self.site.take("photos", &body, answer) {
            Ok(response) => TransferEnd::Answered {
                status: response.status,
                body: response.body,
            },
            Err(_) => TransferEnd::Lost,
        };
        self.ended(job, end).await;
    }

    async fn ended(&self, job: &TransferJob, end: TransferEnd) {
        (self.backup.transfer_ended(&job.id, job.run, end).await).unwrap();
    }

    fn bodies(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(self.dir.0.join("bodies"))
            .unwrap()
            .map(|file| file.unwrap().path())
            .collect();
        files.sort();
        files
    }
}

fn answered(status: u16, value: Value) -> TransferEnd {
    TransferEnd::Answered {
        status,
        body: value.to_string().into_bytes(),
    }
}

#[tokio::test]
async fn a_job_is_the_whole_request() {
    let setup = NativeSetup::new(Phone::with(&[("a", 1000)]), false).await;
    (setup.copy.api().unwrap().client()).set_token(crate::cloud::ServerToken {
        token: "the-token-of-this-test".into(),
        expires: i64::MAX,
    });
    let pass = setup.background().await;
    // The system sends it: the pass does not wait.
    assert_eq!((pass.sent, pass.transferring), (0, 1));
    let job = setup.started(1).await.remove(0);
    assert_eq!(job.id.library, "photos");
    assert_eq!(job.id.photo, "a");
    assert_eq!(job.target.url, "http://fake.test/libraries/photos/medias");
    let headers: HashMap<String, String> = job.headers().into_iter().collect();
    assert_eq!(headers["Authorization"], job.target.authorization());
    let body = std::fs::read(&job.body).unwrap();
    assert_eq!(body.len() as u64, job.length);
    // Read by the server's parser.
    let boundary = multer::parse_boundary(&headers["Content-Type"]).unwrap();
    let stream = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(body)]);
    let mut parts = multer::Multipart::new(stream, boundary);
    let info = parts.next_field().await.unwrap().unwrap();
    assert_eq!(info.name(), Some("info"));
    let info: Value = serde_json::from_slice(&info.bytes().await.unwrap()).unwrap();
    assert_eq!(info["origin"], origin("a"));
    let file = parts.next_field().await.unwrap().unwrap();
    assert_eq!(file.file_name(), Some("a.jpg"));
    assert_eq!(&file.bytes().await.unwrap()[..], b"bytes of a");
    // The copy the phone made is not kept meanwhile, and the token is nowhere on disk.
    assert_eq!(setup.phone.copies(), 0);
    assert_eq!(job.target.token, "the-token-of-this-test");
    let token = job.target.token.as_bytes();
    let store = std::fs::read(setup.dir.0.join("mirror.db")).unwrap();
    let wal = std::fs::read(setup.dir.0.join("mirror.db-wal")).unwrap_or_default();
    let body = std::fs::read(&job.body).unwrap();
    assert!(![store, wal, body].iter().any(|file| holds(file, token)));

    let row = setup.row("a").await.unwrap();
    assert_eq!((row.state, row.run), (PhotoState::Sending, Some(job.run)));
    assert_eq!(setup.backup.pending_transfers(), std::slice::from_ref(&job));
    setup.backup.transferred(&job.id, job.run, 5, job.length);
    let current = setup.backup.state().current.unwrap();
    assert_eq!((current.sent, current.total), (5, Some(job.length)));
    // Not another run's.
    setup
        .backup
        .transferred(&job.id, job.run + 1, 9, job.length);
    assert_eq!(setup.backup.state().current.unwrap().sent, 5);

    setup.send(&job, Answer::Takes).await;
    let row = setup.row("a").await.unwrap();
    assert_eq!((row.state, row.run), (PhotoState::Done, None));
    assert_eq!(row.media.as_deref(), Some("m-a"));
    assert!(setup.bodies().is_empty());
    let state = setup.backup.state();
    assert_eq!((state.pass.sent, state.pass.transferring), (1, 0));
    assert_eq!((state.current, state.libraries[0].counts.done), (None, 1));
    // Reported twice: counted once.
    setup.ended(&job, answered(500, json!({}))).await;
    assert_eq!(setup.state_of("a").await, Some(PhotoState::Done));
    assert_eq!(setup.backup.state().pass.sent, 1);
}

#[tokio::test]
async fn an_encrypted_library_gets_an_encrypted_body() {
    let setup = NativeSetup::new(Phone::with(&[("a", 1000)]), true).await;
    let mirror = setup.copy.mirror();
    mirror.set_passphrase("photos", "secret").await.unwrap();
    let backup = setup.backup.clone();
    let pass = tokio::spawn(async move { backup.run(BackupMode::Foreground).await });
    let job = setup.started(1).await.remove(0);
    let body = std::fs::read(&job.body).unwrap();
    assert!(!holds(&body, b"bytes of a"));
    assert!(!holds(&body, b"\"a.jpg\"}") || info_of(&body)["name"] != "a.jpg");
    // A pass in the foreground waits for the transfers it gave.
    assert!(!pass.is_finished());
    setup.send(&job, Answer::Takes).await;
    assert_eq!(pass.await.unwrap().unwrap().sent, 1);
}

/// With a keyring, the server's word that it has a photo is not enough: the next try asks
/// for the photo's hash and checks the record of the media it names.
#[tokio::test]
async fn a_library_with_a_keyring_proves_the_photos_it_says_it_has() {
    use crate::test_support::vault::Vault;

    let setup = NativeSetup::new(Phone::with(&[("a", 1000)]), true).await;
    let vault = Vault::empty("photos");
    vault.serve(&setup.fake);
    let mirror = setup.copy.mirror();
    mirror.create_keyring("photos", "new words").await.unwrap();
    let pass = |setup: &NativeSetup| {
        let backup = setup.backup.clone();
        tokio::spawn(async move { backup.run(BackupMode::Foreground).await })
    };
    let running = pass(&setup);
    let job = setup.started(1).await.remove(0);
    let body = std::fs::read(&job.body).unwrap();
    for clear in [&b"bytes of a"[..], b"a.jpg", b"ios"] {
        assert!(!holds(&body, clear));
    }
    let there = json!({"error": {"value": {"type": "DUPLICATE", "id": "m9", "element": {}}}});
    setup.ended(&job, answered(409, there)).await;
    running.await.unwrap().unwrap();
    let row = setup.row("a").await.unwrap();
    assert_eq!(
        (row.state, row.media.as_deref()),
        (PhotoState::Waiting, None)
    );
    // Sent again, and this time taken.
    setup.time_comes("a").await;
    let running = pass(&setup);
    let job = setup.started(1).await.remove(0);
    let sent = Request {
        body: Some(Body::Bytes {
            content_type: job.content_type.clone(),
            data: std::fs::read(&job.body).unwrap(),
        }),
        ..Request::post("/libraries/photos/medias")
    };
    let added = vault.answer(&sent).unwrap().unwrap();
    let end = TransferEnd::Answered {
        status: 200,
        body: added.body,
    };
    setup.ended(&job, end).await;
    running.await.unwrap().unwrap();
    let row = setup.row("a").await.unwrap();
    assert_eq!(row.state, PhotoState::Done);
    assert_eq!(json!(row.media), vault.state().medias[0]["id"]);
}

/// The same of an answer that it took the photo: the media it names is the one sent, or
/// one whose record says so, the app opened again since or not.
#[tokio::test]
async fn a_library_with_a_keyring_proves_the_photos_it_says_it_took() {
    use crate::test_support::vault::{Vault, infos_of};

    let setup = NativeSetup::new(Phone::with(&[("a", 1000)]), true).await;
    let vault = Vault::empty("photos");
    vault.serve(&setup.fake);
    let mirror = setup.copy.mirror();
    mirror.create_keyring("photos", "new words").await.unwrap();
    let ring = mirror.keys("photos").unwrap().ring().unwrap().clone();
    let infos = infos_of("b.jpg", b"another", Default::default());
    let other = vault.add(&ring, &infos, b"another").await.id;
    let given = async |setup: &NativeSetup| {
        let backup = setup.backup.clone();
        let pass = tokio::spawn(async move { backup.run(BackupMode::Foreground).await });
        (setup.started(1).await.remove(0), pass)
    };
    let waits = async |setup: &NativeSetup, attempts: u32| {
        let row = setup.row("a").await.unwrap();
        assert_eq!((row.state, row.media), (PhotoState::Waiting, None));
        assert_eq!(row.attempts, attempts);
    };
    for (attempts, answer) in [vault.media(&other), json!({"id": "m9"})]
        .into_iter()
        .enumerate()
    {
        let (job, pass) = given(&setup).await;
        setup.ended(&job, answered(200, answer)).await;
        pass.await.unwrap().unwrap();
        waits(&setup, attempts as u32 + 1).await;
        setup.time_comes("a").await;
    }

    // The app is closed during the transfer: the record of the answer tells.
    let (job, pass) = given(&setup).await;
    let sent = Request {
        body: Some(Body::Bytes {
            content_type: job.content_type.clone(),
            data: std::fs::read(&job.body).unwrap(),
        }),
        ..Request::post("/libraries/photos/medias")
    };
    let added = vault.answer(&sent).unwrap().unwrap();
    pass.abort();
    let setup = setup.restart().await;
    let mirror = setup.copy.mirror();
    mirror.set_passphrase("photos", "new words").await.unwrap();
    let end = TransferEnd::Answered {
        status: 200,
        body: added.body,
    };
    setup.ended(&job, end).await;
    let row = setup.row("a").await.unwrap();
    assert_eq!(row.state, PhotoState::Done);
    assert_eq!(json!(row.media), vault.state().medias[1]["id"]);
}

/// Restored and not confirmed yet, a library can't be written: no photo is read for it.
#[tokio::test]
async fn a_restored_library_waits_to_be_confirmed() {
    use crate::crypto::v2::OpenKeyring;
    use crate::test_support::vault::Vault;

    let setup = NativeSetup::new(Phone::with(&[("a", 1000)]), true).await;
    let ring = OpenKeyring::create("former", "new words", None).unwrap();
    let vault = Vault::empty("photos");
    vault.state().keyring = Some(crate::library_keys::keyring_text(ring.keyring()));
    vault.serve(&setup.fake);
    setup.copy.disconnect();
    connect(&setup.copy, &setup.fake).await;
    let mirror = setup.copy.mirror();
    mirror.set_passphrase("photos", "new words").await.unwrap();
    assert!(mirror.keyring_state("photos").unwrap().to_confirm);
    let pass = setup.run().await;
    assert_eq!(pass.locked, ["photos"]);
    assert!(setup.backup.state().libraries[0].locked);
    assert!(setup.jobs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_few_at_once() {
    let ids: Vec<String> = (0..TRANSFERS + 2).map(|n| format!("p{n}")).collect();
    let photos: Vec<(&str, i64)> = (ids.iter().zip(1..)).map(|(id, n)| (&**id, n)).collect();
    let setup = NativeSetup::new(Phone::with(&photos), false).await;
    let pass = setup.background().await;
    assert_eq!(pass.transferring, TRANSFERS as u64);
    let jobs = setup.started(TRANSFERS).await;
    assert_eq!(jobs.len(), TRANSFERS);
    // Another gives nothing more, until one ends.
    setup.background().await;
    assert!(setup.jobs.lock().unwrap().is_empty());
    setup.send(&jobs[0], Answer::Takes).await;
    setup.background().await;
    assert_eq!(setup.started(1).await.len(), 1);
    // In the foreground the pass goes on by itself.
    let backup = setup.backup.clone();
    let pass = tokio::spawn(async move { backup.run(BackupMode::Foreground).await });
    setup.send(&jobs[1], Answer::Takes).await;
    let last = setup.started(1).await;
    assert_eq!(last[0].id.photo, ids[TRANSFERS + 1]);
    for job in setup.backup.pending_transfers() {
        setup.send(&job, Answer::Takes).await;
    }
    assert_eq!(pass.await.unwrap().unwrap().transferring, 0);
    assert_eq!(setup.site.ids().len(), ids.len());
}

#[tokio::test]
async fn what_each_end_means() {
    let ids = ["a", "b", "c", "d"];
    let phone = Phone::with(&[("a", 1), ("b", 2), ("c", 3), ("d", 4)]);
    let setup = NativeSetup::new(phone, false).await;
    setup.background().await;
    let jobs = setup.started(4).await;
    let there = json!({"error": {"value": {"type": "DUPLICATE", "id": "m9", "element": {}}}});
    setup.ended(&jobs[0], answered(409, there)).await;
    setup.ended(&jobs[1], answered(413, json!({}))).await;
    setup.ended(&jobs[2], answered(503, json!({}))).await;
    // An answer that is not the server's (a portal's page).
    let page = TransferEnd::Answered {
        status: 200,
        body: b"<html>".to_vec(),
    };
    setup.ended(&jobs[3], page).await;
    let mut rows = Vec::new();
    for id in ids {
        rows.push(setup.row(id).await.unwrap());
    }
    assert_eq!(rows[0].media.as_deref(), Some("m9"));
    assert_eq!(rows[1].state, PhotoState::Failed);
    for row in &rows[2..] {
        assert_eq!((row.state, row.attempts), (PhotoState::Waiting, 1));
        assert!(row.next_try > now_ms());
    }
    assert!(setup.bodies().is_empty());
}

#[tokio::test]
async fn a_transfer_lost_with_the_network_is_not_counted() {
    let setup = NativeSetup::new(Phone::with(&[("a", 1000)]), false).await;
    setup.background().await;
    let job = setup.started(1).await.remove(0);
    setup.fake.go_down();
    setup.ended(&job, TransferEnd::Lost).await;
    let row = setup.row("a").await.unwrap();
    assert_eq!((row.state, row.attempts), (PhotoState::Waiting, 0));
    assert!(row.next_try > now_ms());
    // Lost while the server answers: the photo's own failure.
    setup.fake.down.store(false, Ordering::SeqCst);
    until("back", async || setup.fake.has_event_stream()).await;
    setup.time_comes("a").await;
    setup.background().await;
    let again = setup.started(1).await.remove(0);
    assert!(again.run > job.run);
    setup.ended(&again, TransferEnd::Lost).await;
    assert_eq!(setup.row("a").await.unwrap().attempts, 1);
    // The answer of a proxy for a server down, or a token refused and not renewed: not
    // the photo's failure either, and it is to send again.
    for (status, proxied) in [(502, true), (401, false)] {
        setup.site.proxied.store(proxied, Ordering::SeqCst);
        setup.time_comes("a").await;
        setup.background().await;
        let job = setup.started(1).await.remove(0);
        setup.ended(&job, answered(status, json!({}))).await;
        let row = setup.row("a").await.unwrap();
        assert_eq!((row.state, row.run), (PhotoState::Waiting, None));
        assert_eq!(row.attempts, 1, "{status}");
        assert!(row.next_try > now_ms());
    }
}

#[tokio::test]
async fn off_cancels_the_transfers() {
    let setup = NativeSetup::new(Phone::with(&[("a", 1000)]), false).await;
    setup.background().await;
    let job = setup.started(1).await.remove(0);
    setup.backup.set_enabled("photos", false).await.unwrap();
    let cancel = TransferEvent::Cancel {
        id: job.id.clone(),
        run: job.run,
    };
    assert_eq!(setup.told(1).await, [cancel]);
    assert!(setup.bodies().is_empty());
    assert_eq!(setup.row("a").await, None);
    // Its end, reported all the same, changes nothing: not even turned on again.
    setup.backup.set_enabled("photos", true).await.unwrap();
    setup.background().await;
    let again = setup.started(1).await.remove(0);
    assert!(again.run > job.run);
    let late = answered(200, media("late", 1, json!({})));
    setup.ended(&job, late).await;
    assert_eq!(setup.state_of("a").await, Some(PhotoState::Sending));
}

/// The device gives the id of a photo being sent to a new one, which it cannot give yet.
#[tokio::test]
async fn the_end_of_a_transfer_is_not_that_of_another_photo_with_its_id() {
    let setup = NativeSetup::new(Phone::with(&[("1", 1000)]), false).await;
    setup.background().await;
    let old = setup.started(1).await.remove(0);
    {
        let mut photos = setup.phone.photos.lock().unwrap();
        photos[0].filename = "new.jpg".into();
        photos[0].created = 9000;
    }
    setup.phone.cloud.lock().unwrap().push("1".into());
    setup.backup.photos_changed().await.unwrap();
    setup.background().await;
    let done = answered(200, media("m-old", 1, json!({})));
    setup.ended(&old, done).await;
    let row = setup.row("1").await.unwrap();
    assert_eq!((row.state, row.media), (PhotoState::Waiting, None));
    assert_eq!(setup.backup.state().pass.sent, 0);
}

/// The new photo is sent while the old one still is.
#[tokio::test]
async fn a_photo_with_the_id_of_one_being_sent_replaces_it() {
    let setup = NativeSetup::new(Phone::with(&[("1", 1000)]), false).await;
    setup.background().await;
    let old = setup.started(1).await.remove(0);
    {
        let mut photos = setup.phone.photos.lock().unwrap();
        photos[0].filename = "new.jpg".into();
        photos[0].created = 9000;
    }
    setup.backup.photos_changed().await.unwrap();
    setup.background().await;
    let mut told = setup.told(2).await;
    let Some(TransferEvent::Start(new)) = told.pop() else {
        panic!("not started");
    };
    let (id, run) = (old.id, old.run);
    assert_eq!(told, [TransferEvent::Cancel { id, run }]);
    assert_eq!(setup.bodies(), [new.body]);
}

/// The first library has photos enough for every pass.
#[tokio::test]
async fn libraries_go_in_turn_in_the_background() {
    let ids: Vec<String> = (0..TRANSFERS * 2).map(|n| format!("p{n}")).collect();
    let photos: Vec<(&str, i64)> = (ids.iter().zip(1..)).map(|(id, n)| (&**id, n)).collect();
    let libraries = [("one", false), ("two", false)];
    let setup = NativeSetup::with(Phone::with(&photos), &libraries).await;
    for library in ["one", "two", "one"] {
        setup.background().await;
        let jobs = setup.started(TRANSFERS).await;
        assert!(jobs.iter().all(|job| job.id.library == library));
        for job in jobs {
            let sent = answered(200, media(&format!("m-{}", job.run), 1, json!({})));
            setup.ended(&job, sent).await;
        }
    }
}

/// What came of a transfer is known only once the server was pinged.
#[tokio::test]
async fn a_pass_waits_for_what_came_of_its_transfers() {
    let setup = NativeSetup::new(Phone::with(&[("a", 1000)]), false).await;
    setup.background().await;
    let job = setup.started(1).await.remove(0);
    *setup.fake.held.lock().unwrap() = Some("/ping".into());
    let held = setup.fake.gate.lock().await;
    let backup = setup.backup.clone();
    let end = tokio::spawn(async move {
        let lost = TransferEnd::Lost;
        backup.transfer_ended(&job.id, job.run, lost).await
    });
    until("ended", async || {
        setup.backup.pending_transfers().is_empty()
    })
    .await;
    let backup = setup.backup.clone();
    let pass = tokio::spawn(async move { backup.run(BackupMode::Foreground).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!pass.is_finished());
    drop(held);
    end.await.unwrap().unwrap();
    let pass = pass.await.unwrap().unwrap();
    assert_eq!(pass.transferring, 0);
    let row = setup.row("a").await.unwrap();
    assert_eq!((row.state, row.attempts), (PhotoState::Waiting, 1));
    assert_eq!(pass.next, Some(row.next_try));
}

/// Off, then on again, while the end of a transfer is looked at: what comes of it says
/// nothing of the transfer given since.
#[tokio::test]
async fn a_late_end_leaves_the_next_transfer_alone() {
    let setup = NativeSetup::new(Phone::with(&[("a", 1000)]), false).await;
    setup.background().await;
    let job = setup.started(1).await.remove(0);
    *setup.fake.held.lock().unwrap() = Some("/ping".into());
    let held = setup.fake.gate.lock().await;
    let backup = setup.backup.clone();
    let end = tokio::spawn(async move {
        let lost = TransferEnd::Lost;
        backup.transfer_ended(&job.id, job.run, lost).await
    });
    until("ended", async || {
        setup.backup.pending_transfers().is_empty()
    })
    .await;
    setup.backup.set_enabled("photos", false).await.unwrap();
    setup.backup.set_enabled("photos", true).await.unwrap();
    setup.background().await;
    // Nothing to cancel: it ended.
    let next = setup.started(1).await.remove(0);
    drop(held);
    end.await.unwrap().unwrap();
    let row = setup.row("a").await.unwrap();
    assert_eq!((row.state, row.run), (PhotoState::Sending, Some(next.run)));
    assert_eq!(setup.backup.pending_transfers(), [next]);
}

#[tokio::test]
async fn transfers_live_through_a_restart() {
    let phone = Phone::with(&[("a", 1), ("b", 2), ("c", 3)]);
    let setup = NativeSetup::new(phone, false).await;
    setup.background().await;
    let jobs = setup.started(3).await;
    let orphan = setup.dir.0.join("bodies").join("12.body");
    let other = setup.dir.0.join("bodies").join("notes.txt");
    std::fs::write(&orphan, b"left by a pass killed").unwrap();
    std::fs::write(&other, b"not the backup's").unwrap();

    let setup = setup.restart().await;
    assert!(!orphan.exists() && other.exists());
    assert_eq!(setup.bodies().len(), 4);
    // Nothing is given twice before the system says what it runs.
    setup.background().await;
    assert!(setup.jobs.lock().unwrap().is_empty());
    // `a` ended while the app was closed, `b` still runs, `c` was dropped by the
    // system, which also runs one nobody knows.
    setup.send(&jobs[0], Answer::Takes).await;
    assert_eq!(setup.state_of("a").await, Some(PhotoState::Done));
    let unknown = PhotoId {
        library: "photos".into(),
        photo: "x".into(),
    };
    let running = [(jobs[1].id.clone(), jobs[1].run), (unknown.clone(), 7)];
    setup.backup.reconcile_transfers(&running).await.unwrap();
    let cancel = TransferEvent::Cancel {
        id: unknown,
        run: 7,
    };
    assert_eq!(setup.told(1).await, [cancel]);
    assert_eq!(setup.state_of("b").await, Some(PhotoState::Sending));
    let row = setup.row("c").await.unwrap();
    assert_eq!((row.state, row.attempts), (PhotoState::Waiting, 0));
    assert!(!jobs[2].body.exists() && jobs[1].body.exists());

    setup.background().await;
    let again = setup.started(1).await.remove(0);
    assert_eq!(again.id, jobs[2].id);
    assert!(again.run > jobs[2].run);
    setup.send(&jobs[1], Answer::Takes).await;
    setup.send(&again, Answer::Takes).await;
    assert_eq!(setup.site.ids(), ["a", "b", "c"]);
    assert_eq!(setup.backup.state().libraries[0].counts.done, 3);
}

/// Opened again without the system's transfers: what it was sending is sent here.
#[tokio::test]
async fn transfers_left_by_the_system_are_sent_here() {
    let setup = NativeSetup::new(Phone::with(&[("a", 1000)]), false).await;
    setup.background().await;
    setup.started(1).await;
    let setup = setup.setup.restart().await;
    assert_eq!(setup.state_of("a").await, Some(PhotoState::Waiting));
    assert_eq!(setup.run().await.sent, 1);
}

/// The pass is stopped while it waits: what the system sends goes on.
#[tokio::test]
async fn a_pass_cancelled_leaves_the_transfers() {
    let setup = NativeSetup::new(Phone::with(&[("a", 1000)]), false).await;
    let backup = setup.backup.clone();
    let pass = tokio::spawn(async move { backup.run(BackupMode::Foreground).await });
    let job = setup.started(1).await.remove(0);
    setup.backup.cancel();
    let pass = pass.await.unwrap().unwrap();
    assert_eq!(
        (pass.stopped, pass.transferring),
        (Some(PassStop::Cancelled), 1)
    );
    assert!(job.body.exists());
    setup.send(&job, Answer::Takes).await;
    assert_eq!(setup.state_of("a").await, Some(PhotoState::Done));
}
