use super::*;
use crate::types::embedding::MediaEmbeddingCounts;

fn library(json: serde_json::Value) -> ServerLibraryForRead {
    serde_json::from_value(json).unwrap()
}

fn photos() -> ServerLibraryForRead {
    library(serde_json::json!({
        "id": "l", "name": "Photos", "source": "PathProvider", "root": "/photos",
        "type": "photos", "settings": {"faceThreshold": 0.8, "maxStreams": 2}
    }))
}

#[test]
fn a_form_sends_only_what_changed() {
    let saved = LibraryForm::new(&photos());
    assert_eq!(saved.face_threshold, "0.8");
    assert!(saved.update(&saved).is_none());

    let mut form = saved.clone();
    form.set(Field::Name, " Family ");
    form.set(Field::FaceThreshold, "0.7");
    form.set(Field::MaxStreams, "");
    let update = form.update(&saved).unwrap();
    assert_eq!(
        serde_json::to_value(&update).unwrap(),
        serde_json::json!({"name": "Family", "settings": {"faceThreshold": 0.7f32, "maxStreams": null}})
    );

    // The root is never cleared, only changed.
    let mut form = saved.clone();
    form.set(Field::Root, " ");
    assert!(form.update(&saved).is_none());
}

#[test]
fn a_form_says_what_is_wrong() {
    let mut form = LibraryForm::new(&photos());
    form.set(Field::Name, " ");
    form.set(Field::FaceThreshold, "1.5");
    form.set(Field::MaxStreams, "0");
    assert_eq!(form.error(Field::Name), Some("Enter a name."));
    assert!(form.error(Field::FaceThreshold).is_some());
    assert!(form.error(Field::MaxStreams).is_some());
    assert!(!form.is_valid());
    form.set(Field::Name, "Photos");
    form.set(Field::FaceThreshold, "");
    form.set(Field::MaxStreams, "3");
    assert!(form.is_valid());
}

#[test]
fn only_admins_manage_a_library() {
    assert!(manages(&photos()), "no roles: the server admin's view");
    let reader = library(serde_json::json!({
        "id": "l", "name": "P", "type": "photos", "roles": ["read"]
    }));
    assert!(!manages(&reader));
    let admin = library(serde_json::json!({
        "id": "l", "name": "P", "type": "photos", "roles": ["admin"]
    }));
    assert!(manages(&admin));
}

#[test]
fn storage_and_maintenance_follow_the_library() {
    let iptv = library(serde_json::json!({
        "id": "l", "name": "TV", "source": "virtual", "type": "iptv"
    }));
    assert_eq!(Storage::of(&iptv), Storage::Virtual);
    assert_eq!(Storage::of(&photos()), Storage::Folder);
    assert!(!Maintenance::Clean.applies(&iptv.kind, Storage::Virtual));
    assert!(!Maintenance::ScanFaces.applies(&iptv.kind, Storage::Virtual));
    assert!(Maintenance::Clean.applies(&LibraryType::Photos, Storage::Folder));
    assert_eq!(root_label(&iptv.kind), "Playlist URL");
}

fn status(enabled: bool, paused: bool, pending: u64, failed: u64) -> MediaEmbeddingStatus {
    MediaEmbeddingStatus {
        embedder: "e".into(),
        dimension: 8,
        search_dimension: 8,
        enabled,
        paused,
        model: EmbeddingModelState::Loaded,
        running: false,
        counts: MediaEmbeddingCounts {
            total: 10,
            embedded: 10 - pending - failed,
            pending,
            failed,
        },
    }
}

fn pass(state: EmbeddingPassState) -> EmbeddingProgressMessage {
    EmbeddingProgressMessage {
        library: "l".into(),
        state,
        embedder: "e".into(),
        processed: 3,
        embedded: 3,
        total: 1234,
    }
}

#[test]
fn embeddings_say_where_they_stand() {
    let view = |status, pass| EmbeddingsView {
        status,
        pass,
        crypt: false,
    };
    assert_eq!(view(None, None).badge(), ("Loading", Tone::Muted));
    let off = status(false, false, 4, 0);
    assert_eq!(view(Some(&off), None).badge().0, "Off");
    assert_eq!(
        view(Some(&off), None).actions(),
        EmbeddingActions::default()
    );

    let waiting = status(true, false, 4, 1);
    let idle = view(Some(&waiting), None);
    assert_eq!(idle.badge(), ("Waiting", Tone::Muted));
    assert_eq!(
        idle.counts().unwrap(),
        "5 of 10 embedded · 4 pending · 1 failed"
    );
    assert_eq!(
        idle.detail().unwrap(),
        "The next pass starts within 10 minutes."
    );
    assert_eq!(
        idle.actions(),
        EmbeddingActions {
            pause: true,
            resume: false,
            start: true,
            retry_failed: true
        }
    );

    let running = pass(EmbeddingPassState::Running);
    let busy = view(Some(&waiting), Some(&running));
    assert_eq!(busy.badge().0, "Running");
    assert_eq!(busy.detail().unwrap(), "This pass: 3 of 1,234 processed");
    assert!(!busy.actions().start, "no second pass while one runs");

    let paused = status(true, true, 4, 0);
    let paused = view(Some(&paused), None);
    assert_eq!(paused.badge(), ("Paused", Tone::Warning));
    assert!(paused.actions().resume && !paused.actions().pause);
    assert!(!paused.starts_when_turned_on());

    let done = status(true, false, 0, 0);
    assert_eq!(
        view(Some(&done), None).badge(),
        ("Up to date", Tone::Success)
    );
    assert!(view(Some(&done), None).detail().is_none());

    let crypt = EmbeddingsView {
        status: Some(&done),
        pass: None,
        crypt: true,
    };
    assert!(crypt.unavailable().is_some());
    assert_eq!(crypt.actions(), EmbeddingActions::default());

    assert!(!EmbeddingsView::reads_again(
        &running,
        Duration::from_secs(1)
    ));
    assert!(EmbeddingsView::reads_again(&running, EMBEDDINGS_REFRESH));
    let completed = pass(EmbeddingPassState::Completed);
    assert!(EmbeddingsView::reads_again(&completed, Duration::ZERO));
}

#[test]
fn encryption_says_where_it_stands() {
    let mut status = LibraryEncryptionStatus {
        phase: "idle".into(),
        processed_items: 0,
        total_items: 0,
        last_error: None,
        password_protected: false,
        target_password_protected: None,
    };
    let view = EncryptionView(&status);
    assert_eq!(view.badge(), ("Off", Tone::Muted));
    assert!(view.can_change() && view.detail().is_none());
    assert_eq!(view.change(), ProtectionChange::On);
    assert_eq!(view.retry(), None);

    status.phase = "running".into();
    status.processed_items = 3;
    status.total_items = 4;
    status.target_password_protected = Some(true);
    let view = EncryptionView(&status);
    // It can go back meanwhile.
    assert!(view.can_change() && view.is_on());
    assert_eq!(view.change(), ProtectionChange::Off);
    assert_eq!(view.progress(), Some(0.75));
    assert_eq!(view.badge(), ("Encrypting", Tone::Info));
    assert_eq!(
        view.detail().unwrap(),
        "Encrypting the files: 3 of 4. The library stays usable."
    );

    status.password_protected = true;
    status.target_password_protected = Some(false);
    status.total_items = 0;
    let view = EncryptionView(&status);
    assert_eq!(view.badge(), ("Decrypting", Tone::Info));
    assert_eq!(view.progress(), None);
    assert_eq!(
        view.detail().unwrap(),
        "Decrypting the files: counting them. The library stays usable."
    );

    status.phase = "failed".into();
    status.last_error = Some("2 files left.".into());
    let view = EncryptionView(&status);
    assert_eq!(view.retry(), Some(ProtectionChange::Off));
    assert_eq!(view.change(), ProtectionChange::On);
    assert_eq!(
        view.detail().unwrap(),
        "Some files couldn’t be decrypted yet; they can still be opened. 2 files left. The server tries again in a day."
    );
    assert!(is_encryption_message("encryption-retry: disk full"));
    for (message, said) in [
        ("encryption-running", "Converting the files…"),
        ("encryption-completed", "The files were converted."),
        (
            "encryption-retry: disk full",
            "Some files couldn’t be converted yet: disk full",
        ),
    ] {
        assert_eq!(status_text(message), said);
    }
}

#[test]
fn the_server_s_messages_are_worded() {
    assert_eq!(
        status_text("delete-media-progress:3/10"),
        "Deleting the files: 3 of 10…"
    );
    assert_eq!(status_text("delete-completed"), "The library was deleted.");
    assert_eq!(
        status_text("Fetching M3U playlist..."),
        "Fetching M3U playlist..."
    );
    assert!(deletion_ended("delete-failed: busy"));
    assert!(!deletion_ended("delete-started"));
}

#[test]
fn cleaning_says_what_it_moved() {
    assert_eq!(
        cleaned(&[]),
        "Nothing to clean: every file belongs to a media."
    );
    let files = [("/a".to_owned(), 1024), ("/b".to_owned(), 1024)];
    assert_eq!(cleaned(&files), "Moved 2 files (2 KB) to the trash.");
}

#[test]
fn stats_read_as_lines() {
    let stats: LibraryStats = serde_json::from_value(serde_json::json!({
        "medias": {"count": 3, "size": 2048, "byType": {
            "photo": {"count": 2, "size": 1024}, "video": {"count": 1, "size": 1024}}},
        "storage": {"used": 2048, "free": 1024, "total": 4096},
        "entities": {"movies": 0, "series": 0, "episodes": 0, "people": 1, "tags": 2,
            "books": 0, "channels": 0},
        "duplicates": {"groups": 0, "extraMedias": 0, "extraSize": 0},
        "processing": {
            "faces": {"pending": 2, "failed": 0, "unassigned": 1},
            "embeddings": {"total": 3, "embedded": 3, "pending": 0, "failed": 0},
            "encryption": {"phase": "idle", "processedItems": 0, "totalItems": 0,
                "passwordProtected": false}
        },
        "server": {"databaseSize": 1024, "dataSize": 0}
    }))
    .unwrap();
    let rows = stat_rows(&stats, 0);
    let line = |label: &str| {
        (rows.iter())
            .find(|row| row.label == label)
            .map(|row| row.value.clone())
    };
    assert_eq!(
        line("Medias").unwrap(),
        "3 medias · 2 KB (2 photos, 1 video)"
    );
    assert_eq!(line("Storage").unwrap(), "2 KB used · 1 KB free of 4 KB");
    assert_eq!(line("Content").unwrap(), "1 person · 2 tags");
    assert_eq!(
        line("Faces").unwrap(),
        "2 to scan · 1 face without a person"
    );
    assert_eq!(line("Duplicates"), None);
    assert_eq!(line("Last backup").unwrap(), "Never");
}

#[test]
fn a_new_library_is_checked_then_requested() {
    let mut new = NewLibrary::default();
    assert_eq!(new.name_error(), Some("Enter a name."));
    assert_eq!(new.root_error(), Some("Enter the folder on the server."));
    new.name = " Trips ".into();
    new.root = "/data/trips".into();
    assert!(new.is_valid());
    assert_eq!(new.request().unwrap().password, None);
    new.protect = true;
    let request = new.request().unwrap();
    assert_eq!(
        (request.name.as_str(), request.source.as_str()),
        ("Trips", "PathProvider")
    );
    // The server makes the key: what it is only says to protect.
    assert!(
        request
            .password
            .is_some_and(|password| !password.is_empty())
    );

    let tv = NewLibrary {
        name: "TV".into(),
        kind: LibraryType::Iptv,
        root: "https://example.org/list.m3u".into(),
        protect: true,
        ..Default::default()
    };
    let request = tv.request().unwrap();
    assert_eq!(request.source, "VirtualProvider");
    assert_eq!(request.password, None);

    let links = NewLibrary {
        name: "Links".into(),
        storage: Storage::Virtual,
        ..Default::default()
    };
    assert!(links.is_valid(), "no folder for a virtual library");
    assert_eq!(links.request().unwrap().root, None);
}

#[test]
fn failures_say_why() {
    let forbidden = crate::Error::from_status(403, None, b"");
    assert_eq!(
        failure("refresh the library", &forbidden),
        "Couldn’t refresh the library: you need to be an admin of this library."
    );
    assert!(LibraryRemoval::failure(&forbidden).contains("only the server's admins"));
    let busy = crate::Error::from_status(409, None, b"");
    assert!(failure("protect the files", &busy).contains("another change"));
    // One that doesn't end by itself is told as such.
    let waits = br#"{"message":"The library is being restored"}"#;
    let waits = crate::Error::from_status(409, None, waits);
    assert_eq!(
        failure("protect the files", &waits),
        "Couldn’t protect the files: the library is being restored."
    );
    let missing = crate::Error::from_status(404, None, b"");
    assert!(recovery_key_failure(&missing).contains("isn’t protected"));
    assert!(recovery_key_failure(&busy).contains("another change"));
}
