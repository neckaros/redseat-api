//! An encrypted library locked again while something of it is under way.

use super::*;
use crate::ErrorKind;
use crate::types::media::MediaFileQuery;

/// What the thumbnail and the file of the vault's media decrypt to.
pub(crate) const PLAIN: &[u8] = b"\xff\xd8 a photo, thumbnail or file";

/// An encrypted library (passphrase `secret`) with a media `e1`, named and with a
/// thumbnail, and a person `alice`.
pub(crate) fn vault(id: &str) -> FakeLibrary {
    let iv = redseat_crypto::random_iv().unwrap();
    let key = redseat_crypto::derive_key("secret");
    let text = redseat_crypto::derive_text_key("secret");
    let name = |name: &str| json!(redseat_crypto::encrypt_text(&text, name).unwrap());
    let thumb = redseat_crypto::encrypt_buffer(&key, &iv, PLAIN);
    let mut item = media("e1", 10, json!({}));
    item["name"] = name("Holidays.jpg");
    item["iv"] = json!(base64::engine::general_purpose::STANDARD.encode(iv));
    item["thumbsize"] = json!(thumb.len());
    item["size"] = json!(thumb.len());
    let mut alice = to_value(Person {
        id: "alice".into(),
        modified: 10,
        ..Default::default()
    });
    alice["name"] = name("Alice");
    FakeLibrary {
        info: library_info(id, true),
        medias: vec![item],
        people: vec![alice],
        thumbs: HashMap::from([("e1".to_owned(), thumb)]),
        ..Default::default()
    }
}

/// The file of the vault's media as the server serves it: here, its thumbnail's bytes.
pub(crate) fn serve_vault_file(fake: &FakeServer, library: &str) {
    let mut data = Vec::new();
    fake.edit(library, |library| data = library.thumbs["e1"].clone());
    fake.files.lock().unwrap().insert("e1".into(), data);
}

async fn unlocked() -> (Setup, Media) {
    let setup = setup(vec![vault("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.set_passphrase("lib", "secret").await.unwrap();
    mirror.wait_idle().await;
    let media = mirror.media("lib", "e1").await.unwrap().unwrap().item;
    (setup, media)
}

fn locked<T: std::fmt::Debug>(result: crate::Result<T>) {
    assert_eq!(result.unwrap_err().kind(), ErrorKind::PassphraseRequired);
}

#[tokio::test]
async fn a_forgotten_passphrase_locks_every_handle_and_open_reader() {
    let (setup, e1) = unlocked().await;
    let mirror = &setup.mirror;
    serve_vault_file(&setup.fake, "lib");
    let api = mirror.library_api("lib").unwrap();
    let reader = api.open_encrypted_media(&e1).await.unwrap();
    assert_eq!(reader.read_at(0, 100).await.unwrap(), PLAIN);
    assert_eq!(mirror.thumb("lib", &e1).await.unwrap(), PLAIN);

    let mut events = mirror.subscribe();
    mirror.clone().forget_passphrase("lib");
    assert!(!mirror.has_passphrase("lib") && !api.has_passphrase());
    // The thumbnail is cached: it is there, encrypted, and not read.
    locked(mirror.thumb("lib", &e1).await);
    locked(reader.read_at(0, 100).await);
    locked(api.get_media(&e1, &MediaFileQuery::default()).await);
    locked(api.open_encrypted_media(&e1).await);
    let told = events.recv().await.unwrap();
    assert!(matches!(told, MirrorEvent::Locked { library } if library == "lib"));
    // Again: nothing to forget, nothing told.
    mirror.forget_passphrase("lib");
    assert!(events.try_recv().is_err());

    // Set again, all of them read again.
    mirror.set_passphrase("lib", "secret").await.unwrap();
    let told = events.recv().await.unwrap();
    assert!(matches!(told, MirrorEvent::Unlocked { library } if library == "lib"));
    assert_eq!(reader.read_at(0, 100).await.unwrap(), PLAIN);
    assert_eq!(mirror.thumb("lib", &e1).await.unwrap(), PLAIN);
}

/// A thumbnail and a passphrase being checked while the library is locked: the first is
/// not decrypted, the second does not bring the key back.
#[tokio::test]
async fn what_is_under_way_when_a_library_is_locked_stays_encrypted() {
    let (setup, e1) = unlocked().await;
    let mirror = &setup.mirror;
    mirror.clear_thumbs().await.unwrap();
    *setup.fake.gated.lock().unwrap() = Some("lib".into());
    let waiting = async |count: usize| {
        until("the request waits", async || {
            setup.fake.waited.lock().unwrap().len() == count
        })
        .await;
    };

    let gate = setup.fake.gate.lock().await;
    let (thumb, ()) = tokio::join!(mirror.thumb("lib", &e1), async {
        waiting(1).await;
        mirror.forget_passphrase("lib");
        drop(gate);
    });
    locked(thumb);

    mirror.clear_thumbs().await.unwrap();
    let gate = setup.fake.gate.lock().await;
    let (set, ()) = tokio::join!(mirror.set_passphrase("lib", "secret"), async {
        waiting(2).await;
        mirror.forget_passphrase("lib");
        drop(gate);
    });
    locked(set);
    assert!(!mirror.has_passphrase("lib"));
}

#[tokio::test]
async fn a_locked_library_stays_locked_after_a_reconnection() {
    let (setup, e1) = unlocked().await;
    let mirror = &setup.mirror;
    // The handle of the first connection keeps the same lock.
    let first = mirror.library_api("lib").unwrap();
    mirror.disconnect();
    mirror.connect(server_api(setup.fake.clone()));
    mirror.wait_idle().await;
    assert!(mirror.library_api("lib").unwrap().has_passphrase());

    mirror.forget_passphrase("lib");
    assert!(!first.has_passphrase());
    let before = synced_at(mirror, "lib");
    mirror.disconnect();
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", before).await;
    // Nor after the library is told again.
    setup.fake.send_event(
        "library",
        "library",
        json!({"action": "updated", "library": library_info("lib", true)}),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!mirror.has_passphrase("lib"));
    assert!(!mirror.library_api("lib").unwrap().has_passphrase());
    locked(mirror.thumb("lib", &e1).await);
}

/// The change being sent goes on, its name encrypted; the next one waits.
#[tokio::test]
async fn a_change_waits_for_the_passphrase_of_a_library_locked_again() {
    let (setup, _) = unlocked().await;
    let mirror = &setup.mirror;
    let rename = |name: &str| Action::MediaRename {
        media: "e1".into(),
        name: name.into(),
    };
    *setup.fake.held.lock().unwrap() = Some("/libraries/lib/medias".into());
    let gate = setup.fake.gate.lock().await;
    mirror.queue("lib", vec![rename("First")]).await.unwrap();
    until("the first is being sent", async || {
        mirror.actions(None)[0].status == ActionStatus::Sending
    })
    .await;
    mirror.forget_passphrase("lib");
    mirror.queue("lib", vec![rename("Second")]).await.unwrap();
    drop(gate);
    until("the first is sent", async || {
        mirror.actions(None).len() == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let [waiting] = &mirror.actions(None)[..] else {
        panic!("one waits");
    };
    assert_eq!(waiting.status, ActionStatus::Pending);
    assert_eq!((waiting.attempts, &waiting.error), (0, &None));

    let text = redseat_crypto::derive_text_key("secret");
    let stored = || {
        let mut name = String::new();
        setup.fake.edit("lib", |library| {
            name = library.medias[0]["name"].as_str().unwrap().to_owned();
        });
        redseat_crypto::decrypt_text(&text, &name).unwrap()
    };
    assert_eq!(stored(), "First");
    mirror.set_passphrase("lib", "secret").await.unwrap();
    sent(mirror).await;
    assert_eq!(stored(), "Second");
}

/// A sync needs no key: it goes on, and what it writes is encrypted.
#[tokio::test]
async fn a_sync_goes_on_when_its_library_is_locked() {
    let (setup, _) = unlocked().await;
    let mirror = &setup.mirror;
    setup.fake.edit("lib", |library| {
        let mut more = library.medias[0].clone();
        (more["id"], more["modified"]) = (json!("e2"), json!(20));
        library.medias.push(more);
    });
    *setup.fake.gated.lock().unwrap() = Some("lib".into());
    let gate = setup.fake.gate.lock().await;
    let before = synced_at(mirror, "lib");
    mirror.sync_library("lib");
    until("the sync waits", async || {
        !setup.fake.waited.lock().unwrap().is_empty()
    })
    .await;
    mirror.forget_passphrase("lib");
    drop(gate);
    synced(mirror, "lib", before).await;
    let e2 = mirror.media("lib", "e2").await.unwrap().unwrap().item;
    assert!(!e2.name.contains("Holidays"));
}
