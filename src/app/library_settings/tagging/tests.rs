use std::time::Duration;

use super::*;

fn status(json: serde_json::Value) -> MediaTaggingStatus {
    serde_json::from_value(json).unwrap()
}

/// WD v3 assigned only for new medias, mid-way, with older-version medias; a model
/// installed by hand, up to date.
fn two_models() -> MediaTaggingStatus {
    status(serde_json::json!({
        "running": false,
        "models": [
            {"plugin": "p1", "path": "tagger:wd-v3", "name": "WD v3",
             "version": "wd-v3/385e7f992534", "start": 1_796_947_200_000_i64,
             "model": "available", "total": 12000, "done": 9000, "outdated": 120,
             "pending": 48, "failed": 2, "skipped": 2950},
            {"plugin": "p2", "path": "wd-v1-4-tags.onnx", "name": "Custom",
             "version": "custom", "model": "available", "total": 12000, "done": 12000,
             "pending": 0, "failed": 0, "skipped": 0}
        ]
    }))
}

fn pass(model: &str, state: TaggingPassState) -> TaggingProgressMessage {
    TaggingProgressMessage {
        library: "l".into(),
        model: model.into(),
        state,
        processed: 12,
        tagged: 11,
        total: 5400,
    }
}

fn plugin(json: serde_json::Value) -> Plugin {
    serde_json::from_value(json).unwrap()
}

fn plugins() -> Vec<Plugin> {
    let model = |id: &str, name: &str, path: &str, installed: bool, libraries: &[&str]| {
        plugin(serde_json::json!({
            "id": id, "name": name, "description": "Tags photos.", "path": path,
            "capabilities": ["imageClassification"], "settings": {},
            "libraries": libraries, "installed": installed, "version": 1
        }))
    };
    vec![
        model("p1", "WD v3", "tagger:wd-v3", true, &["l"]),
        model("tagger:ram-plus", "RAM++", "tagger:ram-plus", false, &[]),
        model("p3", "another", "other.onnx", true, &["other library"]),
        plugin(serde_json::json!({
            "id": "p4", "name": "Metadata", "description": "", "path": "meta.wasm",
            "capabilities": ["lookupMetadata"], "settings": {}, "libraries": [],
            "installed": true, "version": 1
        })),
    ]
}

#[test]
fn a_model_says_its_counts_dates_and_version() {
    let status = two_models();
    let passes = TaggingPasses::default();
    let view = TaggingView {
        library: "l",
        status: Some(&status),
        passes: &passes,
        plugins: None,
    };
    let models = view.models();
    let wd = models[0];
    assert_eq!(wd.badge(), ("Waiting", Tone::Muted));
    assert_eq!(
        wd.counts(),
        "9,000 of 12,000 tagged · 48 pending · 2 failed"
    );
    assert_eq!(wd.version(), "Version wd-v3/385e7f992534");
    assert_eq!(
        wd.older(0).unwrap(),
        "Only medias added since Dec 11, 2026 are tagged: 2,950 older ones are not."
    );
    // The user's day: midnight UTC is still the day before in New York.
    assert!(wd.older(-5 * 3600).unwrap().contains("Dec 10, 2026"));
    assert_eq!(
        wd.outdated().unwrap(),
        "120 medias were tagged by an older version of the model."
    );
    assert_eq!(wd.retag_label(), "Tag 120 medias again");
    assert_eq!(
        wd.detail().unwrap(),
        "The next pass starts within 10 minutes."
    );
    assert_eq!(wd.progress(), Some(0.75));
    assert_eq!(
        wd.actions(),
        ModelActions {
            tag_older: true,
            retag_outdated: true,
            retag_all: true,
            // Not a server admin: its plugins were not read.
            take_off: false,
        }
    );

    let custom = models[1];
    assert_eq!(custom.badge(), ("Up to date", Tone::Success));
    assert_eq!(custom.version(), "Installed by hand");
    assert_eq!(
        (custom.older(0), custom.outdated(), custom.detail()),
        (None, None, None)
    );
    assert!(!custom.actions().tag_older && !custom.actions().retag_outdated);
}

#[test]
fn a_pass_shows_while_it_runs_and_its_end_reads_the_counts_again() {
    let status = two_models();
    let mut passes = TaggingPasses::default();
    passes.apply(pass("tagger:wd-v3", TaggingPassState::Started));
    fn view<'a>(status: &'a MediaTaggingStatus, passes: &'a TaggingPasses) -> TaggingView<'a> {
        TaggingView {
            library: "l",
            status: Some(status),
            passes,
            plugins: None,
        }
    }
    let wd = view(&status, &passes).models()[0];
    assert_eq!(wd.badge(), ("Starting", Tone::Info));
    assert_eq!(wd.detail().unwrap(), "Loading the model…");
    // A pass under way: Tag now waits.
    assert!(!view(&status, &passes).actions().tag_now);
    assert!(view(&status, &passes).actions().retry_failed);

    passes.apply(pass("tagger:wd-v3", TaggingPassState::Running));
    let wd = view(&status, &passes).models()[0];
    assert_eq!(wd.badge(), ("Tagging", Tone::Info));
    assert_eq!(wd.detail().unwrap(), "This pass: 12 of 5,400 processed");
    assert!(passes.of("wd-v1-4-tags.onnx").is_none());

    let running = pass("tagger:wd-v3", TaggingPassState::Running);
    assert!(!TaggingPasses::reads_again(
        &running,
        Duration::from_secs(2)
    ));
    assert!(TaggingPasses::reads_again(&running, REFRESH));

    let failed = pass("tagger:wd-v3", TaggingPassState::Failed);
    assert!(TaggingPasses::reads_again(&failed, Duration::ZERO));
    passes.apply(failed);
    let wd = view(&status, &passes).models()[0];
    assert_eq!(wd.badge(), ("Failed", Tone::Danger));
    assert!(wd.detail().unwrap().contains("server log"));
    assert!(view(&status, &passes).actions().tag_now);

    passes.apply(pass("tagger:wd-v3", TaggingPassState::Interrupted));
    let wd = view(&status, &passes).models()[0];
    assert_eq!(wd.badge(), ("Waiting", Tone::Muted));
    assert_eq!(
        wd.detail().unwrap(),
        "The last pass stopped after repeated failures. A later pass carries on."
    );

    // Interrupted with nothing pending: no later pass takes the medias it gave up on.
    let mut done = two_models();
    done.models[0].counts.pending = 0;
    let wd = view(&done, &passes).models()[0];
    assert_eq!(wd.badge(), ("Up to date", Tone::Success));
    assert_eq!(
        wd.detail().unwrap(),
        "The last pass stopped after repeated failures. Retry failed tags the medias it gave up on."
    );
    done.models[0].counts.failed = 0;
    assert_eq!(view(&done, &passes).models()[0].detail(), None);
}

#[test]
fn a_model_not_on_disk_says_why() {
    let passes = TaggingPasses::default();
    let models = |status: &MediaTaggingStatus| -> Vec<(&'static str, Tone, Option<String>)> {
        let view = TaggingView {
            library: "l",
            status: Some(status),
            passes: &passes,
            plugins: None,
        };
        (view.models().iter())
            .map(|model| {
                let (badge, tone) = model.badge();
                (badge, tone, model.detail())
            })
            .collect()
    };
    let mut status = two_models();
    status.models[0].model = TaggingModelState::Downloading;
    status.models[1].model = TaggingModelState::Missing;
    let read = models(&status);
    assert_eq!((read[0].0, read[0].1), ("Downloading model", Tone::Info));
    assert_eq!((read[1].0, read[1].1), ("Model file missing", Tone::Danger));

    status.models[0].model = TaggingModelState::Missing;
    status.running = true;
    let read = models(&status);
    assert_eq!((read[0].0, read[0].1), ("Not downloaded", Tone::Muted));
    assert_eq!(
        read[0].2.as_deref(),
        Some("Downloaded the first time a media needs it.")
    );

    status.models[0].model = TaggingModelState::Available;
    assert_eq!(
        models(&status)[0].2.as_deref(),
        Some("A pass is running on the server. These medias come next.")
    );
}

#[test]
fn the_library_lists_the_models_it_can_assign() {
    let status = two_models();
    let passes = TaggingPasses::default();
    let plugins = plugins();
    let view = TaggingView {
        library: "l",
        status: Some(&status),
        passes: &passes,
        plugins: Some(&plugins),
    };
    // Assigned (p1), and not a model (p4), are left out; installed first.
    let others = view.other_models();
    let ids: Vec<&str> = others
        .iter()
        .map(|model| model.plugin.id.as_str())
        .collect();
    assert_eq!(ids, ["p3", "tagger:ram-plus"]);
    assert_eq!(others[0].assign_button(), "Assign…");
    assert!(others[0].removes_tags());
    assert_eq!(others[0].badge().0, "Installed by hand");
    assert_eq!(others[1].assign_button(), "Install and assign…");
    assert!(others[1].needs_install() && !others[1].removes_tags());
    assert_eq!(others[1].badge().0, "Built-in, not installed");
    // A built-in's description says it downloads already.
    assert_eq!(Assign::description(others[1].plugin), "Tags photos.");
    let bare = plugin(serde_json::json!({
        "id": "tagger:x", "name": "X", "description": " ", "path": "tagger:x",
        "capabilities": ["imageClassification"], "settings": {}, "libraries": [],
        "installed": false, "version": 1
    }));
    assert_eq!(
        Assign::description(&bare),
        "The model is downloaded the first time a media needs it."
    );
    let custom = plugin(serde_json::json!({
        "id": "c", "name": "C", "description": "", "path": "c.onnx",
        "capabilities": ["imageClassification"], "settings": {}, "libraries": [],
        "installed": false, "version": 1
    }));
    assert_eq!(Assign::description(&custom), "");
    assert_eq!(
        OtherModel { plugin: &custom }.badge(),
        ("Not installed", Tone::Muted)
    );

    // Without the plugins (not a server admin): nothing to assign.
    let view = TaggingView {
        plugins: None,
        ..view
    };
    assert!(view.other_models().is_empty());
}

#[test]
fn a_library_without_models_says_who_assigns_one() {
    let empty = status(serde_json::json!({"running": false, "models": []}));
    let passes = TaggingPasses::default();
    let plugins = plugins();
    let view = TaggingView {
        library: "l",
        status: Some(&empty),
        passes: &passes,
        plugins: Some(&plugins),
    };
    assert_eq!(
        view.empty(),
        Some("No model tags this library yet. Assign one below.")
    );
    assert_eq!(view.actions(), TaggingActions::default());
    // A server admin with no model to assign.
    let none: Vec<Plugin> = Vec::new();
    let nothing = TaggingView {
        plugins: Some(&none),
        ..view
    };
    assert_eq!(nothing.empty(), Some("No model tags this library yet."));
    let view = TaggingView {
        plugins: None,
        ..view
    };
    assert!(
        view.empty()
            .unwrap()
            .ends_with("A server admin can assign one.")
    );
    let view = TaggingView {
        status: None,
        ..view
    };
    assert_eq!(view.empty(), None);
}

#[test]
fn assigning_and_taking_off_change_the_plugin() {
    let only_new = serde_json::to_value(Assign::update("l", true)).unwrap();
    assert_eq!(only_new["addLibraries"], serde_json::json!(["l"]));
    assert_eq!(only_new["onlyNewMedias"], serde_json::json!(true));
    let every_media = serde_json::to_value(Assign::update("l", false)).unwrap();
    assert!(every_media.get("onlyNewMedias").is_none());
    assert_eq!(every_media["addLibraries"], serde_json::json!(["l"]));
    let off = serde_json::to_value(take_off("l")).unwrap();
    assert_eq!(off["removeLibraries"], serde_json::json!(["l"]));
    assert!(Assign::only_new_description(false).starts_with("Every media"));
}

#[test]
fn the_wording_names_the_model_and_the_library() {
    assert_eq!(
        RemoveTags::title("WD v3", "Family"),
        "Remove the tags of “WD v3” from “Family”?"
    );
    assert!(RemoveTags::DESCRIPTION.contains("can’t be undone"));
    let assigned = Error::from_status(409, Some("/tags"), b"");
    assert_eq!(
        RemoveTags::failure(&assigned),
        "Couldn’t remove the tags: take the model off this library first, then remove its tags."
    );
    let forbidden = Error::from_status(403, Some("/tags"), b"");
    assert!(RemoveTags::failure(&forbidden).ends_with("you need to be an admin of this library."));
    assert_eq!(
        RetagAll::title("WD v3"),
        "Tag every media again with “WD v3”?"
    );
    assert!(RetagAll::description(9000).contains("the 9,000 medias"));
    assert!(taken_off("WD v3", "Family").contains("remove them under Other models"));
    let busy = MediaTaggingProcessResult {
        status: MediaTaggingProcessStatus::AlreadyRunning,
        message: String::new(),
    };
    assert!(process_notice(&busy).is_some());
    assert!(applies(&LibraryType::Photos) && !applies(&LibraryType::Iptv));
    assert!(unavailable(true).is_some() && unavailable(false).is_none());
}

/// A model assigned under one row of its path is assigned under every row of it.
#[test]
fn a_model_is_assigned_by_its_path() {
    let model = |id: &str, path: &str, installed: bool, libraries: &[&str]| {
        plugin(serde_json::json!({
            "id": id, "name": id, "description": "", "path": path,
            "capabilities": ["imageClassification"], "settings": {},
            "libraries": libraries, "installed": installed, "version": 1
        }))
    };
    let passes = TaggingPasses::default();
    let ids = |status: &MediaTaggingStatus, plugins: &[Plugin]| -> Vec<String> {
        let view = TaggingView {
            library: "l",
            status: Some(status),
            passes: &passes,
            plugins: Some(plugins),
        };
        (view.other_models().iter())
            .map(|model| model.plugin.id.clone())
            .collect()
    };

    // Two rows of one file installed by hand: the status names the first.
    let status = two_models();
    let plugins = vec![
        model("p2", "wd-v1-4-tags.onnx", true, &["l"]),
        model("p2 again", "wd-v1-4-tags.onnx", true, &[]),
        model("p5", "other.onnx", true, &[]),
    ];
    assert_eq!(ids(&status, &plugins), ["p5"]);
    // Read before the status lists it: the other row's libraries tell.
    let empty = status_of(&[]);
    assert_eq!(ids(&empty, &plugins), ["p5"]);

    // A built-in listed not installed (id = path) beside its row, installed under a
    // generated id and assigned.
    let status = status_of(&[("p9", "tagger:ram-plus")]);
    let plugins = vec![
        model("tagger:ram-plus", "tagger:ram-plus", false, &[]),
        model("p9", "tagger:ram-plus", true, &["l"]),
        model("tagger:wd-v3", "tagger:wd-v3", false, &[]),
    ];
    assert_eq!(ids(&status, &plugins), ["tagger:wd-v3"]);
    // The status alone says so too (the plugin list read before the assignment).
    let stale = vec![
        model("tagger:ram-plus", "tagger:ram-plus", false, &[]),
        model("tagger:wd-v3", "tagger:wd-v3", false, &[]),
    ];
    assert_eq!(ids(&status, &stale), ["tagger:wd-v3"]);
}

fn status_of(models: &[(&str, &str)]) -> MediaTaggingStatus {
    let models: Vec<_> = (models.iter())
        .map(|(id, path)| {
            serde_json::json!({
                "plugin": id, "path": path, "name": id, "version": "v",
                "model": "available", "total": 10, "done": 10, "pending": 0,
                "failed": 0, "skipped": 0
            })
        })
        .collect();
    status(serde_json::json!({"running": false, "models": models}))
}

#[test]
fn tag_all_again_shows_only_beside_medias_not_outdated() {
    let passes = TaggingPasses::default();
    let mut status = two_models();
    let actions = |status: &MediaTaggingStatus| {
        let view = TaggingView {
            library: "l",
            status: Some(status),
            passes: &passes,
            plugins: None,
        };
        view.models()[0].actions()
    };
    // 9,000 tagged, 120 outdated: both buttons.
    assert!(actions(&status).retag_outdated && actions(&status).retag_all);
    // Every media tagged is outdated: "Tag N medias again" does it all.
    status.models[0].counts.outdated = 9000;
    assert!(actions(&status).retag_outdated && !actions(&status).retag_all);
    // Nothing tagged: neither.
    status.models[0].counts.done = 0;
    status.models[0].counts.outdated = 0;
    assert!(!actions(&status).retag_outdated && !actions(&status).retag_all);
}

#[test]
fn only_a_server_admin_takes_a_model_off() {
    let status = two_models();
    let passes = TaggingPasses::default();
    let plugins = plugins();
    let view = TaggingView {
        library: "l",
        status: Some(&status),
        passes: &passes,
        plugins: Some(&plugins),
    };
    assert!(view.models().iter().all(|model| model.actions().take_off));
    let view = TaggingView {
        plugins: None,
        ..view
    };
    assert!(view.models().iter().all(|model| !model.actions().take_off));

    // A change of a plugin: a 403 means a server admin, a 404 the plugin.
    let forbidden = Error::from_status(403, Some("/plugins/p1"), b"");
    assert_eq!(
        take_off_failure(&forbidden),
        "Couldn’t take the model off: only the server's admins manage plugins."
    );
    assert_eq!(
        Assign::failure(&forbidden),
        "Couldn’t assign the model: only the server's admins manage plugins."
    );
    let gone = Error::from_status(404, Some("/plugins/p1"), b"");
    assert_eq!(
        Assign::failure(&gone),
        "Couldn’t assign the model: this plugin no longer exists."
    );
}

#[test]
fn one_media_is_said_in_the_singular() {
    let passes = TaggingPasses::default();
    let mut status = two_models();
    let model = |status: &MediaTaggingStatus| -> (Option<String>, Option<String>, String) {
        let view = TaggingView {
            library: "l",
            status: Some(status),
            passes: &passes,
            plugins: None,
        };
        let model = view.models()[0];
        (model.older(0), model.outdated(), model.retag_label())
    };
    status.models[0].counts.skipped = 0;
    status.models[0].counts.outdated = 1;
    let (older, outdated, label) = model(&status);
    assert_eq!(
        older.unwrap(),
        "Only medias added since Dec 11, 2026 are tagged."
    );
    assert_eq!(
        outdated.unwrap(),
        "1 media was tagged by an older version of the model."
    );
    assert_eq!(label, "Tag 1 media again");
    status.models[0].counts.skipped = 1;
    assert_eq!(
        model(&status).0.unwrap(),
        "Only medias added since Dec 11, 2026 are tagged: 1 older one is not."
    );
    assert_eq!(
        RetagAll::description(1),
        "The model tags the media it tagged again, in the background. On a large library this can take hours."
    );
}
