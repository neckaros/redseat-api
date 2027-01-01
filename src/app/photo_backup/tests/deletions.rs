//! Which photos the app may ask the user to delete from the phone: each rule.

use super::*;
use crate::mirror::ActionStatus;

impl Setup {
    /// A photo `a`, backed up as the media `m-a` the copy has.
    async fn linked() -> Setup {
        let setup = Setup::plain(&[("a", 1000)]).await;
        setup.run().await;
        setup.add_media("m-a", 10, origin("a")).await;
        assert_eq!(setup.to_delete().await, Vec::<String>::new());
        setup
    }

    async fn to_delete(&self) -> Vec<String> {
        let list = self.backup.photos_to_delete().await.unwrap();
        list.into_iter().map(|photo| photo.photo.id).collect()
    }

    /// The server no longer has the media, without a word.
    fn vanish(&self, id: &str) {
        (self.fake).edit("photos", |library| library.medias.retain(|m| m["id"] != id));
    }

    /// The server deletes the media at `date`: it is in its deletions list.
    async fn delete(&self, id: &str, date: i64) {
        self.vanish(id);
        self.fake.edit("photos", |library| {
            let deleted = RsDeleted::new(ElementType::Media, id.to_owned(), date);
            library.deleted.push(deleted);
        });
        sync_again(self.copy.mirror(), "photos").await;
    }

    async fn asks_nothing(&self) {
        // Given the time to hear of it.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(self.to_delete().await, Vec::<String>::new());
        assert_eq!(self.state_of("a").await, Some(PhotoState::Done));
    }
}

#[tokio::test]
async fn a_media_in_the_deletions_list() {
    let setup = Setup::linked().await;
    setup.delete("m-a", 20).await;
    let list = setup.backup.photos_to_delete().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].library, "photos");
    assert_eq!(list[0].media, "m-a");
    assert_eq!(list[0].photo.filename, "a.jpg");
    until("told", async || {
        let heard = setup.heard.lock().unwrap();
        heard.contains(&PhotoBackupEvent::ToDelete)
    })
    .await;
    // No longer backed up, and never sent again.
    let backed = setup.backup.backed_up(vec!["a".into()]).await.unwrap();
    assert!(backed.is_empty());
    setup.site.hashes.lock().unwrap().clear();
    setup.backup.photos_changed().await.unwrap();
    assert_eq!(setup.run().await.total, 0);
    // Still there after a restart, until the user answers.
    let setup = setup.restart().await;
    assert_eq!(setup.to_delete().await, ["a"]);
}

#[tokio::test]
async fn a_media_a_live_event_deletes() {
    let setup = Setup::linked().await;
    let deleted = json!([{"action": "deleted", "media": media("m-a", 10, json!({}))}]);
    let event = json!({"library": "photos", "medias": deleted});
    setup.fake.send_event("medias", "medias", event);
    until("deleted", async || !setup.in_copy("m-a").await).await;
    until("asked", async || setup.to_delete().await == ["a"]).await;
}

/// Sent, but deleted before the copy had it.
#[tokio::test]
async fn a_media_the_copy_never_had() {
    let setup = Setup::plain(&[("a", 1000)]).await;
    setup.run().await;
    setup.delete("m-a", 20).await;
    assert_eq!(setup.to_delete().await, ["a"]);
}

#[tokio::test]
async fn the_users_own_deletion_once_the_server_did_it() {
    let setup = Setup::linked().await;
    let mirror = setup.copy.mirror();
    setup.fake.go_down();
    mirror
        .remove_medias("photos", &["m-a".into()])
        .await
        .unwrap();
    // It waits: the media left the copy, not the server.
    assert!(!setup.in_copy("m-a").await);
    setup.asks_nothing().await;
    setup.fake.down.store(false, Ordering::SeqCst);
    until("sent", async || {
        mirror.pending(None).pending == 0 && setup.fake.has_event_stream()
    })
    .await;
    sync_again(mirror, "photos").await;
    assert_eq!(setup.to_delete().await, ["a"]);
}

#[tokio::test]
async fn not_a_deletion_refused_then_discarded() {
    let setup = Setup::linked().await;
    let mirror = setup.copy.mirror();
    setup.fake.action_errors.lock().unwrap().push_back(403);
    mirror
        .remove_medias("photos", &["m-a".into()])
        .await
        .unwrap();
    until("refused", async || {
        (mirror.actions(None).iter()).any(|a| a.status == ActionStatus::Failed)
    })
    .await;
    setup.asks_nothing().await;
    mirror.discard_failed(None).await.unwrap();
    assert!(setup.in_copy("m-a").await);
    setup.asks_nothing().await;
}

/// A deletion of the user's of a media the server says it does not have: nothing says
/// it was ever deleted.
#[tokio::test]
async fn not_a_deletion_the_server_answers_with_not_found() {
    let setup = Setup::linked().await;
    let mirror = setup.copy.mirror();
    setup.fake.action_errors.lock().unwrap().push_back(404);
    mirror
        .remove_medias("photos", &["m-a".into()])
        .await
        .unwrap();
    until("done", async || mirror.actions(None).is_empty()).await;
    setup.asks_nothing().await;
}

#[tokio::test]
async fn not_a_media_a_full_sync_no_longer_finds() {
    let setup = Setup::linked().await;
    setup.vanish("m-a");
    let state = SyncState {
        generation: now_ms() + 1,
        ..Default::default()
    };
    let store = setup.backup.store();
    store.set_sync_state("photos", state).await.unwrap();
    sync_again(setup.copy.mirror(), "photos").await;
    // Swept from the copy.
    assert!(!setup.in_copy("m-a").await);
    setup.asks_nothing().await;
}

#[tokio::test]
async fn not_a_library_removed_or_no_longer_shared() {
    for event in [true, false] {
        let phone = Phone::with(&[("a", 1000)]);
        let setup = Setup::new(phone, &[("photos", false), ("other", false)]).await;
        setup.run().await;
        setup.add_media("m-a", 10, origin("a")).await;
        if event {
            let gone = json!({"action": "deleted", "library": library_info("photos", false)});
            setup.fake.send_event("library", "library", gone);
        } else {
            let store = setup.backup.store();
            let mut libraries = store.libraries().await.unwrap();
            libraries.retain(|library| library.id != "photos");
            store.set_libraries(libraries).await.unwrap();
        }
        until("removed", async || setup.row("a").await.is_none()).await;
        assert_eq!(setup.to_delete().await, Vec::<String>::new());
        // Nothing of it is kept: shared again, it starts from the beginning.
        let kept = setup.backup.store().photo_backups().await.unwrap();
        assert!(kept.iter().all(|library| library.library != "photos"));
        // The other library's rows stay.
        let other = setup.row_in("other", "a").await.unwrap();
        assert_eq!(other.state, PhotoState::Done);
    }
}

/// Signed out, or the copy reset: a new copy knows no link, whatever the server
/// deleted.
#[tokio::test]
async fn not_from_a_copy_made_again() {
    let mut setup = Setup::linked().await;
    setup.stop().await;
    let path = setup.dir.0.join("mirror.db");
    crate::mirror::Mirror::delete_local_data(&path)
        .await
        .unwrap();
    setup.fake.edit("photos", |library| {
        library.medias.clear();
        let deleted = RsDeleted::new(ElementType::Media, "m-a".into(), 20);
        library.deleted.push(deleted);
    });
    setup.copy = open_copy(&setup.dir, &setup.fake).await;
    (setup.backup, setup.heard) = open(&setup.copy, &setup.phone).await;
    assert_eq!(setup.to_delete().await, Vec::<String>::new());
    assert_eq!(setup.row("a").await, None);
}

#[tokio::test]
async fn not_a_photo_with_another_media_in_the_library() {
    let setup = Setup::linked().await;
    setup.add_media("m-other", 11, origin("a")).await;
    setup.delete("m-a", 20).await;
    assert_eq!(setup.to_delete().await, Vec::<String>::new());
    let row = setup.row("a").await.unwrap();
    assert_eq!(row.state, PhotoState::Done);
    assert_eq!(row.media.as_deref(), Some("m-other"));
    // Then that one too.
    setup.delete("m-other", 30).await;
    assert_eq!(setup.to_delete().await, ["a"]);
}

/// Locked, an encrypted library can't tell whether it has another media of the photo: its
/// photos are not asked about before.
#[tokio::test]
async fn not_a_photo_of_a_locked_library() {
    let setup = Setup::new(Phone::with(&[("a", 1000)]), &[("photos", true)]).await;
    let mirror = setup.copy.mirror();
    mirror.set_passphrase("photos", "secret").await.unwrap();
    setup.run().await;
    setup
        .add_media("m-a", 10, encrypted_origin("a", "a.jpg"))
        .await;
    setup
        .add_media("m-other", 11, encrypted_origin("a", "a.jpg"))
        .await;
    mirror.forget_passphrase("photos");
    setup.delete("m-a", 20).await;
    assert_eq!(setup.to_delete().await, Vec::<String>::new());
    let row = setup.row("a").await.unwrap();
    assert_eq!(row.state, PhotoState::Deleted);
    // Never "there is none", which an app would delete the photo on.
    let found = mirror.media_of_photo("photos", "ios", &row.photo).await;
    assert!(matches!(found, Err(Error::PassphraseRequired)), "{found:?}");

    mirror.set_passphrase("photos", "secret").await.unwrap();
    assert_eq!(setup.to_delete().await, Vec::<String>::new());
    let row = setup.row("a").await.unwrap();
    assert_eq!(row.media.as_deref(), Some("m-other"));
    // Without another one, asked once unlocked.
    mirror.forget_passphrase("photos");
    setup.delete("m-other", 30).await;
    assert_eq!(setup.to_delete().await, Vec::<String>::new());
    let told = || {
        let heard = setup.heard.lock().unwrap();
        heard.contains(&PhotoBackupEvent::ToDelete)
    };
    until("told of the deletion", async || told()).await;
    setup.heard.lock().unwrap().clear();
    mirror.set_passphrase("photos", "secret").await.unwrap();
    assert_eq!(setup.to_delete().await, ["a"]);
    // The app read an empty list when it heard of the deletion: told again.
    until("told once unlocked", async || told()).await;
}

/// The other media is no longer in the copy, but its deletion only waits.
#[tokio::test]
async fn not_a_photo_whose_other_media_waits_to_be_deleted() {
    let setup = Setup::linked().await;
    setup.add_media("m-other", 11, origin("a")).await;
    setup.fake.action_errors.lock().unwrap().push_back(403);
    let mirror = setup.copy.mirror();
    let other = ["m-other".to_owned()];
    mirror.remove_medias("photos", &other).await.unwrap();
    assert!(!setup.in_copy("m-other").await);
    setup.delete("m-a", 20).await;
    assert_eq!(setup.to_delete().await, Vec::<String>::new());
}

/// The same with a show whose medias are deleted with it.
#[tokio::test]
async fn not_a_photo_whose_other_media_waits_with_its_show() {
    let setup = Setup::linked().await;
    let mut other = media("m-other", 11, json!({"series": [{"id": "show"}]}));
    other["origin"] = origin("a");
    setup.fake.edit("photos", |library| {
        library.series.push(serie("show", "A show", 11));
        library.medias.push(other);
    });
    sync_again(setup.copy.mirror(), "photos").await;
    assert!(setup.in_copy("m-other").await);
    setup.fake.action_errors.lock().unwrap().push_back(403);
    let show = ElementType::Serie;
    let deleted = setup.copy.remove_title("photos", &show, "show", true).await;
    deleted.unwrap();
    assert!(!setup.in_copy("m-other").await);
    setup.delete("m-a", 20).await;
    assert_eq!(setup.to_delete().await, Vec::<String>::new());
}

#[tokio::test]
async fn not_a_photo_not_backed_up() {
    let setup = Setup::plain(&[("a", 1000)]).await;
    // Refused: there is a row, but no media. The library had one from another phone.
    let other = json!({"platform": "android", "type": null, "id": "a", "file": "a.jpg"});
    setup.add_media("m-a", 10, other).await;
    setup.site.answers([Answer::Refuses(400, json!({}))]);
    setup.run().await;
    setup.delete("m-a", 20).await;
    assert_eq!(setup.to_delete().await, Vec::<String>::new());
    assert_eq!(setup.state_of("a").await, Some(PhotoState::Failed));
}

/// Deleted, then added back with the same id: the list still has the old deletion.
#[tokio::test]
async fn not_a_media_that_came_back() {
    let setup = Setup::linked().await;
    setup.fake.edit("photos", |library| {
        let old = RsDeleted::new(ElementType::Media, "m-a".into(), 5);
        library.deleted.push(old);
    });
    sync_again(setup.copy.mirror(), "photos").await;
    assert!(setup.in_copy("m-a").await);
    setup.asks_nothing().await;
}

/// The same while a deletion of the user's waits: the copy no longer has it to tell.
#[tokio::test]
async fn not_a_media_that_came_back_and_waits_to_be_deleted() {
    let setup = Setup::linked().await;
    setup.fake.action_errors.lock().unwrap().push_back(403);
    let mirror = setup.copy.mirror();
    let removed = ["m-a".to_owned()];
    mirror.remove_medias("photos", &removed).await.unwrap();
    setup.fake.edit("photos", |library| {
        let old = RsDeleted::new(ElementType::Media, "m-a".into(), 5);
        library.deleted.push(old);
    });
    sync_again(mirror, "photos").await;
    assert!(!setup.in_copy("m-a").await);
    setup.asks_nothing().await;
}

#[tokio::test]
async fn the_users_answer_is_final() {
    let setup = Setup::plain(&[("a", 1000), ("b", 2000)]).await;
    setup.run().await;
    setup.delete("m-a", 20).await;
    setup.delete("m-b", 30).await;
    assert_eq!(setup.to_delete().await, ["a", "b"]);
    setup.backup.keep_photos(vec!["a".into()]).await.unwrap();
    assert_eq!(setup.to_delete().await, ["b"]);
    setup.backup.photos_deleted(vec!["b".into()]).await.unwrap();
    setup
        .phone
        .photos
        .lock()
        .unwrap()
        .retain(|photo| photo.id != "b");
    assert_eq!(setup.to_delete().await, Vec::<String>::new());
    // Kept: not asked again by the same deletion read again, nor sent again.
    let state = SyncState {
        generation: now_ms() + 1,
        ..Default::default()
    };
    let store = setup.backup.store();
    store.set_sync_state("photos", state).await.unwrap();
    sync_again(setup.copy.mirror(), "photos").await;
    assert!(
        store
            .sync_state("photos")
            .await
            .unwrap()
            .is_some_and(|state| state.watermarks.contains_key(&SyncKind::Deleted))
    );
    assert_eq!(setup.to_delete().await, Vec::<String>::new());
    setup.backup.photos_changed().await.unwrap();
    assert_eq!(setup.run().await.total, 0);
    assert_eq!(setup.state_of("a").await, Some(PhotoState::Deleted));
    assert_eq!(setup.row("b").await, None);
}
