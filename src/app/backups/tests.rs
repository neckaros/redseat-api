use super::*;
use crate::types::backup::{RestoreFailure, RestorePhase, RestoreStatus};

fn backup(id: &str, name: &str) -> Backup {
    Backup {
        id: id.to_owned(),
        name: name.to_owned(),
        source: FOLDER_SOURCE.to_owned(),
        plugin: None,
        credentials: None,
        library: Some("lib".to_owned()),
        path: "/Backups".to_owned(),
        schedule: Some("0 2 * * *".to_owned()),
        filter: None,
        last: None,
        password: None,
        size: 2048,
        max_versions: 1,
        max_database_versions: 3,
    }
}

fn status(id: &str, status: BackupStatus, current: u64) -> BackupProcessStatus {
    BackupProcessStatus {
        library: Some("lib".to_owned()),
        backup: id.to_owned(),
        status,
        time: 0,
        total: 10,
        current,
        total_size: 4096,
        current_size: 1024,
        estimated_remaining_seconds: Some(300),
    }
}

fn message(
    action: ElementAction,
    backup: Backup,
    status: Option<BackupProcessStatus>,
) -> BackupMessage {
    BackupMessage {
        action,
        backup: BackupWithStatus { backup, status },
    }
}

fn file(id: &str, name: Option<&str>, status: BackupStatus, progress: u64) -> BackupFileProgress {
    BackupFileProgress {
        name: name.map(str::to_owned),
        backup: "b".to_owned(),
        library: None,
        file: format!("media-{id}"),
        id: id.to_owned(),
        size: Some(100),
        status,
        progress,
        error: None,
        estimated_remaining_seconds: None,
    }
}

#[test]
fn schedules_read_as_the_form_shows_them() {
    let daily = Schedule::parse(Some("30 2 * * *"));
    assert_eq!(
        (daily.frequency, daily.time.as_str()),
        (Frequency::Daily, "02:30")
    );
    assert_eq!(daily.describe(), "Every day at 02:30 UTC");

    let weekly = Schedule::parse(Some("0 4 * * 7"));
    assert_eq!((weekly.frequency, weekly.weekday), (Frequency::Weekly, 0));
    assert_eq!(weekly.describe(), "Every Sunday at 04:00 UTC");

    let monthly = Schedule::parse(Some("0 3 15 * *"));
    assert_eq!((monthly.frequency, monthly.day), (Frequency::Monthly, 15));

    // What the presets can't show stays as typed.
    for cron in ["0 3 31 * *", "*/5 * * * *", "0 3 * 1 *", "nonsense"] {
        let custom = Schedule::parse(Some(cron));
        assert_eq!(custom.frequency, Frequency::Custom, "{cron}");
        assert_eq!(custom.cron, cron);
    }
    assert_eq!(Schedule::parse(None).frequency, Frequency::Manual);
    assert_eq!(Schedule::parse(Some("  ")).describe(), "Manual only");
}

#[test]
fn schedules_make_the_server_s_cron() {
    let mut schedule = Schedule {
        frequency: Frequency::Weekly,
        time: "23:05".to_owned(),
        weekday: 1,
        ..Schedule::default()
    };
    assert_eq!(schedule.cron().as_deref(), Some("5 23 * * 1"));
    schedule.frequency = Frequency::Monthly;
    schedule.day = 28;
    assert_eq!(schedule.cron().as_deref(), Some("5 23 28 * *"));
    schedule.frequency = Frequency::Manual;
    assert_eq!(schedule.cron(), None);

    schedule.frequency = Frequency::Daily;
    schedule.time = "25:00".to_owned();
    assert!(schedule.error().is_some());

    schedule.frequency = Frequency::Custom;
    schedule.cron = " 0  2 *  * MON-FRI ".to_owned();
    assert_eq!(schedule.error(), None);
    assert_eq!(schedule.cron().as_deref(), Some("0 2 * * MON-FRI"));
}

#[test]
fn cron_checks_its_fields() {
    for valid in ["0 2 * * *", "*/15 0-6 1,15 JAN-MAR ?", "59 23 31 12 7"] {
        assert_eq!(cron_error(valid), None, "{valid}");
    }
    assert!(cron_error("0 2 * *").unwrap().contains("five"));
    assert_eq!(cron_error("60 2 * * *"), Some("Minutes go from 0 to 59."));
    assert_eq!(cron_error("0 2 * 13 *"), Some("Months go from 1 to 12."));
    assert_eq!(cron_error("0 5-2 * * *"), Some("Hours go from 0 to 23."));
    assert!(cron_error("*/0 * * * *").unwrap().contains("steps"));
    assert!(cron_error("1/2/3 * * * *").unwrap().contains("steps"));
}

#[test]
fn a_new_backup_s_request() {
    let mut form = BackupForm::new();
    assert!(!form.is_valid());
    assert_eq!(form.error(Field::Name), Some("Type a name."));
    assert_eq!(form.choice_error(), Some("Choose a library."));

    form.name = " NAS ".to_owned();
    form.library = Some("lib".to_owned());
    form.schedule.frequency = Frequency::Daily;
    assert!(form.is_valid());
    let request = form.request();
    assert_eq!(request.name, "NAS");
    assert_eq!(request.source, "PathProvider");
    assert_eq!(request.library.as_deref(), Some("lib"));
    assert_eq!(request.schedule.as_deref(), Some("0 2 * * *"));
    assert_eq!(
        (request.max_versions, request.max_database_versions),
        (1, 3)
    );
    assert_eq!(request.password, None);

    // A server backup has no library nor media versions.
    form.scope = Scope::Server;
    form.max_versions = "0".to_owned();
    assert!(form.is_valid());
    assert_eq!(form.request().library, None);

    // A plugin's needs the plugin; its credential goes with it.
    form.destination = Destination::Plugin;
    assert_eq!(form.choice_error(), Some("Choose a storage plugin."));
    form.plugin = Some("p".to_owned());
    form.credentials = Some("c".to_owned());
    let request = form.request();
    assert_eq!(request.source, "PluginProvider");
    assert_eq!(
        (request.plugin.as_deref(), request.credentials.as_deref()),
        (Some("p"), Some("c"))
    );
    form.destination = Destination::Folder;
    assert_eq!(
        (form.request().plugin, form.request().credentials),
        (None, None)
    );

    // A password is proposed, or typed.
    form.set_encrypt(true);
    let proposed = form.password.clone();
    assert_eq!(proposed.len(), 29);
    assert_ne!(new_password(), Some(proposed.clone()));
    assert_eq!(form.request().password, Some(proposed));
    form.password = String::new();
    assert_eq!(form.error(Field::Password), Some("Type a password."));
    form.password = "secret".to_owned();
    assert_eq!(form.request().password.as_deref(), Some("secret"));

    // The server makes the one of a library.
    form.set_scope(Scope::Library);
    form.max_versions = "3".to_owned();
    assert!(!form.shows(Field::Password));
    assert!(form.is_valid());
    let request = form.request();
    assert_eq!((request.password, request.encrypt), (None, true));
}

#[test]
fn an_encrypted_backup_stays_so() {
    let mut saved = backup("b", "NAS");
    let mut form = BackupForm::of(&saved);
    form.set_encrypt(true);
    assert!(!form.shows(Field::Password));
    let update = form.update(&saved).unwrap();
    assert_eq!((update.password, update.encrypt), (None, true));
    assert!(form.resend_note(&saved).is_some());

    saved.password = Some("made".to_owned());
    let mut form = BackupForm::of(&saved);
    assert!(form.encryption_locked() && form.shows(Field::Password));
    form.set_encrypt(false);
    assert!(form.encrypt);
    // The field set alone doesn't hide what stays.
    form.encrypt = false;
    assert!(form.shows(Field::Password));
    form.encrypt = true;
    assert!(form.update(&saved).is_none());
    form.name = "Cloud".to_owned();
    assert_eq!(form.resend_note(&saved), None);
    form.password = "typed".to_owned();
    let update = form.update(&saved).unwrap();
    assert_eq!(update.password.as_deref(), Some("typed"));
    assert!(form.resend_note(&saved).is_some());
}

#[test]
fn a_server_s_backup_is_encrypted_with_the_password_proposed() {
    let saved = Backup {
        library: None,
        ..backup("s", "Server")
    };
    let mut form = BackupForm::of(&saved);
    form.set_encrypt(true);
    let proposed = form.password.clone();
    assert!(form.shows(Field::Password) && !proposed.is_empty());
    let update = form.update(&saved).unwrap();
    assert_eq!((update.password, update.encrypt), (Some(proposed), false));
}

#[test]
fn a_backup_warns_of_what_would_be_lost_or_read() {
    let listed = |backup: Backup| BackupWithStatus {
        backup,
        status: None,
    };
    let server = Backup {
        library: None,
        ..backup("s", "Server")
    };
    let clear = backup("b", "NAS");
    let encrypted = Backup {
        password: Some("made".to_owned()),
        ..clear.clone()
    };
    let library = |password_protected| ServerLibraryForRead {
        id: clear.library.clone().unwrap(),
        password_protected,
        ..Default::default()
    };
    let alone = Backups::new(vec![listed(clear.clone())]);
    assert!(alone.warnings(&clear, &[library(false)]).is_empty());
    assert_eq!(alone.warnings(&clear, &[library(true)]).len(), 1);
    let lost = alone.warnings(&encrypted, &[library(true)]);
    assert_eq!(lost.len(), 1);
    assert_ne!(lost, alone.warnings(&clear, &[library(true)]));
    let both = Backups::new(vec![listed(clear.clone()), listed(server.clone())]);
    assert!(both.warnings(&encrypted, &[]).is_empty());
    assert_eq!(both.warnings(&server, &[]).len(), 1);
    let safe = Backup {
        password: Some("typed".to_owned()),
        ..server
    };
    assert!(both.warnings(&safe, &[]).is_empty());
}

#[test]
fn a_backup_to_restore_is_given_by_its_place() {
    use restore::{RestoreForm, RestoreView, Restores};
    let mut form = RestoreForm {
        plugin: Some("p".to_owned()),
        ..Default::default()
    };
    assert!(!form.is_valid());
    form.password = " kept ".to_owned();
    assert!(form.is_valid());
    let request = form.request();
    assert_eq!(
        (request.source.as_str(), request.plugin),
        (FOLDER_SOURCE, None)
    );
    assert_eq!(request.password, " kept ");
    form.destination = Destination::Plugin;
    assert_eq!(form.request().plugin.as_deref(), Some("p"));
    form.plugin = None;
    assert!(!form.is_valid());

    let status = |library: Option<&str>, phase| RestoreStatus {
        library: library.map(str::to_owned),
        phase,
        ..Default::default()
    };
    let mut restores = Restores::new(vec![status(None, RestorePhase::Listing)]);
    restores.apply(RestoreStatus {
        current: 3,
        total: 12,
        restored: 1,
        missing: 2,
        ..status(Some("lib"), RestorePhase::Files)
    });
    let view = RestoreView(restores.place().unwrap());
    assert!(view.running() && !view.can_stop());
    assert_eq!(view.detail(), "Looking for the backup…");
    let view = RestoreView(restores.library("lib").unwrap());
    assert!(view.can_stop());
    assert_eq!(view.progress(), Some(0.25));
    assert_eq!(
        view.detail(),
        "3 of 12 medias checked. 1 file brought back. 2 files are in no backup."
    );
    restores.apply(RestoreStatus {
        failure: Some(RestoreFailure::WrongPassword),
        ..status(None, RestorePhase::Failed)
    });
    let view = RestoreView(restores.place().unwrap());
    assert_eq!(view.badge(), ("Failed", Tone::Danger));
    assert_eq!(view.detail(), "This password doesn’t open the backup.");
    assert_eq!(view.progress(), None);

    let detail = |library, phase, failure| {
        let status = RestoreStatus {
            restored: 2,
            failed: 3,
            failure,
            ..status(library, phase)
        };
        RestoreView(&status).detail()
    };
    let failed = |library, failure| detail(library, RestorePhase::Failed, Some(failure));
    let (place, library) = (None, Some("lib"));
    for (said, part) in [
        (
            detail(place, RestorePhase::Restarting, None),
            "starts again",
        ),
        (detail(place, RestorePhase::Done, None), "was added"),
        (
            detail(library, RestorePhase::Done, None),
            "2 files brought back.",
        ),
        (detail(library, RestorePhase::Stopped, None), "where it was"),
        (failed(library, RestoreFailure::Files), "(3)"),
        (failed(library, RestoreFailure::NothingFound), "no database"),
        (failed(place, RestoreFailure::NothingFound), "found there"),
        (failed(place, RestoreFailure::NewerServer), "newer version"),
        (failed(place, RestoreFailure::AlreadyThere), "already has"),
        (failed(place, RestoreFailure::Other), "logs"),
    ] {
        assert!(said.contains(part), "{said}");
    }
}

#[test]
fn a_restore_refused_says_why() {
    use restore::restore_failure;
    let said = |status, body: &str| {
        let error = crate::Error::from_status(status, None, body.as_bytes());
        restore_failure("restore the library", &error)
    };
    assert!(said(403, "").contains("only the server's admins"));
    assert!(said(404, "").contains("no longer exists"));
    assert!(said(405, "").contains("update the server first"));
    assert!(said(409, "").contains("being restored already"));
    let deleting = r#"{"message":"Library deletion already in progress"}"#;
    assert_eq!(
        said(409, deleting),
        "Couldn’t restore the library: library deletion already in progress."
    );
}

#[test]
fn a_backup_s_update_holds_what_changed() {
    let saved = backup("b", "NAS");
    let form = BackupForm::of(&saved);
    assert_eq!(form.schedule.frequency, Frequency::Daily);
    assert_eq!(form.update(&saved).map(|_| ()), None);

    let mut form = form;
    form.name = "Cloud".to_owned();
    form.schedule.frequency = Frequency::Manual;
    form.max_database_versions = "5".to_owned();
    let update = form.update(&saved).unwrap();
    assert_eq!(update.name.as_deref(), Some("Cloud"));
    assert_eq!(update.schedule, Some(None));
    assert_eq!(update.max_database_versions, Some(5));
    assert_eq!(
        (update.path, update.source, update.max_versions),
        (None, None, None)
    );
}

#[test]
fn events_keep_the_list() {
    let mut backups = Backups::new(vec![BackupWithStatus {
        backup: backup("b", "NAS"),
        status: None,
    }]);
    backups.apply(&message(ElementAction::Added, backup("a", "Attic"), None));
    let names: Vec<_> = backups
        .list()
        .iter()
        .map(|b| b.backup.name.clone())
        .collect();
    assert_eq!(names, ["Attic", "NAS"]);

    let running = status("b", BackupStatus::InProgress, 3);
    backups.apply(&message(
        ElementAction::Updated,
        backup("b", "NAS"),
        Some(running),
    ));
    // A change without a status keeps the one known.
    backups.saved(backup("b", "NAS 2"));
    let b = backups.get("b").unwrap();
    assert_eq!(b.backup.name, "NAS 2");
    assert!(BackupView::new(b).running());

    backups.apply(&message(ElementAction::Deleted, backup("a", "Attic"), None));
    assert!(backups.get("a").is_none());
}

#[test]
fn a_run_s_files_latest_first() {
    let mut backups = Backups::default();
    for i in 0..12 {
        backups.file(file(
            &i.to_string(),
            Some("photo.jpg"),
            BackupStatus::InProgress,
            0,
        ));
    }
    let files = backups.files("b");
    assert_eq!(files.len(), 10);
    // A light event keeps the name known.
    backups.file(file("11", None, BackupStatus::InProgress, 50));
    assert_eq!(
        backups.files("b")[0],
        ("photo.jpg".to_owned(), "50%".to_owned())
    );
    backups.file(file("11", None, BackupStatus::Done, 100));
    assert_eq!(backups.files("b")[0].1, "100 bytes");
    backups.file(file("10", None, BackupStatus::Error, 0));
    assert_eq!(backups.files("b")[1].1, "Failed");

    // A new run starts with no files.
    backups.apply(&message(
        ElementAction::Updated,
        backup("b", "NAS"),
        Some(status("b", BackupStatus::InProgress, 0)),
    ));
    assert!(backups.files("b").is_empty());
}

#[test]
fn a_card_says_how_it_goes() {
    let mut with = BackupWithStatus {
        backup: backup("b", "NAS"),
        status: Some(status("b", BackupStatus::InProgress, 3)),
    };
    let view = BackupView::new(&with);
    assert_eq!(view.kind(), "Library backup");
    assert_eq!(view.badge(), ("In progress", Tone::Info));
    assert_eq!(view.progress(), Some(0.25));
    assert_eq!(
        view.progress_text().as_deref(),
        Some("3 of 10 files · 1 KB of 4 KB · about 5m left")
    );
    assert_eq!(view.schedule(), "Every day at 02:00 UTC");
    assert_eq!(view.last(0), "Never");
    assert_eq!(view.stored(), "2 KB");
    assert_eq!(view.encryption(true), "Library encrypted");
    assert_eq!(view.destination(&[]), "Folder on the server");

    with.status = Some(status("b", BackupStatus::Error, 0));
    with.backup.password = Some("x".to_owned());
    let view = BackupView::new(&with);
    assert_eq!(view.badge(), ("Failed", Tone::Danger));
    assert!(view.error().is_some());
    assert_eq!(view.progress(), None);
    assert_eq!(view.encryption(false), "Encrypted");
    assert_eq!(view.password(), Some("x"));
}
