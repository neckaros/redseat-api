//! The full-size photo cache against the mirror's fake server.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{Fetch, Fetched, FromCopy, FullPhoto, FullPhotos, FullPhotosOptions, StoreMode};
use crate::Error;
use crate::app::ServerCopy;
use crate::app::photos::{DecodeOptions, decode, sniff_extension, version_key};
use crate::mirror::MirrorOptions;
use crate::mirror::tests::lock::{PLAIN, serve_vault_file, vault};
use crate::mirror::tests::{FakeServer, TempDir, sample_library, server_api, until};
use crate::types::media::Media;

/// A JPEG header of `w`×`h` with an EXIF orientation, padded to `len` bytes.
fn jpeg(w: u16, h: u16, orientation: u8, len: usize) -> Vec<u8> {
    let mut bytes = vec![0xff, 0xd8];
    bytes.extend(b"\xff\xe1\0\x22Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0");
    bytes.extend([orientation, 0, 0, 0, 0, 0, 0, 0]);
    bytes.extend([0xff, 0xc0, 0, 17, 8]);
    bytes.extend(h.to_be_bytes());
    bytes.extend(w.to_be_bytes());
    bytes.extend([3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    bytes.resize(len.max(bytes.len() + 2), 0);
    bytes.extend([0xff, 0xd9]);
    bytes
}

/// Fetches through the copy, recording the medias asked in order.
struct Recording {
    copy: FromCopy,
    asked: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl Fetch for Recording {
    async fn fetch(&self, library: &str, media: &Media) -> Fetched {
        self.asked.lock().unwrap().push(media.id.clone());
        self.copy.fetch(library, media).await
    }
}

struct Setup {
    dir: TempDir,
    fake: Arc<FakeServer>,
    copy: ServerCopy,
    told: Arc<Mutex<Vec<(String, String)>>>,
}

impl Setup {
    /// The sample library synced, its medias served as `files`.
    async fn new(files: Vec<(&str, Vec<u8>)>) -> Setup {
        let dir = TempDir::new();
        let fake = FakeServer::new(vec![sample_library("photos")]);
        for (id, bytes) in files {
            fake.files.lock().unwrap().insert(id.into(), bytes);
        }
        let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
            .await
            .unwrap();
        let api = Arc::clone(&fake);
        copy.connect(async move { Ok::<_, Error>(server_api(api)) });
        until("synced", async || {
            copy.media("photos", "m3").await.unwrap().is_some()
        })
        .await;
        Setup {
            dir,
            fake,
            copy,
            told: Arc::default(),
        }
    }

    fn folder(&self) -> PathBuf {
        self.dir.0.join("full")
    }

    async fn photos(&self, options: FullPhotosOptions) -> FullPhotos {
        let told = Arc::clone(&self.told);
        FullPhotos::open(
            self.folder(),
            options,
            move |server: &str, library: &str| {
                told.lock()
                    .unwrap()
                    .push((server.to_owned(), library.to_owned()))
            },
        )
        .await
        .unwrap()
    }

    async fn media(&self, id: &str) -> Media {
        self.copy.media("photos", id).await.unwrap().unwrap().item
    }

    fn recording(&self) -> Arc<Recording> {
        Arc::new(Recording {
            copy: FromCopy(self.copy.clone()),
            asked: Mutex::default(),
        })
    }
}

async fn present(photos: &FullPhotos, media: &Media) -> (PathBuf, Option<(u32, u32)>) {
    until("present", async || {
        matches!(
            photos.lookup("s", "photos", media),
            FullPhoto::Present { .. }
        )
    })
    .await;
    match photos.lookup("s", "photos", media) {
        FullPhoto::Present { path, size } => (path, size),
        other => panic!("{other:?}"),
    }
}

/// The files under a folder, by name, partial files included.
fn files_under(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().unwrap().is_dir() {
            names.extend(files_under(&entry.path()));
        } else {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();
    names
}

#[tokio::test]
async fn downloads_a_photo_and_finds_it_again() {
    let file = jpeg(4000, 3000, 6, 500);
    let setup = Setup::new(vec![("m1", file.clone())]).await;
    let photos = setup.photos(FullPhotosOptions::default()).await;
    let m1 = setup.media("m1").await;
    assert_eq!(photos.lookup("s", "photos", &m1), FullPhoto::Missing);

    photos.want("s", &setup.copy, "photos", std::slice::from_ref(&m1), true);
    let (path, size) = present(&photos, &m1).await;
    let version = version_key(&m1, StoreMode::Original);
    assert_eq!(
        path,
        setup
            .folder()
            .join("s/photos")
            .join(format!("m1-{version}.jpg"))
    );
    assert_eq!(size, Some((3000, 4000)), "turned by its orientation");
    assert_eq!(std::fs::read(&path).unwrap(), file);
    assert_eq!(photos.usage(), (file.len() as u64, 1));
    until("told", async || {
        setup.told.lock().unwrap().as_slice() == [("s".to_owned(), "photos".to_owned())]
    })
    .await;
    assert_eq!(
        files_under(&setup.folder()).len(),
        1,
        "no partial file left"
    );

    // A new file is a new version, the mode too.
    let changed = Media {
        md5: Some("other".into()),
        ..m1.clone()
    };
    assert_eq!(photos.lookup("s", "photos", &changed), FullPhoto::Missing);
    assert_ne!(version, version_key(&m1, StoreMode::Displayable));
    let encrypted = Media {
        iv: Some("iv".into()),
        ..m1.clone()
    };
    assert_ne!(version, version_key(&encrypted, StoreMode::Original));

    // Opened again: the file is found, a partial one removed.
    std::fs::write(path.with_extension("jpg.1-1.part"), b"half").unwrap();
    drop(photos);
    let again = setup.photos(FullPhotosOptions::default()).await;
    assert_eq!(
        again.lookup("s", "photos", &m1),
        FullPhoto::Present {
            path: path.clone(),
            size: Some((3000, 4000))
        }
    );
    assert_eq!(
        files_under(&setup.folder()).len(),
        1,
        "the partial file went"
    );

    // Its new version replaces it.
    setup
        .fake
        .files
        .lock()
        .unwrap()
        .insert("m1".into(), jpeg(10, 20, 1, 100));
    again.want(
        "s",
        &setup.copy,
        "photos",
        std::slice::from_ref(&changed),
        true,
    );
    let (new_path, size) = present(&again, &changed).await;
    assert_eq!(size, Some((10, 20)));
    assert_eq!(again.lookup("s", "photos", &m1), FullPhoto::Missing);
    until("the old version removed", async || !path.exists()).await;
    assert!(new_path.exists());
    assert_eq!(again.usage().1, 1);
}

#[tokio::test]
async fn the_shown_one_goes_first_and_failures_wait() {
    let setup = Setup::new(vec![
        ("m1", jpeg(1, 1, 1, 100)),
        ("m2", jpeg(1, 1, 1, 100)),
        ("m3", jpeg(1, 1, 1, 100)),
    ])
    .await;
    let photos = setup
        .photos(FullPhotosOptions {
            concurrent: 1,
            ..Default::default()
        })
        .await;
    let medias = [
        setup.media("m3").await,
        setup.media("m1").await,
        setup.media("m2").await,
    ];
    let recording = setup.recording();
    photos.want_from("s", recording.clone(), "photos", &medias, true);
    for media in &medias {
        present(&photos, media).await;
    }
    assert_eq!(*recording.asked.lock().unwrap(), ["m3", "m1", "m2"]);

    // Not reached: nothing asked.
    let gone = Media {
        md5: Some("newer".into()),
        ..medias[0].clone()
    };
    let recording = setup.recording();
    photos.want_from(
        "s",
        recording.clone(),
        "photos",
        std::slice::from_ref(&gone),
        false,
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(recording.asked.lock().unwrap().is_empty());
    // A file that fails is not asked again until cleared.
    *setup.fake.failing_files.lock().unwrap() = 1;
    photos.want_from(
        "s",
        recording.clone(),
        "photos",
        std::slice::from_ref(&gone),
        true,
    );
    until("failed", async || {
        matches!(photos.lookup("s", "photos", &gone), FullPhoto::Failed(_))
    })
    .await;
    photos.want_from(
        "s",
        recording.clone(),
        "photos",
        std::slice::from_ref(&gone),
        true,
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(recording.asked.lock().unwrap().len(), 1);
    photos.clear_failed();
    assert_eq!(photos.lookup("s", "photos", &gone), FullPhoto::Missing);
    photos.want_from(
        "s",
        recording.clone(),
        "photos",
        std::slice::from_ref(&gone),
        true,
    );
    until("asked again", async || {
        recording.asked.lock().unwrap().len() == 2
    })
    .await;
}

#[tokio::test]
async fn files_past_the_bound_go_sparing_the_wanted_ones() {
    let setup = Setup::new(vec![
        ("m1", jpeg(1, 1, 1, 1000)),
        ("m2", jpeg(1, 1, 1, 1000)),
        ("m3", jpeg(1, 1, 1, 1000)),
    ])
    .await;
    let photos = setup
        .photos(FullPhotosOptions {
            max_bytes: 2500,
            ..Default::default()
        })
        .await;
    let [m1, m2, m3] = [
        setup.media("m1").await,
        setup.media("m2").await,
        setup.media("m3").await,
    ];
    // Three wanted at once: all kept, past the bound.
    let all = [m1.clone(), m2.clone(), m3.clone()];
    photos.want("s", &setup.copy, "photos", &all, true);
    for media in &all {
        present(&photos, media).await;
    }
    assert_eq!(photos.usage().1, 3, "the wanted ones stay");

    // The viewer moves to m3 alone, having shown m2 after m1: the next file landing
    // makes room by the least recently shown.
    photos.lookup("s", "photos", &m1);
    photos.lookup("s", "photos", &m2);
    let changed = Media {
        md5: Some("new".into()),
        ..m3.clone()
    };
    photos.want(
        "s",
        &setup.copy,
        "photos",
        std::slice::from_ref(&changed),
        true,
    );
    present(&photos, &changed).await;
    assert_eq!(photos.lookup("s", "photos", &m1), FullPhoto::Missing);
    assert!(matches!(
        photos.lookup("s", "photos", &m2),
        FullPhoto::Present { .. }
    ));
    assert_eq!(photos.usage().1, 2);
    until("files removed", async || {
        files_under(&setup.folder()).len() == 2
    })
    .await;
}

/// Fetches through the copy once `open` is told.
struct Held {
    copy: FromCopy,
    open: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl Fetch for Held {
    async fn fetch(&self, library: &str, media: &Media) -> Fetched {
        self.open.notified().await;
        self.copy.fetch(library, media).await
    }
}

#[tokio::test]
async fn an_older_version_landing_last_leaves_the_wanted_one() {
    let setup = Setup::new(vec![("m1", jpeg(1, 1, 1, 100))]).await;
    let photos = setup.photos(FullPhotosOptions::default()).await;
    let old = setup.media("m1").await;
    let new = Media {
        md5: Some("new".into()),
        ..old.clone()
    };
    // The old version's download waits; the media changes meanwhile and the new one
    // lands first.
    let held = Arc::new(Held {
        copy: FromCopy(setup.copy.clone()),
        open: tokio::sync::Notify::new(),
    });
    let slow: Arc<dyn Fetch> = held.clone();
    photos.want_from("s", slow, "photos", std::slice::from_ref(&old), true);
    tokio::time::sleep(Duration::from_millis(50)).await;
    photos.want("s", &setup.copy, "photos", std::slice::from_ref(&new), true);
    let (shown, _) = present(&photos, &new).await;

    held.open.notify_one();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        present(&photos, &new).await.0,
        shown,
        "the wanted one stays"
    );
    assert!(shown.exists());
    assert_eq!(photos.lookup("s", "photos", &old), FullPhoto::Missing);
    assert_eq!(photos.usage().1, 1);
    assert_eq!(files_under(&setup.folder()).len(), 1, "the old file went");
}

#[tokio::test]
async fn files_kept_past_the_bound_go_once_no_longer_wanted() {
    let setup = Setup::new(vec![
        ("m1", jpeg(1, 1, 1, 1000)),
        ("m2", jpeg(1, 1, 1, 1000)),
        ("m3", jpeg(1, 1, 1, 1000)),
    ])
    .await;
    let photos = setup
        .photos(FullPhotosOptions {
            max_bytes: 2500,
            ..Default::default()
        })
        .await;
    let all = [
        setup.media("m1").await,
        setup.media("m2").await,
        setup.media("m3").await,
    ];
    photos.want("s", &setup.copy, "photos", &all, true);
    for media in &all {
        present(&photos, media).await;
    }
    assert_eq!(photos.usage().1, 3, "the wanted ones stay");

    // The viewer closes: nothing is wanted, nothing downloads, and the bound holds.
    photos.want("s", &setup.copy, "photos", &[], true);
    assert_eq!(photos.usage().1, 2);
    until("file removed", async || {
        files_under(&setup.folder()).len() == 2
    })
    .await;
}

#[tokio::test]
async fn clearing_all_drops_a_download_under_way() {
    let setup = Setup::new(vec![("m1", jpeg(1, 1, 1, 100)), ("m2", jpeg(1, 1, 1, 100))]).await;
    let photos = setup.photos(FullPhotosOptions::default()).await;
    let (m1, m2) = (setup.media("m1").await, setup.media("m2").await);
    photos.want("s", &setup.copy, "photos", std::slice::from_ref(&m1), true);
    present(&photos, &m1).await;

    // m2's file waits on the server while the cache is cleared.
    let gate = setup.fake.gate.lock().await;
    setup.fake.gate_files.store(true, Ordering::SeqCst);
    photos.want("s", &setup.copy, "photos", std::slice::from_ref(&m2), true);
    tokio::time::sleep(Duration::from_millis(50)).await;
    photos.clear_all().await;
    assert!(!setup.folder().exists(), "the folder went");
    assert_eq!(photos.lookup("s", "photos", &m1), FullPhoto::Missing);
    let told = setup.told.lock().unwrap().len();
    drop(gate);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        files_under(&setup.folder()).is_empty(),
        "nothing written after"
    );
    assert_eq!(photos.lookup("s", "photos", &m2), FullPhoto::Missing);
    assert_eq!(photos.usage(), (0, 0));
    assert_eq!(setup.told.lock().unwrap().len(), told, "nothing told");

    // Asked again, it downloads anew.
    setup.fake.gate_files.store(false, Ordering::SeqCst);
    photos.want("s", &setup.copy, "photos", std::slice::from_ref(&m2), true);
    present(&photos, &m2).await;
}

#[cfg(feature = "heic")]
#[tokio::test]
async fn displayable_turns_a_heic_into_a_jpeg() {
    let heic = include_bytes!("../../../../tests/fixtures/p3.heic").to_vec();
    let png = {
        let mut bytes = Vec::new();
        image::RgbImage::from_pixel(8, 4, image::Rgb([10, 20, 30]))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    };
    let setup = Setup::new(vec![("m1", heic.clone()), ("m2", png.clone())]).await;
    let photos = setup
        .photos(FullPhotosOptions::new(StoreMode::Displayable))
        .await;
    let (m1, m2) = (setup.media("m1").await, setup.media("m2").await);
    photos.want("s", &setup.copy, "photos", &[m1.clone(), m2.clone()], true);
    let (path, size) = present(&photos, &m1).await;
    assert_eq!(path.extension().unwrap(), "jpg");
    // Turned as the HEIC says: 64 × 32 stored, a quarter turn.
    assert_eq!(size, Some((32, 64)));
    let jpeg = std::fs::read(&path).unwrap();
    assert_eq!(sniff_extension(&jpeg), "jpg");
    let decoded = decode(&jpeg, &DecodeOptions::default()).unwrap();
    assert_eq!((decoded.width, decoded.height), (32, 64));
    // A PNG stays as it is.
    let (path, size) = present(&photos, &m2).await;
    assert_eq!(path.extension().unwrap(), "png");
    assert_eq!(size, Some((8, 4)));
    assert_eq!(std::fs::read(&path).unwrap(), png);

    // Kept as it is in the original mode.
    let original = setup.photos(FullPhotosOptions::default()).await;
    original.want("s", &setup.copy, "photos", std::slice::from_ref(&m1), true);
    let (path, size) = present(&original, &m1).await;
    assert_eq!(path.extension().unwrap(), "heic");
    assert_eq!(size, None);
    assert_eq!(std::fs::read(&path).unwrap(), heic);
}

#[tokio::test]
async fn a_file_that_cannot_be_shown_fails_in_displayable() {
    let setup = Setup::new(vec![("m1", b"not an image at all".to_vec())]).await;
    let photos = setup
        .photos(FullPhotosOptions::new(StoreMode::Displayable))
        .await;
    let m1 = setup.media("m1").await;
    photos.want("s", &setup.copy, "photos", std::slice::from_ref(&m1), true);
    until("failed", async || {
        matches!(photos.lookup("s", "photos", &m1), FullPhoto::Failed(_))
    })
    .await;
    let FullPhoto::Failed(reason) = photos.lookup("s", "photos", &m1) else {
        unreachable!()
    };
    assert!(reason.starts_with("This photo cannot be shown"), "{reason}");
    until("told", async || !setup.told.lock().unwrap().is_empty()).await;
}

/// The photos of an encrypted library are kept decrypted only while it is unlocked.
#[tokio::test]
async fn the_photos_of_an_encrypted_library_go_when_it_is_locked() {
    let setup = Setup::new(vec![]).await;
    let fake = FakeServer::new(vec![vault("photos")]);
    serve_vault_file(&fake, "photos");
    let path = setup.dir.0.join("vault.db");
    let open = || async {
        let copy = (ServerCopy::open(MirrorOptions::new(&path), |_: &_| {}).await).unwrap();
        let api = Arc::clone(&fake);
        copy.connect(async move { Ok::<_, Error>(server_api(api)) });
        until("synced", async || {
            copy.media("photos", "e1").await.unwrap().is_some()
                && copy.mirror().library_api("photos").is_some()
        })
        .await;
        (copy.mirror().set_passphrase("photos", "secret").await).unwrap();
        copy
    };
    let copy = open().await;
    let e1 = copy.media("photos", "e1").await.unwrap().unwrap().item;
    let photos = setup.photos(FullPhotosOptions::default()).await;
    let want = |copy: &ServerCopy| {
        photos.want("s", copy, "photos", std::slice::from_ref(&e1), true);
    };
    want(&copy);
    let (kept, _) = present(&photos, &e1).await;
    assert_eq!(std::fs::read(&kept).unwrap(), PLAIN);

    copy.forget_passphrase("photos");
    until("removed", async || files_under(&setup.folder()).is_empty()).await;
    assert_eq!(photos.lookup("s", "photos", &e1), FullPhoto::Missing);
    assert_eq!(photos.usage(), (0, 0));

    // One under way when the library is locked is not kept.
    (copy.mirror().set_passphrase("photos", "secret").await).unwrap();
    fake.gate_files.store(true, Ordering::SeqCst);
    let gate = fake.gate.lock().await;
    want(&copy);
    tokio::time::sleep(Duration::from_millis(50)).await;
    copy.forget_passphrase("photos");
    drop(gate);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(files_under(&setup.folder()).is_empty());

    // Unlocked again: kept again, and removed at the next opening.
    (copy.mirror().set_passphrase("photos", "secret").await).unwrap();
    photos.clear_failed();
    want(&copy);
    present(&photos, &e1).await;
    drop(photos);
    let photos = setup.photos(FullPhotosOptions::default()).await;
    assert!(files_under(&setup.folder()).is_empty());
    assert_eq!(photos.lookup("s", "photos", &e1), FullPhoto::Missing);
}

/// A library's cache cleared: its files only, and what downloads keeps nothing.
#[tokio::test]
async fn clears_the_photos_of_one_library() {
    let setup = Setup::new(vec![
        ("m1", jpeg(40, 30, 1, 500)),
        ("m2", jpeg(4, 3, 1, 500)),
    ])
    .await;
    let photos = setup.photos(FullPhotosOptions::default()).await;
    let (m1, m2) = (setup.media("m1").await, setup.media("m2").await);
    photos.want("s", &setup.copy, "photos", std::slice::from_ref(&m1), true);
    present(&photos, &m1).await;
    photos.clear_library("s", "other").await;
    photos.clear_library("other", "photos").await;
    assert_eq!(photos.usage().1, 1);

    setup.fake.gate_files.store(true, Ordering::SeqCst);
    let gate = setup.fake.gate.lock().await;
    photos.want("s", &setup.copy, "photos", std::slice::from_ref(&m2), true);
    tokio::time::sleep(Duration::from_millis(50)).await;
    photos.clear_library("s", "photos").await;
    drop(gate);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(files_under(&setup.folder()).is_empty());
    assert_eq!(photos.usage(), (0, 0));
    // Asked again, it comes.
    photos.want("s", &setup.copy, "photos", std::slice::from_ref(&m2), true);
    present(&photos, &m2).await;
}

/// A download forgotten by a clear ends after its replacement started: it neither fails
/// it nor takes its place.
#[tokio::test]
async fn a_download_cleared_does_not_end_the_one_that_replaces_it() {
    /// Its first fetch fails, the next gives a photo, each once its gate opens.
    struct TwoFetches {
        gates: [tokio::sync::Semaphore; 2],
        asked: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl Fetch for TwoFetches {
        async fn fetch(&self, _: &str, _: &Media) -> Fetched {
            let ix = self.asked.fetch_add(1, Ordering::SeqCst);
            let _open = self.gates[ix].acquire().await;
            match ix {
                0 => Fetched::Failed("cleared".into()),
                _ => Fetched::Bytes(jpeg(4, 3, 1, 500)),
            }
        }
    }

    let setup = Setup::new(vec![]).await;
    let photos = setup.photos(FullPhotosOptions::default()).await;
    let m1 = setup.media("m1").await;
    let fetches = Arc::new(TwoFetches {
        gates: [const { tokio::sync::Semaphore::const_new(0) }; 2],
        asked: Default::default(),
    });
    let want = || {
        let medias = std::slice::from_ref(&m1);
        photos.want_from("s", Arc::clone(&fetches) as _, "photos", medias, true);
    };
    let asked = |count: usize| {
        let fetches = Arc::clone(&fetches);
        async move {
            until("asked", async || {
                fetches.asked.load(Ordering::SeqCst) == count
            })
            .await
        }
    };
    want();
    asked(1).await;
    photos.clear_library("s", "photos").await;
    want();
    asked(2).await;
    fetches.gates[0].add_permits(1);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(photos.lookup("s", "photos", &m1), FullPhoto::Missing);
    fetches.gates[1].add_permits(1);
    present(&photos, &m1).await;
}
