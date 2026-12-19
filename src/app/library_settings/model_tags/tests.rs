use super::*;

fn tag(json: serde_json::Value) -> ModelTag {
    serde_json::from_value(json).unwrap()
}

fn generated() -> ModelTag {
    tag(serde_json::json!({
        "id": "wd-v3:444", "name": "long hair", "state": "generated",
        "tag": {"id": "t1", "name": "long hair", "path": "/ai/wd-v3/"}, "medias": 1200, "merges": true
    }))
}

fn validated() -> ModelTag {
    tag(serde_json::json!({
        "id": "wd-v3:5", "name": "sky", "state": "validated",
        "tag": {"id": "t2", "name": "Sky", "path": "/ai/wd-v3/"}, "medias": 1, "merges": true
    }))
}

fn merged() -> ModelTag {
    tag(serde_json::json!({
        "id": "wd-v3:7", "name": "cat", "state": "merged",
        "tag": {"id": "t3", "name": "Cats", "path": "/animals/"}, "medias": 0
    }))
}

fn absent() -> ModelTag {
    tag(serde_json::json!({"id": "wd-v3:9", "name": "dog", "state": "absent", "medias": 0}))
}

fn counts() -> ModelTagCounts {
    ModelTagCounts {
        generated: 1200,
        validated: 3,
        merged: 2,
        absent: 9000,
    }
}

#[test]
fn tabs_count_their_rows_and_absent_comes_with_the_switch() {
    assert_eq!(
        Tab::tabs(false),
        [Tab::All, Tab::Generated, Tab::Validated, Tab::Merged]
    );
    assert_eq!(Tab::tabs(true).last(), Some(&Tab::Absent));
    let counts = counts();
    let labels: Vec<String> = (Tab::tabs(true).into_iter())
        .map(|tab| tab.label(Some(&counts), true))
        .collect();
    assert_eq!(
        labels,
        [
            "All 10,205",
            "Generated 1,200",
            "Validated 3",
            "Merged 2",
            "Absent 9,000"
        ]
    );
    // Without the switch the absent ones count nowhere.
    assert_eq!(Tab::All.label(Some(&counts), false), "All 1,205");
    assert_eq!(Tab::Merged.label(None, false), "Merged");
    assert_eq!(Tab::Absent.keep(false), Tab::All);
    assert_eq!(Tab::Absent.keep(true), Tab::Absent);
    assert_eq!(Tab::Merged.keep(false), Tab::Merged);
}

#[test]
fn a_page_asks_for_the_search_the_tab_and_the_switch() {
    let first = query("  hair ", Tab::Merged, true, 0);
    assert_eq!(first.q.as_deref(), Some("hair"));
    assert_eq!(first.state, Some(ModelTagState::Merged));
    assert!(first.all);
    assert_eq!((first.offset, first.limit), (None, Some(PAGE)));
    let next = query("", Tab::All, false, 100);
    assert_eq!((next.q, next.state, next.all), (None, None, false));
    assert_eq!(next.offset, Some(100));

    assert_eq!(next_offset(100, 250), Some(100));
    assert_eq!(next_offset(250, 250), None);
    assert_eq!(next_offset(0, 0), None);
}

#[test]
fn rows_say_their_state_and_offer_one_way_on() {
    let rows = [generated(), validated(), merged(), absent()];
    let seen: Vec<(String, Tone, Option<String>, Vec<&str>)> = (rows.iter())
        .map(|tag| {
            let row = ModelTagRow { tag };
            let (state, tone) = row.state();
            let actions = row.actions().into_iter().map(RowAction::label).collect();
            (state, tone, row.medias(), actions)
        })
        .collect();
    assert_eq!(
        seen,
        [
            (
                "Generated".to_owned(),
                Tone::Info,
                Some("1,200 medias".to_owned()),
                vec!["Validate", "Merge into…"]
            ),
            (
                "Validated".to_owned(),
                Tone::Success,
                Some("1 media".to_owned()),
                vec!["Merge into…"]
            ),
            (
                "In /animals/Cats".to_owned(),
                Tone::Muted,
                Some("No medias".to_owned()),
                vec!["Move to…"]
            ),
            (
                "Not in the library".to_owned(),
                Tone::Muted,
                None,
                vec!["Attach to…"]
            ),
        ]
    );
    let merged = merged();
    let row = ModelTagRow { tag: &merged };
    assert_eq!(row.name(), "cat");
    assert_eq!(row.id(), "wd-v3:7");
    assert_eq!(row.skip(), ["t3"]);
    assert!(ModelTagRow { tag: &absent() }.skip().is_empty());

    // Without the model's list: the holding tag's name, else the id.
    let mut unnamed = merged.clone();
    unnamed.name = None;
    assert_eq!(ModelTagRow { tag: &unnamed }.name(), "Cats");
    let mut bare = absent();
    bare.name = None;
    assert_eq!(ModelTagRow { tag: &bare }.name(), "wd-v3:9");

    let root = ModelTagHolder {
        id: "t".into(),
        name: "Hair".into(),
        path: "/".into(),
    };
    assert_eq!(holder_path(&root), "Hair");
    assert!(!RowAction::Validate.picks() && RowAction::Attach.picks());

    // A tag of the model's that moving the id would not merge (it holds other ids, or
    // has child tags): only the id moves.
    let labels = |tag: &ModelTag| -> Vec<&str> {
        (ModelTagRow { tag }.actions().into_iter())
            .map(RowAction::label)
            .collect()
    };
    let mut generated = generated();
    generated.merges = false;
    assert_eq!(labels(&generated), ["Validate", "Move to…"]);
    let mut validated = validated();
    validated.merges = false;
    assert_eq!(labels(&validated), ["Move to…"]);
    let moved = RowAction::Move
        .confirm(&ModelTagRow { tag: &validated }, "Clouds")
        .unwrap();
    assert!(
        moved
            .description
            .starts_with("The medias already tagged “Sky” stay as they are."),
        "{}",
        moved.description
    );
}

#[test]
fn confirmations_tell_where_the_medias_go() {
    let generated = generated();
    let row = ModelTagRow { tag: &generated };
    assert!(RowAction::Validate.confirm(&row, "x").is_none());
    let merge = RowAction::Merge.confirm(&row, "Hair").unwrap();
    assert_eq!(merge.title, "Merge “long hair” into “Hair”?");
    assert_eq!(
        merge.description,
        "Its medias, other names and ids go to “Hair”, then “long hair” is deleted. The model’s next predictions of “long hair” go to “Hair”."
    );
    assert_eq!(merge.button, "Merge");

    let merged = merged();
    let row = ModelTagRow { tag: &merged };
    let moved = RowAction::Move.confirm(&row, "Kittens").unwrap();
    assert_eq!(moved.title, "Move “cat” to “Kittens”?");
    assert_eq!(
        moved.description,
        "The medias already tagged “Cats” stay as they are. The model’s next predictions of “cat” go to “Kittens”."
    );
    let absent = absent();
    let row = ModelTagRow { tag: &absent };
    let attach = RowAction::Attach.confirm(&row, "Dogs").unwrap();
    assert_eq!(
        (attach.title.as_str(), attach.button),
        ("Attach “dog” to “Dogs”?", "Attach")
    );
    assert!(
        attach
            .description
            .starts_with("The medias already tagged “Dogs” stay")
    );
    assert_eq!(
        RowAction::Attach.done(&row, "Dogs"),
        "“dog” was attached to “Dogs”."
    );
}

#[test]
fn a_picker_s_title_names_the_tag_first() {
    let (generated, merged, absent) = (generated(), merged(), absent());
    let title = |action: RowAction, tag: &ModelTag| action.pick_title(&ModelTagRow { tag });
    assert_eq!(
        title(RowAction::Merge, &generated),
        "Merge “long hair” into…"
    );
    assert_eq!(title(RowAction::Move, &merged), "Move “cat” to…");
    assert_eq!(title(RowAction::Attach, &absent), "Attach “dog” to…");
}

/// The server's error, in its envelope.
fn error(status: u16, message: &str) -> Error {
    let body = serde_json::json!({
        "error": {"value": {"type": "Custom", "message": message}, "reqUuid": "u1"}
    })
    .to_string();
    Error::from_status(status, None, body.as_bytes())
}

#[test]
fn failures_say_what_the_server_refused() {
    assert_eq!(
        failure(
            RowAction::Move.action(),
            &error(409, "The tag list of WD v3 can't be read: no tag list")
        ),
        "Couldn’t move the tag: the tag list of WD v3 can't be read: no tag list."
    );
    assert_eq!(
        failure("attach the tag", &error(400, "ai is the models' folder.")),
        "Couldn’t attach the tag: ai is the models' folder."
    );
    assert_eq!(
        failure("merge the tag", &error(404, "not found")),
        "Couldn’t merge the tag: the tag or the model no longer exists."
    );
    assert_eq!(
        failure("merge the tag", &error(403, "no")),
        "Couldn’t merge the tag: you need to be an admin of this library."
    );
    // A name or an acronym first stays as it is.
    assert_eq!(
        failure("move the tag", &error(409, "WD v3 has no tag list")),
        "Couldn’t move the tag: WD v3 has no tag list."
    );
    assert_eq!(
        failure("move the tag", &error(400, "I can't")),
        "Couldn’t move the tag: I can't."
    );
    // Without words of the server's: the usual wording.
    let typed = br#"{"error":{"value":{"type":"INVALID_PARAMS"},"reqUuid":"u1"}}"#;
    assert_eq!(
        failure("move the tag", &Error::from_status(400, None, typed)),
        "Couldn’t move the tag: the server refused it."
    );
}

fn plugin(id: &str, name: &str, path: &str, installed: bool) -> Plugin {
    serde_json::from_value(serde_json::json!({
        "id": id, "name": name, "description": "", "path": path,
        "capabilities": ["imageClassification"], "settings": {}, "libraries": [],
        "installed": installed, "version": 1
    }))
    .unwrap()
}

#[test]
fn choices_come_from_the_other_models_by_path() {
    let status: MediaTaggingStatus = serde_json::from_value(serde_json::json!({
        "running": false,
        "models": [
            {"plugin": "p1", "path": "tagger:wd-v3", "name": "WD v3", "version": "v",
             "model": "available", "total": 1, "done": 1, "pending": 0, "failed": 0,
             "skipped": 0},
            {"plugin": "p2", "path": "custom.onnx", "name": "Custom", "version": "custom",
             "model": "available", "total": 1, "done": 1, "pending": 0, "failed": 0,
             "skipped": 0}
        ]
    }))
    .unwrap();
    let plugins = [
        plugin("p1", "WD v3", "tagger:wd-v3", true),
        plugin("p2 again", "Custom", "custom.onnx", true),
        plugin("p3", "RAM++", "tagger:ram-plus", true),
        plugin("tagger:other", "Not installed", "tagger:other", false),
    ];
    let sources = copy_sources("p1", Some(&status), Some(&plugins));
    let seen: Vec<(&str, &str)> = (sources.iter())
        .map(|s| (s.plugin.as_str(), s.name.as_str()))
        .collect();
    assert_eq!(seen, [("p2", "Custom"), ("p3", "RAM++")]);
    // A model taken off (not in the status) as the target: its path is left out too.
    let sources = copy_sources("p3", Some(&status), Some(&plugins));
    let seen: Vec<&str> = sources.iter().map(|s| s.plugin.as_str()).collect();
    assert_eq!(seen, ["p2", "p1"]);
    // Without the plugins (not a server admin): the assigned models.
    let sources = copy_sources("p1", Some(&status), None);
    assert_eq!(sources.len(), 1);

    let mut counts = ModelTagCounts::default();
    assert_eq!(CopySource::choices(&counts), None);
    counts.generated = 50;
    assert_eq!(CopySource::choices(&counts), None, "nothing of a person's");
    counts.merged = 1;
    assert_eq!(CopySource::choices(&counts).unwrap(), "1 of your tags");
    counts.validated = 1999;
    assert_eq!(CopySource::choices(&counts).unwrap(), "2,000 of your tags");
}

fn item(tag: &str, source: &str, target: Option<&str>, name: Option<&str>) -> ModelTagCopyItem {
    ModelTagCopyItem {
        tag: ModelTagHolder {
            id: tag.to_lowercase(),
            name: tag.into(),
            path: "/".into(),
        },
        source_id: source.into(),
        target_id: target.map(str::to_owned),
        name: name.map(str::to_owned),
        conflict_with: None,
    }
}

fn copy_result(applied: bool, source_assigned: bool) -> ModelTagsCopyResult {
    let mut conflict = item("Kitty", "ram-plus:2", Some("wd-v3:7"), Some("cat"));
    conflict.conflict_with = Some(ModelTagHolder {
        id: "cats".into(),
        name: "Cats".into(),
        path: "/animals/".into(),
    });
    ModelTagsCopyResult {
        copied: vec![
            item("Hair", "ram-plus:1", Some("wd-v3:444"), Some("long hair")),
            item("Sea", "ram-plus:3", Some("wd-v3:8"), Some("sea")),
        ],
        merged: vec![item("Sky", "ram-plus:4", Some("wd-v3:5"), Some("sky"))],
        conflicts: vec![conflict],
        unmatched: vec![
            item("Mine", "ram-plus:5", None, Some("my thing")),
            item("Other", "ram-plus:6", None, None),
        ],
        source_assigned,
        applied,
    }
}

#[test]
fn a_dry_run_says_what_the_copy_would_do() {
    let result = copy_result(false, true);
    let preview = CopyPreview {
        result: &result,
        target: "WD v3",
        source: "RAM++",
    };
    assert_eq!(
        CopyPreview::title("RAM++", "WD v3"),
        "Use the choices made on “RAM++” for “WD v3”?"
    );
    assert_eq!(
        preview.summary(),
        "3 of your tags get WD v3’s id, 2 have no tag of that name in WD v3, 1 conflict."
    );
    assert_eq!(
        preview.warning().unwrap(),
        "“RAM++” still tags this library. Take it off first: otherwise neither model replaces the other’s scores on the tags they share."
    );
    assert!(!preview.nothing());
    let sections = preview.sections();
    let titles: Vec<&str> = sections.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "Get the id (2)",
            "Merge (1)",
            "Conflicts (1)",
            "No match (2)"
        ]
    );
    assert_eq!(
        sections[0].rows[0],
        CopyRow {
            tag: "Hair".into(),
            detail: "WD v3’s “long hair”".into()
        }
    );
    assert_eq!(
        sections[1].rows[0].detail,
        "WD v3’s tag “sky” merged into it"
    );
    assert_eq!(
        sections[2].rows[0].detail,
        "“cat” goes to /animals/Cats instead"
    );
    let unmatched: Vec<&str> = (sections[3].rows.iter())
        .map(|r| r.detail.as_str())
        .collect();
    assert_eq!(
        unmatched,
        [
            "No tag named “my thing” in WD v3",
            "No name to look for in WD v3"
        ]
    );
}

#[test]
fn an_applied_copy_says_what_it_did() {
    let result = copy_result(true, false);
    let preview = CopyPreview {
        result: &result,
        target: "WD v3",
        source: "RAM++",
    };
    assert_eq!(preview.summary(), "3 of your tags got WD v3’s id.");
    assert_eq!(preview.warning(), None);
    assert_eq!(preview.sections()[0].title, "Got the id (2)");

    let empty = ModelTagsCopyResult {
        copied: vec![],
        merged: vec![],
        conflicts: vec![],
        unmatched: vec![item("Mine", "ram-plus:5", None, Some("mine"))],
        source_assigned: false,
        applied: false,
    };
    let preview = CopyPreview {
        result: &empty,
        target: "WD v3",
        source: "RAM++",
    };
    assert!(preview.nothing());
    assert_eq!(
        preview.summary(),
        "0 of your tags get WD v3’s id, 1 has no tag of that name in WD v3."
    );
}
