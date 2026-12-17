use std::sync::Arc;

use rs_plugin_common_interfaces::CredentialType;
use serde_json::json;

use super::*;
use crate::client::ClientOptions;
use crate::cloud::ServerToken;
use crate::test_support::FakeTransport;
use crate::transport::{Body, Method, Request};
use crate::types::gallery_dl::GalleryDlCapability;

fn site(category: &str, name: &str, login: GalleryDlLogin, plugin: Option<&str>) -> GalleryDlSite {
    GalleryDlSite {
        category: category.to_owned(),
        name: name.to_owned(),
        domains: vec![format!("https://www.{category}.example/")],
        capabilities: vec![
            GalleryDlCapability {
                label: "User Profiles".to_owned(),
                example: format!("https://{category}.example/USER"),
            },
            GalleryDlCapability {
                label: "Posts".to_owned(),
                example: format!("https://{category}.example/p/12345"),
            },
            GalleryDlCapability {
                label: "Posts".to_owned(),
                example: format!("https://{category}.example/USER/p/12345"),
            },
        ],
        login,
        credential_help: Some("Sign in, then choose Done.".to_owned()),
        plugin: plugin.map(str::to_owned),
    }
}

fn plugin(id: &str, category: &str, credential: Option<&str>) -> Plugin {
    Plugin {
        id: id.to_owned(),
        name: format!("{category} (gallery-dl)"),
        path: format!("{PLUGIN_PREFIX}{category}"),
        installed: true,
        libraries: vec!["lib".to_owned()],
        credential: credential.map(str::to_owned),
        credential_type: Some(CredentialType::Cookies {
            url: format!("https://{category}.example/login"),
        }),
        ..Default::default()
    }
}

fn credential(id: &str, kind: CredentialType, refused: Option<i64>) -> Credential {
    Credential {
        id: id.to_owned(),
        name: "Social".to_owned(),
        source: "s".to_owned(),
        kind,
        login: None,
        password: Some("old".to_owned()),
        settings: json!({"keep": 1, "userAgent": "Old"}),
        user_ref: None,
        refresh_token: None,
        expires: None,
        refused,
        refused_reason: refused.map(|_| "session ended".to_owned()),
    }
}

fn cookies() -> CredentialType {
    CredentialType::Cookies {
        url: "https://social.example/login".to_owned(),
    }
}

fn sites() -> Sites {
    Sites::new(
        vec![
            site("zeta", "Zeta", GalleryDlLogin::None, None),
            site("social", "Social", GalleryDlLogin::Cookies, Some("p1")),
            site("alpha", "Alpha", GalleryDlLogin::LoginRequired, None),
            site("board", "Board", GalleryDlLogin::Login, Some("p2")),
        ],
        vec![
            plugin("p1", "social", Some("c1")),
            plugin("p2", "board", None),
        ],
        vec![credential("c1", cookies(), None)],
    )
}

fn names(rows: &[SiteRow]) -> Vec<&str> {
    rows.iter().map(|row| row.name.as_str()).collect()
}

#[test]
fn sites_added_come_first_then_by_name() {
    let rows = sites().rows("");
    assert_eq!(names(&rows), ["Board", "Social", "Alpha", "Zeta"]);
    let social = &rows[1];
    assert_eq!(social.hosts, ["social.example"]);
    assert_eq!(social.capabilities, ["User Profiles", "Posts"]);
    assert_eq!(social.summary(), "Sign-in · User Profiles, Posts");
    assert_eq!(social.libraries, ["lib"]);
    assert!(social.signs_in());
    assert!(!rows[2].signs_in(), "not added");
    assert!(!rows[3].signs_in(), "no sign-in");
}

#[test]
fn a_search_finds_a_site_by_its_name_category_or_host() {
    let sites = sites();
    assert_eq!(names(&sites.rows("soc")), ["Social"]);
    assert_eq!(names(&sites.rows(" ZETA ")), ["Zeta"]);
    assert_eq!(names(&sites.rows("board.example")), ["Board"]);
    assert!(sites.rows("nothing").is_empty());
}

#[test]
fn an_added_site_s_account() {
    let mut sites = sites();
    let status = |sites: &Sites, name: &str| {
        let rows = sites.rows(name);
        rows[0].status.clone()
    };
    assert_eq!(status(&sites, "Social"), SignInStatus::SignedIn);
    assert_eq!(status(&sites, "Board"), SignInStatus::SignedOut);
    assert_eq!(status(&sites, "Zeta"), SignInStatus::None);
    assert_eq!(SignInStatus::None.label(), None);

    sites.credential_changed(credential("c1", cookies(), Some(5)));
    let refused = status(&sites, "Social");
    assert_eq!(refused, SignInStatus::Refused(Some("session ended".into())));
    assert_eq!(refused.label(), Some(("Sign in again", Tone::Danger)));
}

#[test]
fn a_site_added_or_removed() {
    let mut sites = sites();
    sites.added(plugin("p3", "alpha", None));
    let rows = sites.rows("Alpha");
    assert_eq!(rows[0].plugin.as_deref(), Some("p3"));
    assert_eq!(rows[0].status, SignInStatus::SignedOut);
    assert_eq!(
        sites.site_of_plugin("p3").map(|s| s.name.as_str()),
        Some("Alpha")
    );

    sites.removed("alpha");
    assert!(!sites.rows("Alpha")[0].added());
    assert!(sites.plugin("alpha").is_none());
}

#[test]
fn signing_in_opens_the_sign_in_page_else_the_site() {
    let sites = sites();
    let social = sites.sign_in("social").expect("added, with cookies");
    assert_eq!(social.url, "https://social.example/login");
    assert_eq!(social.title(), "Sign in to Social");
    assert_eq!(social.help.as_deref(), Some("Sign in, then choose Done."));

    let mut board = plugin("p2", "board", None);
    board.credential_type = Some(CredentialType::Password);
    let logins = Sites::new(
        vec![site("board", "Board", GalleryDlLogin::Login, Some("p2"))],
        vec![board],
        Vec::new(),
    );
    let board = logins.sign_in("board").expect("a login site takes cookies");
    assert_eq!(board.url, "https://www.board.example/");

    assert!(sites.sign_in("alpha").is_none(), "not added");
    assert!(sites.sign_in("zeta").is_none(), "no sign-in");
}

fn cookie(name: &str, domain: &str, expires: Option<i64>) -> BrowserCookie {
    BrowserCookie {
        name: name.to_owned(),
        value: format!("{name}-value"),
        domain: domain.to_owned(),
        path: "/".to_owned(),
        secure: true,
        expires,
    }
}

#[test]
fn the_site_s_cookies_become_cookies_txt() {
    let hosts = vec![
        "social.example".to_owned(),
        "old.social2.example".to_owned(),
    ];
    let text = cookies_txt(
        &[
            cookie("session", ".social.example", Some(2_000_000_000)),
            cookie("csrf", "www.social.example", None),
            cookie("parent", ".social2.example", None),
            cookie("other", ".tracker.example", None),
            cookie("bad", "social.example", None),
            BrowserCookie {
                value: "a\tb".to_owned(),
                ..cookie("tab", "social.example", None)
            },
        ]
        .into_iter()
        .map(|mut c| {
            if c.name == "bad" {
                c.name.clear();
            }
            c
        })
        .collect::<Vec<_>>(),
        &hosts,
    );
    assert_eq!(
        text.as_deref(),
        Some(
            "# Netscape HTTP Cookie File\n\
             .social.example\tTRUE\t/\tTRUE\t2000000000\tsession\tsession-value\n\
             .www.social.example\tTRUE\t/\tTRUE\t0\tcsrf\tcsrf-value\n\
             .social2.example\tTRUE\t/\tTRUE\t0\tparent\tparent-value\n"
        )
    );
    assert_eq!(
        cookies_txt(&[cookie("other", "tracker.example", None)], &hosts),
        None
    );
}

#[test]
fn the_user_agent_as_the_site_saw_it() {
    let android =
        "Mozilla/5.0 (Linux; Android 14; Pixel 8; wv) AppleWebKit/537.36 Chrome/131.0 Mobile";
    assert_eq!(
        user_agent(&serde_json::to_string(android).unwrap()),
        "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 Chrome/131.0 Mobile"
    );
    let desktop = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Edg/131.0";
    assert_eq!(user_agent(&format!(" {desktop} ")), desktop);
}

#[test]
fn a_first_sign_in_makes_a_credential() {
    let sites = sites();
    let board = sites.sign_in("board").expect("added");
    assert!(matches!(
        board.save(&[cookie("other", ".tracker.example", None)], "UA"),
        Err(NO_COOKIES)
    ));
    let save = board
        .save(&[cookie("session", ".board.example", None)], "UA")
        .expect("a cookie of the site");
    assert!(save.create);
    assert_eq!(save.plugin, "p2");
    let credential = &save.credential;
    assert_eq!(credential.name, "Board");
    assert_eq!(credential.source, "plugin:gallery-dl:board");
    assert_eq!(
        credential.kind,
        CredentialType::Cookies {
            url: "https://board.example/login".into()
        }
    );
    assert!(
        credential
            .password
            .as_deref()
            .unwrap()
            .contains("\tsession\t")
    );
    assert_eq!(credential.settings, json!({"userAgent": "UA"}));
}

#[test]
fn signing_in_again_changes_the_plugin_s_cookies_credential() {
    let mut sites = sites();
    sites.credential_changed(credential("c1", cookies(), Some(5)));
    let save = (sites.sign_in("social").expect("added"))
        .save(&[cookie("session", "social.example", None)], "New")
        .expect("a cookie of the site");
    assert!(!save.create);
    assert_eq!(save.credential.id, "c1");
    assert_eq!(save.credential.name, "Social");
    assert_eq!(
        save.credential.settings,
        json!({"keep": 1, "userAgent": "New"})
    );

    // A token can't become cookies: a new credential is made.
    let sites = Sites::new(
        vec![site(
            "social",
            "Social",
            GalleryDlLogin::Cookies,
            Some("p1"),
        )],
        vec![plugin("p1", "social", Some("c1"))],
        vec![credential("c1", CredentialType::Token, None)],
    );
    let save = (sites.sign_in("social").expect("added"))
        .save(&[cookie("session", "social.example", None)], "New")
        .expect("a cookie of the site");
    assert!(save.create);
}

fn server(fake: &Arc<FakeTransport>) -> ServerApi {
    let client = crate::RedseatClient::new(ClientOptions::new(fake.clone()));
    client.set_token(ServerToken {
        token: "t".into(),
        expires: i64::MAX,
    });
    ServerApi::new(client)
}

fn answer(request: &Request) -> serde_json::Value {
    if request.path.starts_with("/plugins/") {
        json!({"id": "p2", "name": "Board (gallery-dl)", "description": "",
            "path": "gallery-dl:board", "capabilities": ["lookup", "request"],
            "settings": {}, "libraries": [], "credential": "new", "installed": true,
            "version": 1})
    } else {
        json!({"id": "new", "name": "Board", "source": "s",
            "type": {"type": "cookies", "url": "u"}, "settings": {}})
    }
}

#[tokio::test]
async fn a_first_sign_in_is_made_then_given_to_the_plugin() {
    let fake = FakeTransport::new(|request| Ok(FakeTransport::json(answer(request))));
    let save = (sites().sign_in("board").expect("added"))
        .save(&[cookie("session", ".board.example", None)], "UA")
        .expect("a cookie of the site");
    let signed_in = save.send(&server(&fake)).await.unwrap();
    assert_eq!(signed_in.credential.id, "new");
    assert_eq!(signed_in.plugin.map(|p| p.id).as_deref(), Some("p2"));

    let requests = fake.requests();
    let calls: Vec<_> = (requests.iter())
        .map(|r| (r.method, r.path.as_str()))
        .collect();
    assert_eq!(
        calls,
        [
            (Method::Post, "/credentials"),
            (Method::Patch, "/plugins/p2")
        ]
    );
    let Some(Body::Json(body)) = &requests[0].body else {
        panic!("a JSON body");
    };
    assert_eq!(
        body["type"],
        json!({"type": "cookies", "url": "https://board.example/login"})
    );
    assert_eq!(body["settings"], json!({"userAgent": "UA"}));
    let Some(Body::Json(body)) = &requests[1].body else {
        panic!("a JSON body");
    };
    assert_eq!(body["credential"], "new");
}

#[tokio::test]
async fn signing_in_again_changes_the_credential_only() {
    let fake = FakeTransport::new(|request| Ok(FakeTransport::json(answer(request))));
    let save = (sites().sign_in("social").expect("added"))
        .save(&[cookie("session", ".social.example", None)], "UA")
        .expect("a cookie of the site");
    let signed_in = save.send(&server(&fake)).await.unwrap();
    assert!(signed_in.plugin.is_none());
    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, Method::Patch);
    assert_eq!(requests[0].path, "/credentials/c1");
}

#[tokio::test]
async fn the_sites_are_listed_and_added() {
    let fake = FakeTransport::new(|request| {
        Ok(FakeTransport::json(match request.method {
            Method::Get => json!([{"category": "bluesky", "name": "Bluesky",
                "login": "cookies", "plugin": "p9"}]),
            _ => answer(request),
        }))
    });
    let server = server(&fake);
    let sites = server.get_gallery_dl_sites().await.unwrap();
    assert_eq!(sites[0].login, GalleryDlLogin::Cookies);
    assert_eq!(sites[0].plugin.as_deref(), Some("p9"));
    server.add_gallery_dl_site("a b").await.unwrap();
    let requests = fake.requests();
    assert_eq!(requests[0].path, "/plugins/gallerydl/sites");
    assert_eq!(requests[1].method, Method::Post);
    assert_eq!(requests[1].path, "/plugins/gallerydl/sites/a%20b");
}

#[test]
fn wording_of_failures() {
    let unavailable = Error::from_status(503, None, b"");
    assert_eq!(failure("read the sites", &unavailable), NOT_READY);
    assert!(!hidden(&unavailable));
    assert!(
        hidden(&Error::from_status(404, None, b"")),
        "an older server"
    );
    assert!(hidden(&Error::from_status(403, None, b"")));
    assert_eq!(
        failure("add the site", &Error::from_status(403, None, b"")),
        "Couldn’t add the site: only the server's admins manage sites."
    );
}

#[test]
fn the_plugins_page_leaves_the_sites_out() {
    let mut other = plugin("p0", "x", None);
    other.path = "plugin_x.wasm".into();
    let list = [plugin("p1", "social", None), other];
    let ids: Vec<_> = plugins::sorted(&list)
        .iter()
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(ids, ["p0"]);
}

#[test]
fn a_library_s_plugins_to_sign_in_again() {
    use crate::types::library::{LibrarySignIn, ServerLibraryForRead};
    let mut library: ServerLibraryForRead = serde_json::from_value(json!({
        "id": "lib", "name": "Photos", "type": "photos"
    }))
    .unwrap();
    assert_eq!(plugins::sign_in_again_notice(&library), None);
    let sign_in = |name: &str| LibrarySignIn {
        plugin: name.to_lowercase(),
        name: name.to_owned(),
        since: 1,
    };
    library.sign_in = vec![sign_in("Social")];
    assert_eq!(
        plugins::sign_in_again_notice(&library).as_deref(),
        Some(
            "“Social” stopped: the site refused its sign-in. An admin of the server has to sign in again."
        )
    );
    library.sign_in = vec![sign_in("A"), sign_in("B"), sign_in("C")];
    assert_eq!(
        plugins::sign_in_again_notice(&library).as_deref(),
        Some(
            "“A”, “B” and “C” stopped: the site refused their sign-in. An admin of the server has to sign in again."
        )
    );
    assert_eq!(plugins::sign_in_again(&library).len(), 3);
}
