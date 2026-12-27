use serde_json::json;

use super::*;

const DAY: i64 = 86_400_000;

fn tools(list: serde_json::Value) -> Tools {
    Tools::new(serde_json::from_value(list).unwrap())
}

#[test]
fn a_card_says_the_version_and_when_it_was_installed() {
    let tools = tools(json!([
        { "id": "ffmpeg", "version": "n9.1", "installed": 7 * DAY, "updating": false },
        { "id": "ytDlp", "updating": false },
        { "id": "galleryDl", "installed": 1, "updating": false },
        { "id": "ofANewerServer", "version": "1", "updating": true }
    ]));
    let views = tools.views();
    let said: Vec<_> = (views.iter())
        .map(|view| (view.name(), view.version(), view.button()))
        .collect();
    assert_eq!(
        said,
        [
            ("FFmpeg", "n9.1", "Update"),
            ("yt-dlp", "Not installed", "Install"),
            ("gallery-dl", "Unknown version", "Update"),
        ]
    );
    assert_eq!(views[0].installed(9 * DAY).as_deref(), Some("2 days ago"));
    assert_eq!(views[1].installed(9 * DAY), None);
    assert!(!tools.updating(), "a tool not shown isn't waited for");
}

#[test]
fn an_update_shows_until_it_ends_then_why_it_failed() {
    let mut tools = tools(json!([
        { "id": "ffmpeg", "version": "n9.1", "installed": 1, "error": "download" },
        { "id": "ytDlp", "version": "2026.12.12", "installed": 1, "error": "busy" }
    ]));
    let error = tools.views()[1].error().unwrap();
    assert!(error.starts_with("yt-dlp is in use"), "{error}");
    assert!(tools.views()[0].error().is_some());

    let mut updating = tools.views()[0].tool.clone();
    updating.updating = true;
    tools.changed(updating);
    assert!(tools.updating());
    let view = tools.views()[0];
    assert_eq!((view.button(), view.error()), ("Updating…", None));
}

#[test]
fn the_page_is_for_the_admins_of_a_server_that_has_it() {
    let refused = |status| Error::from_status(status, Some("/tools"), b"");
    for status in [401, 403, 404] {
        assert!(hidden(&refused(status)), "{status}");
    }
    assert!(!hidden(&refused(500)));
}
