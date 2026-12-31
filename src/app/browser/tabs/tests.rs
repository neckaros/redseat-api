use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::*;
use crate::app::MemoryTokenStore;
use crate::app::account::Remembered;
use crate::cloud::CloudClient;
use crate::error::Error;
use crate::test_support::FakeTransport;
use crate::transport::{Body, Method, Request};

fn tabs(kept: Option<&str>) -> BrowserTabs {
    BrowserTabs::new("home", "photos", kept)
}

/// Each tab's name: the current one in brackets, `*` before those with their page.
fn names(tabs: &BrowserTabs) -> Vec<String> {
    (tabs.view().rows.into_iter())
        .map(|row| {
            let open = if row.open { "*" } else { "" };
            match row.current {
                true => format!("{open}[{}]", row.label),
                false => format!("{open}{}", row.label),
            }
        })
        .collect()
}

fn id(tabs: &BrowserTabs, ix: usize) -> u32 {
    tabs.view().rows[ix].id
}

fn kinds(tabs: &BrowserTabs) -> Vec<TabKind> {
    tabs.view().rows.iter().map(|row| row.kind).collect()
}

fn url(site: &str) -> String {
    format!("https://www.{site}.example/page")
}

#[test]
fn a_closed_tab_gives_its_place_to_the_next() {
    let tabs = tabs(None);
    assert_eq!(tabs.view(), TabsView::default());
    for site in ["a", "b", "c", "d"] {
        tabs.open(Some(&url(site)));
    }
    tabs.close(id(&tabs, 3));
    assert_eq!(names(&tabs), ["*a.example", "*b.example", "*[c.example]"]);
    // One before the shown: it stays.
    tabs.close(id(&tabs, 0));
    assert_eq!(names(&tabs), ["*b.example", "*[c.example]"]);
    // The first of two: the next one.
    tabs.show(id(&tabs, 0));
    tabs.close(id(&tabs, 0));
    assert_eq!(names(&tabs), ["*[c.example]"]);
    assert_eq!(tabs.view().shown, Some(id(&tabs, 0)));
    tabs.close(id(&tabs, 0));
    assert_eq!(tabs.view(), TabsView::default(), "the browser is left");
}

#[test]
fn the_browser_shows_its_last_tab_or_a_new_one() {
    let tabs = tabs(None);
    tabs.enter(Some("https://home.example/"));
    assert_eq!(names(&tabs), ["*[home.example]"]);
    tabs.open(None);
    assert_eq!(names(&tabs), ["*home.example", "*[google.com]"]);
    tabs.show(id(&tabs, 0));
    tabs.hide();
    assert_eq!(tabs.view().shown, None);
    tabs.enter(Some("https://home.example/"));
    assert_eq!(names(&tabs), ["*[home.example]", "*google.com"]);
    assert_eq!(tabs.view().shown, Some(id(&tabs, 0)));
}

#[test]
fn a_temporary_tab_goes_unless_it_is_kept() {
    let tabs = tabs(None);
    tabs.open(Some(&url("a")));
    tabs.open(Some(&url("b")));
    tabs.show(id(&tabs, 0));
    tabs.hide();
    tabs.visit(&url("person"));
    tabs.visit(&url("post"));
    let visited = ["*a.example", "*b.example", "*[post.example]"];
    assert_eq!(names(&tabs), visited);
    // Closed, what was there before the browser shows again.
    tabs.close(id(&tabs, 2));
    assert_eq!(names(&tabs), ["*[a.example]", "*b.example"]);
    assert_eq!(tabs.view().shown, None);

    // Left, it closes.
    tabs.visit(&url("post"));
    tabs.hide();
    assert_eq!(names(&tabs), ["*[a.example]", "*b.example"]);

    tabs.visit(&url("post"));
    tabs.keep(id(&tabs, 2));
    tabs.hide();
    assert_eq!(kinds(&tabs), [TabKind::Kept; 3]);
}

#[test]
fn a_link_opens_its_tab_before_or_behind_the_page() {
    let tabs = tabs(None);
    tabs.open(Some(&url("a")));
    let from = id(&tabs, 0);
    let link = |site: &str, front| TabLink {
        url: url(site),
        front,
    };
    tabs.open_link(from, &link("b", false));
    assert_eq!(names(&tabs), ["*[a.example]", "*b.example"]);
    tabs.open_link(from, &link("c", true));
    assert_eq!(names(&tabs), ["*a.example", "*b.example", "*[c.example]"]);
    // Of a page out of sight: it stays behind.
    tabs.open_link(from, &link("d", true));
    assert_eq!(tabs.view().shown, Some(id(&tabs, 2)));
}

#[test]
fn the_tabs_are_there_the_next_time_and_load_once_shown() {
    let first = tabs(None);
    first.open(Some(&url("a")));
    first.open(Some(&url("b")));
    first.told(id(&first, 0), "https://a.example/there", "A page");
    // An error's page is no place to come back to, and gives no name.
    first.told(id(&first, 1), "about:blank", "Not found");
    first.visit(&url("post"));
    let kept: Value = serde_json::from_str(&first.kept()).unwrap();
    assert_eq!(
        kept,
        json!({"tabs": [
            {"url": "https://a.example/there", "title": "A page"},
            {"url": url("b")},
        ], "current": 1})
    );

    let second = tabs(Some(&first.kept()));
    assert_eq!(names(&second), ["A page", "[b.example]"]);
    second.show(id(&second, 0));
    // Its page isn't there yet, then has no title yet.
    second.told(id(&second, 0), "", "");
    second.told(id(&second, 0), "https://a.example/there", "");
    assert_eq!(names(&second), ["*[A page]", "b.example"]);
    second.told(id(&second, 0), "https://a.example/other", "");
    assert_eq!(names(&second), ["*[a.example]", "b.example"]);

    second.unload(id(&second, 0));
    assert_eq!(names(&second), ["*[a.example]", "b.example"], "on screen");
    second.close_pages();
    assert_eq!(names(&second), ["[a.example]", "b.example"]);
    second.enter(None);
    assert_eq!(names(&second), ["*[a.example]", "b.example"]);
    assert_eq!(second.view().rows[0].url, "https://a.example/other");
}

#[test]
fn what_is_not_a_kept_web_page_does_not_come_back() {
    assert_eq!(tabs(Some("no tabs")).view(), TabsView::default());
    let kept = json!({"tabs": [
        {"url": "javascript:alert(1)"}, {"url": "HTTPS://a.example"}, {"url": url("b")},
    ], "current": 2});
    let tabs = tabs(Some(&kept.to_string()));
    assert_eq!(names(&tabs), ["a.example", "[b.example]"]);
}

/// An account whose pinned tabs are the list given back; it keeps none (404) while one of
/// them says `{"fails": true}`.
async fn account(pins: &[Value]) -> (Account, Arc<Mutex<Vec<Value>>>) {
    let kept = Arc::new(Mutex::new(pins.to_vec()));
    let stored = Arc::clone(&kept);
    let fake = FakeTransport::new(move |request: &Request| {
        let mut kept = stored.lock().unwrap();
        let path = request.path.as_str();
        if path.starts_with("/api/pinned-tabs") && kept.iter().any(|tab| tab["fails"] == true) {
            return Err(Error::from_status(404, Some(path), b""));
        }
        match (path, &request.method) {
            ("/api/auth/get-session", _) => Ok(FakeTransport::json(json!({
                "session": {"expiresAt": "2027-01-01T00:00:00.000Z"}, "user": {"id": "ada"},
            }))),
            ("/api/servers", _) => Ok(FakeTransport::json(json!([]))),
            ("/api/pinned-tabs", Method::Get) => Ok(FakeTransport::json(json!({"tabs": *kept}))),
            ("/api/pinned-tabs", Method::Post) => {
                let Some(Body::Json(sent)) = &request.body else {
                    panic!("no tab");
                };
                let mut tab = sent.clone();
                let had = kept.iter().position(|tab| tab["url"] == sent["url"]);
                match had {
                    Some(ix) => {
                        tab["id"] = kept[ix]["id"].clone();
                        kept[ix] = tab.clone();
                    }
                    None => {
                        tab["id"] = format!("t{}", kept.len() + 1).into();
                        kept.push(tab.clone());
                    }
                }
                Ok(FakeTransport::json(json!({"id": tab["id"]})))
            }
            (path, Method::Delete) => {
                let id = path.trim_start_matches("/api/pinned-tabs/");
                kept.retain(|tab| tab["id"] != id);
                Ok(FakeTransport::bytes(Vec::new()))
            }
            other => panic!("unexpected {other:?}"),
        }
    });
    let account = Account::new(
        CloudClient::new(fake),
        Arc::new(MemoryTokenStore::with_token("saved")),
        Remembered::default(),
        |_| {},
    );
    account.restore().await;
    (account, kept)
}

fn pin(id: &str, site: &str, library: &str) -> Value {
    json!({"id": id, "server": "home", "library": library, "url": url(site), "title": ""})
}

#[tokio::test]
async fn the_pinned_tabs_are_those_of_the_account() {
    let pins = [
        pin("p1", "one", "photos"),
        pin("p2", "two", "books"),
        pin("p3", "three", "photos"),
        json!({"id": "p4", "server": "home", "library": "photos", "url": "javascript:alert(1)"}),
    ];
    let (account, cloud) = account(&pins).await;
    let tabs = tabs(None);
    tabs.open(Some(&url("a")));
    tabs.open(Some(&url("b")));
    tabs.read_pins(&account).await.unwrap();
    let read = ["one.example", "three.example", "*a.example", "*[b.example]"];
    assert_eq!(names(&tabs), read);

    // Pinned where its page is: the last of them.
    let b = id(&tabs, 3);
    tabs.toggle_pin(&account, b).await.unwrap();
    let pinned = ["one.example", "three.example", "*[b.example]", "*a.example"];
    assert_eq!(names(&tabs), pinned);
    assert_eq!(cloud.lock().unwrap()[4]["library"], "photos");
    // Wherever its page goes, it is named the same and opens there again.
    tabs.told(b, "https://b.example/other", "Other");
    assert_eq!(tabs.view().rows[2].label, "b.example");
    assert_eq!(tabs.view().rows[2].url, "https://b.example/other");
    let next = BrowserTabs::new("home", "photos", Some(&tabs.kept()));
    assert_eq!(next.view().rows[2].url, url("b"));
    assert_eq!(names(&next)[2], "[b.example]");

    // Closed, only its page is; a tab in use shows.
    tabs.close(b);
    tabs.told(b, "https://b.example/other", "Its page, a last time");
    let closed = ["one.example", "three.example", "b.example", "*[a.example]"];
    assert_eq!(names(&tabs), closed);
    assert_eq!(tabs.view().rows[2].url, url("b"));
    assert!(!tabs.view().rows[2].used);

    // Its address pinned once more: that one shows, and this one closes.
    let a = id(&tabs, 3);
    tabs.told(a, &url("one"), "");
    tabs.toggle_pin(&account, a).await.unwrap();
    let shown = ["*[one.example]", "three.example", "b.example"];
    assert_eq!(names(&tabs), shown);

    // Unpinned: the first of the others. One not in use goes.
    tabs.toggle_pin(&account, id(&tabs, 0)).await.unwrap();
    tabs.toggle_pin(&account, id(&tabs, 0)).await.unwrap();
    assert_eq!(names(&tabs), ["b.example", "*[one.example]"]);
    assert_eq!(kinds(&tabs), [TabKind::Pinned, TabKind::Kept]);

    // None in use left: the browser is left, and the pinned ones stay.
    tabs.close_unpinned();
    assert_eq!(names(&tabs), ["[b.example]"]);
    assert_eq!(tabs.view().shown, None);
}

#[tokio::test]
async fn an_address_already_pinned_shows_only_in_place_of_the_tab_shown() {
    let (account, _) = account(&[pin("p1", "one", "photos")]).await;
    let tabs = tabs(None);
    tabs.open(Some(&url("one")));
    tabs.open(Some(&url("a")));
    tabs.open(Some(&url("one")));
    tabs.read_pins(&account).await.unwrap();
    tabs.show(id(&tabs, 2));
    // One behind.
    tabs.toggle_pin(&account, id(&tabs, 1)).await.unwrap();
    assert_eq!(
        names(&tabs),
        ["one.example", "*[a.example]", "*one.example"]
    );
    // The last one shown of a browser left.
    tabs.show(id(&tabs, 2));
    tabs.hide();
    tabs.toggle_pin(&account, id(&tabs, 2)).await.unwrap();
    assert_eq!(names(&tabs), ["[one.example]", "*a.example"]);
    assert_eq!(tabs.view().shown, None);
}

#[tokio::test]
async fn a_tab_unpinned_elsewhere_goes_unless_it_is_in_use() {
    let pins = [pin("p1", "one", "photos"), pin("p2", "two", "photos")];
    let (account, cloud) = account(&pins).await;
    let tabs = tabs(None);
    tabs.read_pins(&account).await.unwrap();
    tabs.enter(None);
    assert_eq!(names(&tabs), ["*[one.example]", "two.example"]);
    cloud.lock().unwrap().clear();
    tabs.read_pins(&account).await.unwrap();
    assert_eq!(names(&tabs), ["*[one.example]"]);
    assert_eq!(kinds(&tabs), [TabKind::Kept]);
}

#[tokio::test]
async fn a_pinned_tab_is_named_by_the_user() {
    let pins = [pin("p1", "one", "photos"), pin("p2", "two", "photos")];
    let (account, cloud) = account(&pins).await;
    let tabs = tabs(None);
    tabs.read_pins(&account).await.unwrap();
    let one = id(&tabs, 0);
    for name in ["", "  ", " Mine "] {
        tabs.rename(&account, one, name).await.unwrap();
    }
    assert_eq!(names(&tabs), ["[Mine]", "two.example"]);
    assert_eq!(cloud.lock().unwrap()[0]["title"], "Mine");
}

#[tokio::test]
async fn a_change_the_account_refuses_changes_nothing() {
    let (account, _) = account(&[json!({"fails": true})]).await;
    let tabs = tabs(None);
    tabs.open(Some(&url("a")));
    let a = id(&tabs, 0);
    // Again: the first one is over.
    for _ in 0..2 {
        assert_eq!(
            tabs.toggle_pin(&account, a).await.unwrap_err(),
            "Couldn’t pin the tab: The Redseat cloud doesn’t keep tabs yet."
        );
    }
    assert!(tabs.read_pins(&account).await.is_err());
    assert_eq!(kinds(&tabs), [TabKind::Kept]);
}

#[tokio::test]
async fn one_change_at_a_time_is_told_to_the_account() {
    let (account, cloud) = account(&[]).await;
    let tabs = tabs(None);
    tabs.open(Some(&url("a")));
    let a = id(&tabs, 0);
    tabs.state().start_pinning();
    tabs.toggle_pin(&account, a).await.unwrap();
    assert!(cloud.lock().unwrap().is_empty());
    drop(Pinning(&tabs));
    tabs.toggle_pin(&account, a).await.unwrap();
    assert_eq!(kinds(&tabs), [TabKind::Pinned]);
}
