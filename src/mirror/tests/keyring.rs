//! Encrypted libraries with a keyring: made, changed and followed from one device to
//! another, what is written in them, and what is found by the records of their medias.

use super::lock::{PLAIN, vault as first_version};
use super::*;
use crate::ErrorKind;
use crate::crypto::v2::{ItemType, OpenKeyring};
use crate::library_keys::{LibraryKeys, keyring_text};
use crate::test_support::vault::{
    FIRST_PASSPHRASE, PASSPHRASE, Vault, infos_of, read_record, ring,
};
use crate::texts::{Texts as _, UNREADABLE};
use crate::types::media::MediaForUpdate;

/// A device with a copy of the libraries of `fake`.
struct Device {
    _dir: TempDir,
    mirror: Mirror,
}

impl Device {
    async fn of(fake: &Arc<FakeServer>) -> Device {
        let dir = TempDir::new();
        let options = MirrorOptions::new(dir.0.join("mirror.db"));
        let mirror = Mirror::open(options).await.unwrap();
        let device = Device { _dir: dir, mirror };
        device.connect(fake).await;
        device
    }

    /// Connected, its libraries listed and synced (one device at a time has the events).
    async fn connect(&self, fake: &Arc<FakeServer>) {
        let before = synced_at(&self.mirror, "lib");
        self.mirror.connect(server_api(fake.clone()));
        synced(&self.mirror, "lib", before).await;
        self.mirror.wait_idle().await;
    }
}

fn kind<T: std::fmt::Debug>(result: crate::Result<T>) -> ErrorKind {
    result.unwrap_err().kind()
}

fn state(mirror: &Mirror) -> KeyringState {
    mirror.keyring_state("lib").unwrap()
}

/// A library `lib` with a keyring: its server, and a device with it unlocked.
async fn with_keyring(ring: &OpenKeyring) -> (Arc<Vault>, Setup) {
    let vault = Vault::new(ring);
    let setup = setup(vec![FakeLibrary::empty(library_info("lib", true))], |_| {}).await;
    vault.serve(&setup.fake);
    setup.mirror.connect(server_api(setup.fake.clone()));
    synced(&setup.mirror, "lib", None).await;
    setup
        .mirror
        .set_passphrase("lib", PASSPHRASE)
        .await
        .unwrap();
    (vault, setup)
}

async fn sync_again(setup: &Setup) {
    let before = synced_at(&setup.mirror, "lib");
    tokio::time::sleep(Duration::from_millis(5)).await;
    setup.mirror.sync_library("lib");
    synced(&setup.mirror, "lib", before).await;
}

fn at(lat: f64, long: f64) -> MediaForUpdate {
    MediaForUpdate {
        lat: Some(lat),
        long: Some(long),
        created: Some(1000),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_library_gets_its_keyring_and_other_devices_ask_for_the_new_passphrase() {
    let fake = FakeServer::new(vec![first_version("lib")]);
    Vault::empty("lib").serve(&fake);
    let other = Device::of(&fake).await;
    (other.mirror.set_passphrase("lib", FIRST_PASSPHRASE).await).unwrap();
    other.mirror.disconnect();

    let admin = Device::of(&fake).await;
    let mirror = &admin.mirror;
    // Its medias would never be read again.
    let locked = mirror.create_keyring("lib", PASSPHRASE).await;
    assert_eq!(kind(locked), ErrorKind::PassphraseRequired);
    mirror
        .set_passphrase("lib", FIRST_PASSPHRASE)
        .await
        .unwrap();
    assert!(!state(mirror).created && state(mirror).first_version);
    let empty = mirror.create_keyring("lib", " ").await;
    assert_eq!(kind(empty), ErrorKind::InvalidPassphrase);
    mirror.create_keyring("lib", PASSPHRASE).await.unwrap();
    let expected = KeyringState {
        created: true,
        unlocked: true,
        to_confirm: false,
        first_version: true,
    };
    assert_eq!(state(mirror), expected);
    let again = mirror.create_keyring("lib", "others").await;
    assert_eq!(kind(again), ErrorKind::ChangedSinceRead);
    // What it has is still read.
    let e1 = mirror.media("lib", "e1").await.unwrap().unwrap().item;
    assert_eq!(mirror.thumb("lib", &e1).await.unwrap(), PLAIN);
    let mut shown = e1.clone();
    shown.reveal(&mirror.keys("lib").unwrap());
    assert_eq!(shown.name, "Holidays.jpg");
    mirror.disconnect();

    other.connect(&fake).await;
    let mirror = &other.mirror;
    assert!(!mirror.has_passphrase("lib"));
    assert!(state(mirror).created && !state(mirror).unlocked);
    let former = mirror.set_passphrase("lib", FIRST_PASSPHRASE).await;
    assert_eq!(kind(former), ErrorKind::InvalidPassphrase);
    mirror.set_passphrase("lib", PASSPHRASE).await.unwrap();
    assert_eq!(mirror.thumb("lib", &e1).await.unwrap(), PLAIN);

    // A server that no longer lists it: the first version is not gone back to.
    mirror.disconnect();
    fake.edit("lib", |library| library.info["keyring"] = json!(null));
    other.connect(&fake).await;
    assert!(mirror.has_passphrase("lib"), "what is unlocked stays");
    mirror.forget_passphrase("lib");
    let former = mirror.set_passphrase("lib", FIRST_PASSPHRASE).await;
    assert_eq!(kind(former), ErrorKind::Crypto);
}

#[tokio::test]
async fn a_keyring_never_keeps_a_wrong_first_passphrase() {
    let named = |passphrase: &str| {
        let key = crate::crypto::derive_text_key(passphrase);
        json!(crate::crypto::encrypt_text(&key, "A name").unwrap())
    };
    let sample = sample_library("lib");
    let item = |mut item: Value, id: &str, name: Value| {
        item["id"] = json!(id);
        item["name"] = name;
        item
    };
    let right = || named(FIRST_PASSPHRASE);
    let library = || FakeLibrary::empty(library_info("lib", true));
    // None has a thumbnail to check the passphrase on.
    let mut media = item(sample.medias[0].clone(), "m", right());
    media["thumbsize"] = json!(null);
    let tag = |id: &str, name: Value| item(sample.tags[0].clone(), id, name);
    let libraries = [
        (
            "medias",
            FakeLibrary {
                medias: vec![media],
                ..library()
            },
        ),
        (
            "series",
            FakeLibrary {
                series: vec![item(sample.series[0].clone(), "s", right())],
                ..library()
            },
        ),
        (
            "movies",
            FakeLibrary {
                movies: vec![item(sample.movies[0].clone(), "f", right())],
                ..library()
            },
        ),
        (
            "books",
            FakeLibrary {
                books: vec![item(sample.books[0].clone(), "b", right())],
                ..library()
            },
        ),
        (
            "a name the wrong one reads",
            FakeLibrary {
                tags: vec![
                    tag("1", right()),
                    tag("2", named("typo")),
                    tag("3", right()),
                ],
                ..library()
            },
        ),
    ];
    for (what, library) in libraries {
        let fake = FakeServer::new(vec![library]);
        Vault::empty("lib").serve(&fake);
        let device = Device::of(&fake).await;
        let mirror = &device.mirror;
        mirror.set_passphrase("lib", "typo").await.unwrap();
        let wrong = mirror.create_keyring("lib", PASSPHRASE).await;
        assert_eq!(kind(wrong), ErrorKind::InvalidPassphrase, "{what}");
        assert!(!state(mirror).created, "{what}");
        mirror
            .set_passphrase("lib", FIRST_PASSPHRASE)
            .await
            .unwrap();
        let made = mirror.create_keyring("lib", PASSPHRASE).await;
        assert!(made.is_ok(), "{what}: {made:?}");
    }
}

#[tokio::test]
async fn a_passphrase_changed_elsewhere_keeps_the_library_unlocked() {
    let first = ring(false);
    let (vault, setup) = with_keyring(&first).await;
    let mirror = &setup.mirror;
    mirror.disconnect();
    let admin = Device::of(&setup.fake).await;
    admin
        .mirror
        .set_passphrase("lib", PASSPHRASE)
        .await
        .unwrap();
    (admin.mirror.change_passphrase("lib", "newer words").await).unwrap();
    assert_ne!(vault.state().keyring, Some(keyring_text(first.keyring())));
    admin.mirror.disconnect();

    let before = synced_at(mirror, "lib");
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", before).await;
    assert!(mirror.has_passphrase("lib"));
    mirror.disconnect();
    // Offline, and after a restart: the new one only.
    let opened = Mirror::open(MirrorOptions::new(&setup.path)).await.unwrap();
    let former = opened.set_passphrase("lib", PASSPHRASE).await;
    assert_eq!(kind(former), ErrorKind::InvalidPassphrase);
    opened.set_passphrase("lib", "newer words").await.unwrap();

    // The former keyring given back: refused, by the one unlocked too.
    (setup.fake).edit("lib", |library| {
        library.info["keyring"] = json!(keyring_text(first.keyring()));
    });
    let before = synced_at(&opened, "lib");
    opened.connect(server_api(setup.fake.clone()));
    synced(&opened, "lib", before).await;
    assert!(opened.has_passphrase("lib"));
    opened.forget_passphrase("lib");
    let former = opened.set_passphrase("lib", PASSPHRASE).await;
    assert_eq!(kind(former), ErrorKind::Crypto);
}

#[tokio::test]
async fn the_recovery_key_opens_a_library_whose_passphrase_is_lost() {
    let (_, setup) = with_keyring(&ring(false)).await;
    let mirror = &setup.mirror;
    let recovery = mirror.recovery_key("lib").unwrap();
    mirror.forget_passphrase("lib");
    assert_eq!(
        kind(mirror.recovery_key("lib")),
        ErrorKind::PassphraseRequired
    );
    let other = ring(false).keys().current.recovery_key().to_string();
    assert!(
        mirror
            .unlock_with_recovery_key("lib", &other)
            .await
            .is_err()
    );
    assert!(
        mirror
            .unlock_with_recovery_key("lib", "words")
            .await
            .is_err()
    );
    assert!(!mirror.has_passphrase("lib"));
    (mirror.unlock_with_recovery_key("lib", &recovery).await).unwrap();
    mirror
        .change_passphrase("lib", "found again")
        .await
        .unwrap();
    mirror.forget_passphrase("lib");
    mirror.set_passphrase("lib", "found again").await.unwrap();
    // The same key: what was kept of it still opens.
    assert_eq!(mirror.recovery_key("lib").unwrap(), recovery);
}

/// Restored from a backup, a library has another id than the one in its keyring.
#[tokio::test]
async fn a_restored_library_is_read_then_written_once_confirmed() {
    let ring = OpenKeyring::create("former", PASSPHRASE, None).unwrap();
    let keys = LibraryKeys::of_keyring("former", ring.clone());
    let mut library = FakeLibrary::empty(library_info("lib", true));
    library.people = vec![to_value(Person {
        id: "alice".into(),
        name: keys.write_text(ItemType::Person, "Alice").unwrap(),
        modified: 10,
        ..Default::default()
    })];
    let setup = setup(vec![library], |_| {}).await;
    Vault::new(&ring).serve(&setup.fake);
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.set_passphrase("lib", PASSPHRASE).await.unwrap();
    assert!(state(mirror).to_confirm);
    let mut alice = mirror.person("lib", "alice").await.unwrap().unwrap();
    alice.reveal(&mirror.keys("lib").unwrap());
    assert_eq!(alice.name, "Alice");

    let rename = Action::PersonUpdate {
        person: "alice".into(),
        data: Box::new(PersonChange {
            name: Some("Alicia".into()),
            ..Default::default()
        }),
    };
    mirror.queue("lib", vec![rename]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let waiting = &mirror.actions(None)[0];
    assert_eq!(
        (waiting.status, waiting.attempts),
        (ActionStatus::Pending, 0)
    );
    let wrong = mirror.confirm_library("lib", "wrong").await;
    assert_eq!(kind(wrong), ErrorKind::InvalidPassphrase);
    mirror.confirm_library("lib", PASSPHRASE).await.unwrap();
    assert!(!state(mirror).to_confirm);
    sent(mirror).await;
    setup.fake.edit("lib", |library| {
        let name = library.people[0]["name"].as_str().unwrap();
        let read = mirror
            .keys("lib")
            .unwrap()
            .read_text(ItemType::Person, name);
        assert_eq!(read.as_deref(), Some("Alicia"));
    });
}

#[tokio::test]
async fn changes_of_a_media_go_in_its_record() {
    let ring = ring(false);
    let (vault, setup) = with_keyring(&ring).await;
    let mirror = &setup.mirror;
    let infos = infos_of("a.jpg", b"a photo", at(48., 2.));
    let id = vault.add(&ring, &infos, b"a photo").await.id;
    vault.serve(&setup.fake);
    sync_again(&setup).await;
    mirror.disconnect();
    let edits = vec![
        Action::MediaRename {
            media: id.clone(),
            name: "b.jpg".into(),
        },
        Action::MediaLocation {
            media: id.clone(),
            lat: 10.,
            long: 20.,
        },
        Action::MediaCreated {
            media: id.clone(),
            created: 5,
        },
    ];
    mirror.queue("lib", edits).await.unwrap();
    let shown = async || {
        let mut media = mirror.media("lib", &id).await.unwrap().unwrap().item;
        media.reveal(&mirror.keys("lib").unwrap());
        (media.name, media.lat, media.created)
    };
    let expected = ("b.jpg".to_owned(), Some(10.), Some(5));
    assert_eq!(shown().await, expected, "typed here, not sent yet");
    mirror.connect(server_api(setup.fake.clone()));
    sent(mirror).await;
    mirror.wait_idle().await;
    let stored = vault.media(&id);
    assert_eq!(stored["name"], format!("{id}.bin"));
    assert!(stored["lat"].is_null());
    assert_eq!(stored["created"], 5);
    let record = read_record(&ring, &stored);
    assert_eq!(
        (&record["name"], &record["lat"]),
        (&json!("b.jpg"), &json!(10.))
    );
    sync_again(&setup).await;
    assert_eq!(shown().await, expected);
}

/// Whoever holds the server can write in clear what it should not know: none of it is
/// shown.
#[tokio::test]
async fn what_the_server_says_in_clear_is_not_shown() {
    let ring = ring(false);
    let (vault, setup) = with_keyring(&ring).await;
    let mirror = &setup.mirror;
    let infos = infos_of("a.jpg", b"a photo", at(48., 2.));
    let id = vault.add(&ring, &infos, b"a photo").await.id;
    {
        let mut state = vault.state();
        state.medias[0]["name"] = json!("fake.jpg");
        state.medias[0]["lat"] = json!(1.);
    }
    vault.serve(&setup.fake);
    setup.fake.edit("lib", |library| {
        library.people = vec![to_value(Person {
            id: "mallory".into(),
            name: "Mallory".into(),
            modified: 10,
            ..Default::default()
        })];
    });
    sync_again(&setup).await;
    let mallory = mirror.person("lib", "mallory").await.unwrap().unwrap();
    assert_eq!(mallory.name, UNREADABLE);
    let mut media = mirror.media("lib", &id).await.unwrap().unwrap().item;
    media.reveal(&mirror.keys("lib").unwrap());
    assert_eq!((media.name.as_str(), media.lat), ("a.jpg", Some(48.)));
}

#[tokio::test]
async fn the_map_is_made_from_the_records_while_unlocked() {
    let ring = ring(false);
    let (vault, setup) = with_keyring(&ring).await;
    let mirror = &setup.mirror;
    let mut ids = Vec::new();
    for (name, infos) in [
        ("paris", at(48.8, 2.3)),
        ("paris too", at(48.9, 2.4)),
        ("sydney", at(-33.8, 151.2)),
        ("nowhere", MediaForUpdate::default()),
    ] {
        let infos = infos_of(name, name.as_bytes(), infos);
        ids.push(vault.add(&ring, &infos, name.as_bytes()).await.id);
    }
    vault.serve(&setup.fake);
    sync_again(&setup).await;
    let area = MediaQuery {
        gps_square: vec![0., 40., 10., 50.],
        ..Default::default()
    };
    let cells = async |query: &MediaQuery| {
        let cells = mirror.media_geo("lib", query, 5.).await.unwrap();
        cells.iter().map(|cell| cell.count).collect::<Vec<_>>()
    };
    let found = async || {
        let page = mirror.medias("lib", &area).await.unwrap();
        let mut found: Vec<_> = (page.medias.iter())
            .map(|media| ids.iter().position(|id| *id == media.item.id).unwrap())
            .collect();
        found.sort();
        found
    };
    assert_eq!(cells(&MediaQuery::default()).await, [2, 1]);
    assert_eq!(cells(&area).await, [2]);
    assert_eq!(found().await, [0, 1]);

    // Moved here, before the server knows.
    mirror.disconnect();
    let moved = Action::MediaLocation {
        media: ids[3].clone(),
        lat: 45.,
        long: 5.,
    };
    mirror.queue("lib", vec![moved]).await.unwrap();
    assert_eq!(found().await, [0, 1, 3]);

    mirror.forget_passphrase("lib");
    assert!(!found().await.contains(&0), "locked, no place is known");
    mirror.set_passphrase("lib", PASSPHRASE).await.unwrap();
    assert_eq!(found().await, [0, 1, 3]);
}

/// A photo of this device is found by the record of the media it was sent as.
#[tokio::test]
async fn a_photo_is_linked_to_its_media_by_the_record() {
    use crate::mirror::photos::DevicePhoto;
    use rs_plugin_common_interfaces::url::RsLink;

    let ring = ring(false);
    let (vault, setup) = with_keyring(&ring).await;
    let mirror = &setup.mirror;
    let origin = RsLink {
        platform: "ios".into(),
        id: "photo-1".into(),
        file: Some("IMG_1.HEIC".into()),
        ..Default::default()
    };
    let infos = MediaForUpdate {
        origin: Some(origin),
        created: Some(1000),
        ..Default::default()
    };
    let infos = infos_of("IMG_1.HEIC", b"a photo", infos);
    let id = vault.add(&ring, &infos, b"a photo").await.id;
    vault.serve(&setup.fake);
    sync_again(&setup).await;
    let photo = |id: &str| DevicePhoto {
        id: id.into(),
        filename: "IMG_1.HEIC".into(),
        created: 1000,
    };
    let media = mirror.media_of_photo("lib", "ios", &photo("photo-1")).await;
    assert_eq!(media.unwrap(), Some(id));
    let none = mirror.media_of_photo("lib", "ios", &photo("photo-2")).await;
    assert_eq!(none.unwrap(), None);
    mirror.forget_passphrase("lib");
    let locked = mirror.media_of_photo("lib", "ios", &photo("photo-1")).await;
    assert_eq!(kind(locked), ErrorKind::PassphraseRequired);
}
