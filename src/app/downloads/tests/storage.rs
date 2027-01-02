//! The storage limit, and files already on the device taken over.

use base64::Engine as _;

use super::*;
use crate::app::downloads::{
    DownloadSettings, DownloadStorage, ExistingFile, OfflineFile, TakeOver,
};
use crate::mirror::tests::{library_info, media};
use crate::transport::Response;

/// The sample library's medias, their size as the library says it.
async fn sized(sizes: [(&str, Option<usize>); 3]) -> Setup {
    let mut library = sample_library("photos");
    for (item, (id, size)) in library.medias.iter_mut().zip(sizes) {
        assert_eq!(item["id"], id);
        item["size"] = serde_json::json!(size);
    }
    let files = sizes.map(|(id, size)| (id, bytes(size.unwrap_or(500))));
    Setup::of(library, files.into()).await
}

fn limit(downloads: &Downloads, storage_limit: Option<u64>) {
    downloads.set_settings(DownloadSettings {
        storage_limit,
        ..downloads.settings()
    });
}

async fn keep(setup: &Setup, downloads: &Downloads, id: &str) -> crate::Result<()> {
    let media = setup.copy.media("photos", id).await.unwrap().unwrap().item;
    downloads.keep_offline("photos", &media, &film())
}

#[tokio::test]
async fn a_file_past_the_storage_limit_is_refused() {
    let setup = sized([("m1", Some(1000)), ("m2", Some(2000)), ("m3", Some(500))]).await;
    // Without the server, the files stay in line: they still count.
    setup.copy.disconnect();
    let downloads = setup.downloads().await;
    assert_eq!(downloads.storage(), DownloadStorage::default());
    assert_eq!(downloads.storage().left(), None, "no limit at first");
    limit(&downloads, Some(3000));
    keep(&setup, &downloads, "m1").await.unwrap();
    let storage = downloads.storage();
    assert_eq!((storage.used, storage.reserved), (0, 1000));

    // One byte short.
    limit(&downloads, Some(2999));
    let error = keep(&setup, &downloads, "m2").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::StorageLimit);
    assert!(matches!(
        error,
        Error::StorageLimit {
            needed: Some(2000),
            left: 1999,
            ..
        }
    ));
    assert_eq!(
        error.to_string(),
        "This download would pass your storage limit of 2.9 KB."
    );
    assert!(downloads.offline_file("photos", "m2").is_none());
    // Exactly the limit.
    limit(&downloads, Some(3000));
    keep(&setup, &downloads, "m2").await.unwrap();
    assert_eq!(downloads.storage().left(), Some(0));
    // Asked again, it is there already.
    keep(&setup, &downloads, "m2").await.unwrap();
    // Paused, a file keeps its room.
    let m1 = OfflineId::new("photos", "m1");
    downloads.pause(&m1);
    assert!(keep(&setup, &downloads, "m3").await.is_err());
    downloads.resume(&m1).unwrap();

    // Downloaded, they take what they had reserved.
    setup.connect();
    available(&downloads, &m1).await;
    available(&downloads, &OfflineId::new("photos", "m2")).await;
    let storage = downloads.storage();
    assert_eq!((storage.used, storage.reserved), (3000, 0));
    assert_eq!(downloads.page().await.unwrap().used, 3000);

    // Lowered under what is there: nothing is deleted, new files wait for room.
    limit(&downloads, Some(100));
    assert_eq!(downloads.storage().left(), Some(0));
    assert_eq!(downloads.page().await.unwrap().available.len(), 2);
    assert!(keep(&setup, &downloads, "m3").await.is_err());
    drop(downloads);
    let downloads = setup.downloads().await;
    assert_eq!(downloads.settings().storage_limit, Some(100));
    assert!(keep(&setup, &downloads, "m3").await.is_err());
    limit(&downloads, Some(1500));
    assert!(keep(&setup, &downloads, "m3").await.is_err());
    // Room made by a removal.
    downloads
        .remove(&OfflineId::new("photos", "m2"))
        .await
        .unwrap();
    keep(&setup, &downloads, "m3").await.unwrap();
}

/// The files of a library the app hides are left out of what it shows, not of the limit;
/// and a file in line says the size the library gives it.
#[tokio::test]
async fn the_space_is_counted_without_the_hidden_libraries() {
    let setup = sized([("m1", Some(1000)), ("m2", Some(2000)), ("m3", None)]).await;
    setup.copy.disconnect();
    let downloads = setup.downloads().await;
    for id in ["m1", "m3"] {
        keep(&setup, &downloads, id).await.unwrap();
    }
    limit(&downloads, Some(4000));
    let secret = Media {
        id: "s1".into(),
        size: Some(2000),
        ..Default::default()
    };
    downloads.keep_offline("secret", &secret, &film()).unwrap();

    let all = downloads.storage();
    assert_eq!((all.reserved, all.left()), (3000, Some(1000)));
    let shown = downloads.storage_without(&["secret".to_owned()]);
    assert_eq!((shown.reserved, shown.limit), (1000, Some(4000)));
    assert_eq!(downloads.storage_without(&[]), all);

    let file = |library, id| downloads.offline_file(library, id).unwrap();
    let sizes = |file: OfflineFile| (file.total, file.expected);
    assert_eq!(sizes(file("photos", "m1")), (None, Some(1000)));
    assert_eq!(sizes(file("photos", "m3")), (None, None));

    // Downloaded: the server's size.
    setup.connect();
    available(&downloads, &OfflineId::new("photos", "m3")).await;
    assert_eq!(sizes(file("photos", "m3")), (Some(500), Some(500)));
    let shown = downloads.storage_without(&["photos".to_owned()]);
    assert_eq!(shown.used, 0);
}

/// A file that failed or went missing holds no room: to go on, it needs it again.
#[tokio::test]
async fn a_file_tried_again_must_fit_again() {
    let setup = sized([("m1", Some(1000)), ("m2", Some(2000)), ("m3", None)]).await;
    let downloads = setup.downloads().await;
    let m1 = OfflineId::new("photos", "m1");
    keep(&setup, &downloads, "m1").await.unwrap();
    available(&downloads, &m1).await;
    let Some(OfflineSource::File(path)) = downloads.source("photos", "m1").await.unwrap() else {
        panic!("a plain file");
    };
    // Cut to 400 bytes behind the app's back.
    std::fs::write(&path, &bytes(1000)[..400]).unwrap();
    assert!(downloads.source("photos", "m1").await.unwrap().is_none());
    let storage = downloads.storage();
    assert_eq!((storage.used, storage.reserved), (400, 0));

    setup.copy.disconnect();
    limit(&downloads, Some(999));
    let error = downloads.resume(&m1).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::StorageLimit);
    assert!(keep(&setup, &downloads, "m1").await.is_err());
    assert_eq!(
        downloads.offline_file("photos", "m1").unwrap().state,
        OfflineState::Missing
    );
    // Asked again by a media that says another size, or none: the server's counts.
    let media = |size| Media {
        id: "m1".into(),
        size,
        ..Default::default()
    };
    let again = |size| downloads.keep_offline("photos", &media(size), &film());
    assert!(again(Some(10)).is_err());
    limit(&downloads, Some(1000));
    again(None).unwrap();
    let storage = downloads.storage();
    assert_eq!((storage.used, storage.reserved), (400, 600));
    let storage = downloads.storage();
    assert_eq!((storage.used, storage.reserved), (400, 600));

    // Of unknown size: refused under a limit, taken without one.
    limit(&downloads, Some(1 << 40));
    let error = keep(&setup, &downloads, "m3").await.unwrap_err();
    assert!(matches!(error, Error::StorageLimit { needed: None, .. }));
    limit(&downloads, None);
    keep(&setup, &downloads, "m3").await.unwrap();
}

fn existing(setup: &Setup, media: &str, size: usize) -> ExistingFile {
    ExistingFile {
        library: "photos".into(),
        media: media.into(),
        name: format!("{media}.mp4"),
        iv: None,
        target: film(),
        path: setup.dir.0.join("old").join(format!("{media}.mp4")),
        size: size as u64,
    }
}

async fn taken(downloads: &Downloads, files: &[&ExistingFile]) -> Vec<TakeOver> {
    let files = files.iter().map(|file| (*file).clone()).collect();
    let results = downloads.take_over(files).await;
    results.into_iter().map(|result| result.result).collect()
}

#[tokio::test]
async fn files_on_the_device_are_kept_without_downloading_them() {
    let setup = Setup::new(bytes(3000)).await;
    std::fs::create_dir(setup.dir.0.join("old")).unwrap();
    let whole = existing(&setup, "m1", 3000);
    std::fs::write(&whole.path, bytes(3000)).unwrap();
    let missing = existing(&setup, "m2", 3000);
    let short = existing(&setup, "m3", 3000);
    std::fs::write(&short.path, &bytes(3000)[..2999]).unwrap();
    let mut empty = existing(&setup, "m4", 0);
    empty.path = setup.dir.0.join("old").join("empty.mp4");
    std::fs::write(&empty.path, b"").unwrap();
    let folder = ExistingFile {
        path: setup.dir.0.join("old"),
        ..existing(&setup, "m5", 3000)
    };

    let downloads = setup.downloads().await;
    limit(&downloads, Some(10));
    let all = [&whole, &missing, &short, &empty, &folder];
    assert_eq!(
        taken(&downloads, &all).await,
        [
            TakeOver::Taken,
            TakeOver::Missing,
            TakeOver::WrongSize { found: 2999 },
            TakeOver::WrongSize { found: 0 },
            TakeOver::Missing,
        ]
    );
    // Moved, the others left where they are, and only the whole one listed.
    assert!(!whole.path.exists() && short.path.exists() && empty.path.exists());
    let files = downloads.offline_files();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].state, OfflineState::Available);
    assert_eq!((files[0].received, files[0].total), (3000, Some(3000)));
    assert_eq!(downloads.storage().used, 3000);
    let played = async |downloads: &Downloads| {
        let Some(OfflineSource::File(path)) = downloads.source("photos", "m1").await.unwrap()
        else {
            panic!("a plain file");
        };
        std::fs::read(path).unwrap()
    };
    assert_eq!(played(&downloads).await, bytes(3000));

    // Given again, also with a file at its place: nothing is lost or doubled.
    std::fs::write(&whole.path, b"another").unwrap();
    assert_eq!(taken(&downloads, &[&whole]).await, [TakeOver::AlreadyKept]);
    assert!(whole.path.exists());
    drop(downloads);
    let downloads = setup.downloads().await;
    assert_eq!(taken(&downloads, &[&whole]).await, [TakeOver::AlreadyKept]);
    assert_eq!(downloads.offline_files().len(), 1);
    assert_eq!(played(&downloads).await, bytes(3000));
    // Nothing was asked of the server.
    assert!(setup.fake.ranges.lock().unwrap().is_empty());
}

/// Killed after a file was moved and before it was recorded, the next call finds it; a
/// partial one there is never taken for it.
#[tokio::test]
async fn a_take_over_cut_short_goes_on() {
    let setup = Setup::new(bytes(3000)).await;
    std::fs::create_dir(setup.dir.0.join("old")).unwrap();
    let file = existing(&setup, "m1", 3000);
    std::fs::write(&file.path, bytes(3000)).unwrap();
    {
        let downloads = setup.downloads().await;
        assert_eq!(taken(&downloads, &[&file]).await, [TakeOver::Taken]);
    }
    std::fs::write(setup.folder().join("offline.json"), "[]").unwrap();
    let downloads = setup.downloads().await;
    assert!(downloads.offline_files().is_empty());
    assert_eq!(taken(&downloads, &[&file]).await, [TakeOver::Taken]);
    assert_eq!(
        downloads.offline_file("photos", "m1").unwrap().state,
        OfflineState::Available
    );

    let partial = existing(&setup, "m2", 3000);
    let kept_at = setup.folder().join("files").join("photos.m2.mp4");
    std::fs::write(&kept_at, b"part").unwrap();
    assert_eq!(taken(&downloads, &[&partial]).await, [TakeOver::Missing]);
    // The whole file takes the place of the partial one.
    std::fs::write(&partial.path, bytes(3000)).unwrap();
    assert_eq!(taken(&downloads, &[&partial]).await, [TakeOver::Taken]);
    assert_eq!(std::fs::read(&kept_at).unwrap(), bytes(3000));
}

/// A media being downloaded keeps its download.
#[tokio::test]
async fn a_media_in_line_keeps_its_download() {
    let setup = Setup::new(bytes(3000)).await;
    std::fs::create_dir(setup.dir.0.join("old")).unwrap();
    let media = setup.media().await;
    setup.copy.disconnect();
    let downloads = setup.downloads().await;
    downloads.keep_offline("photos", &media, &film()).unwrap();
    let file = existing(&setup, "m3", 3000);
    std::fs::write(&file.path, bytes(3000)).unwrap();
    assert_eq!(taken(&downloads, &[&file]).await, [TakeOver::AlreadyKept]);
    assert!(file.path.exists());
    setup.connect();
    available(&downloads, &OfflineId::new("photos", "m3")).await;
}

/// Asked for while its file was being moved: the file is there, so nothing is downloaded,
/// and what that download began under another name is deleted.
#[tokio::test]
async fn a_media_asked_during_its_take_over_is_available() {
    let setup = Setup::new(bytes(3000)).await;
    let mut media = setup.media().await;
    media.name = "film.mkv".into();
    setup.copy.disconnect();
    let downloads = setup.downloads().await;
    downloads.keep_offline("photos", &media, &film()).unwrap();
    let files = setup.folder().join("files");
    let begun = files.join(file_name("photos", &media, false));
    std::fs::write(&begun, b"part").unwrap();

    let moved = files.join("photos.m3.mp4");
    assert_ne!(begun, moved);
    std::fs::write(&moved, bytes(3000)).unwrap();
    let mut record = crate::app::downloads::lock(&downloads.shared.state).offline[0]
        .record
        .clone();
    record.file = "photos.m3.mp4".into();
    record.total = Some(3000);
    record.status = crate::app::downloads::Stored::Completed;
    downloads.record_whole(record).await;

    let kept = downloads.offline_files();
    assert_eq!(kept.len(), 1);
    assert_eq!(
        (&kept[0].state, kept[0].received),
        (&OfflineState::Available, 3000)
    );
    let source = downloads.source("photos", "m3").await.unwrap();
    assert!(matches!(source, Some(OfflineSource::File(path)) if path == moved));
    assert!(!begun.exists());
    // The server back, nothing more is asked of it.
    setup.connect();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(setup.fake.ranges.lock().unwrap().is_empty());
}

/// The phone keeps an encrypted library's file as the server serves it, its data alone:
/// taken over as it is, it plays decrypted once the library is unlocked.
#[tokio::test]
async fn an_encrypted_file_taken_over_plays() {
    let key = redseat_crypto::derive_key("secret");
    let iv = redseat_crypto::random_iv().unwrap();
    let plain = bytes(5003);
    let data = redseat_crypto::encrypt_buffer(&key, &iv, &plain);
    // What the passphrase is checked on.
    let thumb = redseat_crypto::encrypt_buffer(&key, &iv, b"\xff\xd8 a jpeg thumbnail");
    let iv = base64::engine::general_purpose::STANDARD.encode(iv);
    let mut item = media("e1", 10, serde_json::json!({}));
    item["iv"] = serde_json::json!(iv);
    item["size"] = serde_json::json!(data.len());
    item["thumbsize"] = serde_json::json!(thumb.len());
    let library = FakeLibrary {
        info: library_info("photos", true),
        medias: vec![item],
        thumbs: HashMap::from([("e1".to_owned(), thumb)]),
        ..Default::default()
    };
    let setup = Setup::of(library, HashMap::new()).await;
    std::fs::create_dir(setup.dir.0.join("old")).unwrap();
    let file = ExistingFile {
        iv: Some(iv),
        ..existing(&setup, "e1", data.len())
    };
    std::fs::write(&file.path, &data).unwrap();

    let downloads = setup.downloads().await;
    let broken_iv = ExistingFile {
        iv: Some("not an iv".into()),
        ..file.clone()
    };
    // The plain file's size, not whole blocks.
    let decrypted = ExistingFile {
        size: plain.len() as u64,
        ..file.clone()
    };
    for refused in taken(&downloads, &[&broken_iv, &decrypted]).await {
        assert!(matches!(refused, TakeOver::Failed { .. }), "{refused:?}");
    }
    assert!(file.path.exists() && downloads.offline_files().is_empty());

    assert_eq!(taken(&downloads, &[&file]).await, [TakeOver::Taken]);
    let locked = downloads.source("photos", "e1").await.unwrap_err();
    assert_eq!(locked.kind(), ErrorKind::PassphraseRequired);
    let mirror = setup.copy.mirror();
    mirror.set_passphrase("photos", "secret").await.unwrap();
    let Some(OfflineSource::Encrypted(reader)) = downloads.source("photos", "e1").await.unwrap()
    else {
        panic!("an encrypted file");
    };
    assert_eq!(reader.read_at(0, 10_000).await.unwrap(), plain);
    assert_eq!(reader.read_at(4000, 100).await.unwrap(), plain[4000..4100]);
    // On disk it stays encrypted.
    let kept_at = setup.folder().join("files").join("photos.e1.enc");
    assert_eq!(std::fs::read(kept_at).unwrap(), data);
}

/// With a keyring, the file is kept as the server has it, whole.
#[tokio::test]
async fn a_file_of_a_library_with_a_keyring_is_kept_and_plays() {
    use crate::test_support::vault::{Vault, infos_of};

    let library = FakeLibrary::empty(library_info("photos", true));
    let setup = Setup::of(library, HashMap::new()).await;
    let vault = Vault::empty("photos");
    vault.serve(&setup.fake);
    let mirror = setup.copy.mirror();
    until("connected", async || mirror.library_api("photos").is_some()).await;
    mirror.create_keyring("photos", "new words").await.unwrap();
    let plain = bytes(CHUNK as usize + 5000);
    let keys = mirror.keys("photos").unwrap();
    let infos = infos_of("film.mp4", &plain, Default::default());
    let media = vault.add(keys.ring().unwrap(), &infos, &plain).await;
    let media = setup.copy.reveal("photos", media);
    assert_eq!(media.name, "film.mp4");
    let stored = vault.state().files[&media.id].clone();
    (setup.fake.files.lock().unwrap()).insert(media.id.clone(), stored.clone());

    let downloads = setup.downloads().await;
    downloads.keep_offline("photos", &media, &film()).unwrap();
    let id = OfflineId::new("photos", &media.id);
    available(&downloads, &id).await;
    let file = format!("photos.{}.enc", media.id);
    let kept = std::fs::read(setup.folder().join("files").join(file)).unwrap();
    assert_eq!(kept, stored);
    // Opened again without the server.
    drop(downloads);
    setup.copy.disconnect();
    let downloads = setup.downloads().await;
    let Some(OfflineSource::Encrypted(reader)) =
        downloads.source("photos", &media.id).await.unwrap()
    else {
        panic!("an encrypted file");
    };
    assert_eq!(reader.len(), plain.len() as u64);
    assert_eq!(
        reader.read_at(65_000, 2000).await.unwrap(),
        plain[65_000..67_000]
    );
}

/// A file cut on the device was then encrypted again on the server, in the second
/// version: what was here of the former one is not its beginning.
#[tokio::test]
async fn a_file_replaced_on_the_server_starts_again() {
    use crate::test_support::vault::{Vault, infos_of};

    let library = FakeLibrary::empty(library_info("photos", true));
    let setup = Setup::of(library, HashMap::new()).await;
    let vault = Vault::empty("photos");
    vault.serve(&setup.fake);
    let mirror = setup.copy.mirror();
    until("connected", async || mirror.library_api("photos").is_some()).await;
    mirror.create_keyring("photos", "new words").await.unwrap();
    let plain = bytes(9000);
    let keys = mirror.keys("photos").unwrap();
    let infos = infos_of("film.mp4", &plain, Default::default());
    let media = vault.add(keys.ring().unwrap(), &infos, &plain).await;
    let stored = vault.state().files[&media.id].clone();

    let before = Media {
        id: media.id.clone(),
        iv: Some(base64::engine::general_purpose::STANDARD.encode([1; 16])),
        ..Default::default()
    };
    let downloads = setup.downloads().await;
    downloads.keep_offline("photos", &before, &film()).unwrap();
    let id = OfflineId::new("photos", &media.id);
    available(&downloads, &id).await;
    drop(downloads);
    let path = (setup.folder().join("files")).join(format!("photos.{}.enc", media.id));
    std::fs::write(&path, bytes(4000)).unwrap();
    let downloads = setup.downloads().await;
    let missing = downloads.offline_file("photos", &media.id).unwrap();
    assert_eq!(missing.state, OfflineState::Missing);

    let media = setup.copy.reveal("photos", media.clone());
    // Refused, it stays as it is.
    limit(&downloads, Some(5000));
    let refused = downloads.keep_offline("photos", &media, &film());
    assert_eq!(refused.unwrap_err().kind(), ErrorKind::StorageLimit);
    assert_eq!(std::fs::read(&path).unwrap().len(), 4000);
    limit(&downloads, None);
    downloads.keep_offline("photos", &media, &film()).unwrap();
    available(&downloads, &id).await;
    assert_eq!(std::fs::read(&path).unwrap(), stored);
    let Some(OfflineSource::Encrypted(reader)) =
        downloads.source("photos", &media.id).await.unwrap()
    else {
        panic!("an encrypted file");
    };
    assert_eq!(reader.read_at(0, 9000).await.unwrap(), plain);
}

/// The same when it only goes on: an encrypted file begins as no other.
#[tokio::test]
async fn a_download_goes_on_with_the_same_encrypted_file_only() {
    use crate::crypto::v2::{Subject, encrypt_object};
    use crate::test_support::vault::{Vault, infos_of};

    let library = FakeLibrary::empty(library_info("photos", true));
    let setup = Setup::of(library, HashMap::new()).await;
    let vault = Vault::empty("photos");
    vault.serve(&setup.fake);
    let mirror = setup.copy.mirror();
    until("connected", async || mirror.library_api("photos").is_some()).await;
    mirror.create_keyring("photos", "new words").await.unwrap();
    let plain = bytes(9000);
    let keys = mirror.keys("photos").unwrap();
    let ring = keys.ring().unwrap();
    let infos = infos_of("film.mp4", &plain, Default::default());
    let media = vault.add(ring, &infos, &plain).await;
    let id = OfflineId::new("photos", &media.id);
    let path = (setup.folder().join("files")).join(format!("photos.{}.enc", media.id));
    let first = Media {
        id: media.id.clone(),
        iv: Some(base64::engine::general_purpose::STANDARD.encode([1; 16])),
        ..Default::default()
    };
    for asked in [media.clone(), first] {
        // As long, and encrypted again.
        let again = || {
            let key = &ring.keys().current;
            encrypt_object(&Subject::media(&media.id), key, &plain).unwrap()
        };
        let (old, new) = (again(), again());
        assert_eq!(old.len(), new.len());
        let serve = |data: &[u8]| {
            vault.state().files.insert(media.id.clone(), data.to_vec());
        };
        serve(&old);
        let mut downloads = setup.downloads().await;
        downloads.keep_offline("photos", &asked, &film()).unwrap();
        available(&downloads, &id).await;
        for (cut, served) in [(4000, &old), (4000, &new), (20, &old), (old.len(), &new)] {
            drop(downloads);
            // Whole, it is missing for its size alone: one byte more.
            let mut here = std::fs::read(&path).unwrap();
            here.truncate(cut);
            here.resize(cut + usize::from(cut == old.len()), 0);
            std::fs::write(&path, &here).unwrap();
            downloads = setup.downloads().await;
            let missing = downloads.offline_file("photos", &media.id).unwrap();
            assert_eq!(missing.state, OfflineState::Missing);
            serve(served);
            downloads.resume(&id).unwrap();
            available(&downloads, &id).await;
            assert_eq!(&std::fs::read(&path).unwrap(), served, "cut at {cut}");
            let source = downloads.source("photos", &media.id).await.unwrap();
            let Some(OfflineSource::Encrypted(reader)) = source else {
                panic!("an encrypted file");
            };
            assert_eq!(reader.read_at(0, 9000).await.unwrap(), plain);
        }
        // Sent by the system: where it is told to begin.
        for (served, offset) in [(&new, 4000), (&old, 0)] {
            drop(downloads);
            std::fs::write(&path, &new[..4000]).unwrap();
            serve(served);
            let transfers;
            (downloads, transfers) = setup.native_downloads().await;
            downloads.resume(&id).unwrap();
            until("given", async || !transfers.lock().unwrap().is_empty()).await;
            let TransferEvent::Start(job) = transfers.lock().unwrap().remove(0) else {
                panic!("a start");
            };
            assert_eq!(job.offset, offset);
            downloads.pause(&id);
        }
        downloads.remove(&id).await.unwrap();
    }
}

/// Replaced between two parts of a download, a file starts over.
#[tokio::test]
async fn a_file_replaced_during_its_download_starts_over() {
    let setup = Setup::of(sample_library("photos"), HashMap::new()).await;
    let size = CHUNK as usize + 1000;
    let (old, new) = (vec![1; size], vec![2; size]);
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let file = new.clone();
    *setup.fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &Request| {
        if request.path != "/libraries/photos/medias/m1" {
            return None;
        }
        let first = asked.fetch_add(1, Ordering::Relaxed) == 0;
        let (data, version) = if first { (&old, "a") } else { (&file, "b") };
        let range = request.headers.iter().find(|(name, _)| name == "Range");
        let (from, to) = (range.unwrap().1.strip_prefix("bytes="))
            .and_then(|range| range.split_once('-'))
            .unwrap();
        let from: usize = from.parse().unwrap();
        let to = (to.parse::<usize>().unwrap() + 1).min(size);
        Some(Ok(Response {
            status: 206,
            headers: vec![
                ("etag".into(), format!("\"{version}\"")),
                (
                    "content-range".into(),
                    format!("bytes {from}-{}/{size}", to - 1),
                ),
            ],
            body: data[from..to].to_vec(),
        }))
    }));
    let downloads = setup.downloads().await;
    keep(&setup, &downloads, "m1").await.unwrap();
    available(&downloads, &OfflineId::new("photos", "m1")).await;
    let kept = std::fs::read_dir(setup.folder().join("files")).unwrap();
    let path = kept.map(|file| file.unwrap().path()).next().unwrap();
    assert!(std::fs::read(path).unwrap() == new);
}
