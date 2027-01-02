//! The pages of albums kept, and one library's cache cleared or its items read again.

use super::lock::{PLAIN, vault};
use super::*;
use crate::ErrorKind;

/// Serves the pages of the medias of `lib`: page `n` of a media is `page <n>` as `bytes`
/// makes it.
fn serve_pages(fake: &FakeServer, bytes: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) {
    *fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &Request| {
        let page = param(request, "page")?;
        Some(Ok(Response {
            status: 200,
            headers: Vec::new(),
            body: bytes(&format!("page {page}")),
        }))
    }));
}

fn pages_asked(fake: &FakeServer) -> usize {
    (fake.requests().iter())
        .filter(|request| param(request, "page").is_some())
        .count()
}

#[tokio::test]
async fn an_album_s_pages_read_once_are_read_offline() {
    let setup = setup(vec![sample_library("lib")], |o| o.thumbs_limit = 20).await;
    let mirror = &setup.mirror;
    serve_pages(&setup.fake, |page| page.as_bytes().to_vec());
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let album = mirror.media("lib", "m1").await.unwrap().unwrap().item;
    let other = mirror.media("lib", "m2").await.unwrap().unwrap().item;
    assert_eq!(
        mirror.album_page("lib", &album, 1).await.unwrap(),
        b"page 1"
    );
    assert_eq!(
        mirror.album_page("lib", &album, 2).await.unwrap(),
        b"page 2"
    );
    assert_eq!(
        mirror.album_page("lib", &other, 1).await.unwrap(),
        b"page 1"
    );
    assert_eq!(pages_asked(&setup.fake), 3);

    mirror.disconnect();
    assert_eq!(
        mirror.album_page("lib", &album, 2).await.unwrap(),
        b"page 2"
    );
    let missing = mirror.album_page("lib", &album, 3).await.unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::Network);
    // Its file replaced: the pages of the old one are not its own.
    let mut replaced = album.clone();
    replaced.md5 = Some("another".into());
    assert!(mirror.album_page("lib", &replaced, 2).await.is_err());

    // Past the cache's limit (three pages of 6 bytes), the least recently read goes.
    mirror.connect(server_api(setup.fake.clone()));
    mirror.wait_idle().await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    mirror.album_page("lib", &album, 3).await.unwrap();
    assert!(mirror.thumbs_size().await.unwrap() <= 20);
    mirror.disconnect();
    assert!(mirror.album_page("lib", &album, 1).await.is_err());
    assert!(mirror.album_page("lib", &album, 3).await.is_ok());
}

#[tokio::test]
async fn an_encrypted_album_s_pages_are_kept_encrypted() {
    let setup = setup(vec![vault("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    let album = mirror.media("lib", "e1").await.unwrap().unwrap().item;
    let key = redseat_crypto::derive_key("secret");
    let iv = crate::library::decode_iv(album.iv.as_deref().unwrap()).unwrap();
    serve_pages(&setup.fake, move |_| {
        redseat_crypto::encrypt_buffer(&key, &iv, PLAIN)
    });
    let locked = mirror.album_page("lib", &album, 1).await.unwrap_err();
    assert_eq!(locked.kind(), ErrorKind::PassphraseRequired);
    assert_eq!(pages_asked(&setup.fake), 0, "locked, nothing is asked");

    mirror.set_passphrase("lib", "secret").await.unwrap();
    assert_eq!(mirror.album_page("lib", &album, 1).await.unwrap(), PLAIN);
    mirror.disconnect();
    assert_eq!(mirror.album_page("lib", &album, 1).await.unwrap(), PLAIN);
    let files = files_under(&setup._dir.0);
    assert!(files.iter().any(|file| {
        let name = file.file_name().unwrap().to_string_lossy();
        name.starts_with("page.1.e1")
    }));
    for file in files {
        // The database's own files may be held while it is open.
        let bytes = std::fs::read(&file).unwrap_or_default();
        let clear = bytes.windows(PLAIN.len()).any(|part| part == PLAIN);
        assert!(!clear, "{} is in clear", file.display());
    }

    mirror.forget_passphrase("lib");
    let locked = mirror.album_page("lib", &album, 1).await.unwrap_err();
    assert_eq!(locked.kind(), ErrorKind::PassphraseRequired);
}

#[tokio::test]
async fn one_library_s_images_are_cleared_and_nothing_else() {
    let libraries = vec![sample_library("lib"), sample_library("other")];
    let setup = setup(libraries, |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    synced(mirror, "other", None).await;
    let m1 = mirror.media("lib", "m1").await.unwrap().unwrap().item;
    mirror.thumb("lib", &m1).await.unwrap();
    mirror.thumb("other", &m1).await.unwrap();
    // An image the server has not: cached as none.
    let alice = mirror.person("lib", "alice").await.unwrap().unwrap();
    let alice = ItemImage::from(&alice);
    assert_eq!(mirror.item_image("lib", &alice).await.unwrap(), None);
    mirror.disconnect();
    let rename = Action::MediaRename {
        media: "m1".into(),
        name: "Renamed.jpg".into(),
    };
    mirror.queue("lib", vec![rename]).await.unwrap();

    mirror.clear_library_images("lib").await.unwrap();
    let thumbs = setup._dir.0.join("thumbs");
    assert!(files_under(&thumbs.join("lib")).is_empty());
    assert!(mirror.thumb("lib", &m1).await.is_err(), "it is gone");
    assert!(mirror.thumb("other", &m1).await.is_ok(), "another library");
    assert!(mirror.item_image("lib", &alice).await.is_err(), "ask again");
    let renamed = mirror.media("lib", "m1").await.unwrap().unwrap().item;
    assert_eq!(renamed.name, "Renamed.jpg");
    assert_eq!(mirror.actions(None).len(), 1);

    // They come back as they are shown, and the change is sent.
    mirror.connect(server_api(setup.fake.clone()));
    sent(mirror).await;
    assert_eq!(mirror.thumb("lib", &m1).await.unwrap(), vec![1u8; 10]);
}

#[tokio::test]
async fn a_library_read_again_is_the_server_s_and_keeps_what_waits() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    assert!(mirror.reread_library("lib").is_err(), "not connected");
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.wait_idle().await;
    // Gone from the server without a word: no sync sees it.
    setup
        .fake
        .edit("lib", |l| l.medias.retain(|m| m["id"] != "m2"));
    sync_again(mirror, "lib").await;
    assert!(mirror.media("lib", "m2").await.unwrap().is_some());

    // A change is being sent all along.
    *setup.fake.held.lock().unwrap() = Some("/libraries/lib/medias".into());
    let gate = setup.fake.gate.lock().await;
    let rename = Action::MediaRename {
        media: "m1".into(),
        name: "Renamed.jpg".into(),
    };
    mirror.queue("lib", vec![rename]).await.unwrap();
    until("the change is being sent", async || {
        mirror.actions(None)[0].status == ActionStatus::Sending
    })
    .await;
    mirror.reread_library("lib").unwrap();
    // Readable meanwhile.
    assert!(mirror.media("lib", "m3").await.unwrap().is_some());
    until("read again", async || {
        mirror.media("lib", "m2").await.unwrap().is_none()
    })
    .await;
    mirror.wait_idle().await;
    let renamed = mirror.media("lib", "m1").await.unwrap().unwrap().item;
    assert_eq!(renamed.name, "Renamed.jpg", "the change waiting shows");
    assert_eq!(mirror.actions(None).len(), 1);
    drop(gate);
    sent(mirror).await;

    // Once only: the next sync asks what is new.
    setup.fake.clear_requests();
    sync_again(mirror, "lib").await;
    assert!(media_requests(&setup.fake, "lib")[0].page_key.is_some());
}

/// Asked while a sync runs, whose state is written over and over: read again after it.
#[tokio::test]
async fn a_library_is_read_again_after_the_sync_running() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.wait_idle().await;
    setup
        .fake
        .edit("lib", |l| l.medias.retain(|m| m["id"] != "m2"));
    *setup.fake.gated.lock().unwrap() = Some("lib".into());
    let gate = setup.fake.gate.lock().await;
    mirror.sync_library("lib");
    until("the sync waits", async || {
        !setup.fake.waited.lock().unwrap().is_empty()
    })
    .await;
    mirror.reread_library("lib").unwrap();
    drop(gate);
    mirror.wait_idle().await;
    assert!(mirror.media("lib", "m2").await.unwrap().is_none());
}

/// The server as its backup has it: `m1` as it was before its last change, without `m2`,
/// sent since, and nothing that tells of either.
fn restore(setup: &Setup, date: i64) {
    setup.fake.edit("lib", |l| {
        l.info["databaseRestored"] = json!(date);
        l.medias.retain(|m| m["id"] != "m2");
        l.medias[0]["name"] = json!("Backed up.jpg");
        l.medias[0]["modified"] = json!(50);
    });
}

/// The server's event, its files still to come.
fn tell_restored(setup: &Setup, date: i64) {
    let mut library = library_info("lib", false);
    library["databaseRestored"] = json!(date);
    library["toRestore"] = json!(true);
    let message = json!({"action": "updated", "library": library});
    setup.fake.send_event("library", "library", message);
}

async fn restored(mirror: &Mirror) -> bool {
    let m1 = mirror.media("lib", "m1").await.unwrap().unwrap().item;
    m1.name == "Backed up.jpg" && mirror.media("lib", "m2").await.unwrap().is_none()
}

#[tokio::test]
async fn a_library_restored_while_the_app_was_closed_is_read_again() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.wait_idle().await;
    mirror.disconnect();

    restore(&setup, 5);
    mirror.connect(server_api(setup.fake.clone()));
    until("read again", async || restored(mirror).await).await;
    mirror.wait_idle().await;

    // Once for a restore: the next sync asks what is new.
    setup.fake.clear_requests();
    sync_again(mirror, "lib").await;
    assert!(media_requests(&setup.fake, "lib")[0].page_key.is_some());
}

#[tokio::test]
async fn a_change_waiting_on_a_restored_library_is_discarded_back_to_it() {
    let rename = Action::MediaRename {
        media: "m1".into(),
        name: "Renamed.jpg".into(),
    };
    let tag = Action::TagUpdate {
        tag: "animals".into(),
        data: Box::new(crate::mirror::TagChange {
            name: Some("Renamed".into()),
            ..Default::default()
        }),
    };
    for action in [rename, tag] {
        let setup = setup(vec![sample_library("lib")], |_| {}).await;
        let mirror = &setup.mirror;
        mirror.connect(server_api(setup.fake.clone()));
        synced(mirror, "lib", None).await;
        mirror.wait_idle().await;
        // Refused: it stays until the user discards it.
        setup.fake.action_errors.lock().unwrap().extend([403]);
        mirror.queue("lib", vec![action]).await.unwrap();
        until("refused", async || mirror.pending(None).failed == 1).await;

        restore(&setup, 5);
        setup.fake.edit("lib", |l| {
            l.tags[0]["name"] = json!("Backed up");
            l.tags[0]["path"] = json!("/");
            l.tags[0]["modified"] = json!(1);
        });
        tell_restored(&setup, 5);
        until("read again", async || {
            mirror.media("lib", "m2").await.unwrap().is_none()
        })
        .await;
        mirror.wait_idle().await;
        let names = async || {
            let media = mirror.media("lib", "m1").await.unwrap().unwrap().item;
            let tags = mirror.tags("lib").await.unwrap();
            let tag = tags.into_iter().find(|t| t.id == "animals").unwrap();
            (media.name, tag.name, tag.path)
        };
        let (media, tag, _) = names().await;
        assert!(media == "Renamed.jpg" || tag == "Renamed", "it shows");
        let waiting = mirror.actions(None);
        assert_eq!(waiting.len(), 1);
        mirror.discard(waiting[0].id).await.unwrap();
        let restored = ["Backed up.jpg", "Backed up", "/"].map(str::to_owned);
        assert_eq!(names().await, restored.into());
    }
}

/// The tags under one whose change waits move with it, in the copy only: one the backup
/// has not is gone all the same.
#[tokio::test]
async fn a_tag_gone_with_a_restore_is_not_kept_by_a_change_of_its_parent() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.wait_idle().await;
    setup.fake.action_errors.lock().unwrap().extend([403]);
    let rename = Action::TagUpdate {
        tag: "animals".into(),
        data: Box::new(crate::mirror::TagChange {
            name: Some("Renamed".into()),
            ..Default::default()
        }),
    };
    mirror.queue("lib", vec![rename]).await.unwrap();
    until("refused", async || mirror.pending(None).failed == 1).await;

    restore(&setup, 5);
    setup.fake.edit("lib", |l| {
        l.tags[0]["parent"] = json!("zoo");
        l.tags[0]["path"] = json!("/zoo/");
        l.tags[0]["modified"] = json!(1);
        l.tags[1] = tag("zoo", None, 1);
    });
    tell_restored(&setup, 5);
    until("read again", async || restored(mirror).await).await;
    mirror.wait_idle().await;
    let tags = mirror.tags("lib").await.unwrap();
    let mut ids: Vec<&str> = tags.iter().map(|tag| tag.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["animals", "zoo"]);
}

#[tokio::test]
async fn a_library_restored_meanwhile_is_read_again_at_its_event() {
    let setup = setup(vec![sample_library("lib")], |_| {}).await;
    let mirror = &setup.mirror;
    mirror.connect(server_api(setup.fake.clone()));
    synced(mirror, "lib", None).await;
    mirror.wait_idle().await;

    restore(&setup, 5);
    tell_restored(&setup, 5);
    until("read again", async || restored(mirror).await).await;
    let library = mirror.library("lib").await.unwrap().unwrap();
    assert!(library.to_restore);
}
