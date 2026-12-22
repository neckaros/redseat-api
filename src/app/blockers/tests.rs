use serde_json::json;

use super::*;
use crate::types::blocker::BlockerWithAction;
use rs_plugin_common_interfaces::PluginSignIn;

fn verify(id: &str, opened: i64, domain: &str) -> Blocker {
    Blocker {
        id: id.into(),
        need: BlockerNeed::Verify {
            domain: domain.into(),
            url: format!("https://www.{domain}/check"),
        },
        opened,
        waiting: vec![],
    }
}

fn sign_in(id: &str, opened: i64, plugin: &str) -> Blocker {
    Blocker {
        id: id.into(),
        need: BlockerNeed::SignIn {
            plugin: plugin.into(),
            credential: Some("c1".into()),
            reason: Some("Session expired".into()),
        },
        opened,
        waiting: vec![],
    }
}

fn work(kind: BlockedWorkKind) -> BlockedWork {
    BlockedWork {
        kind,
        library: Some("lib".into()),
        name: None,
    }
}

fn plugin(id: &str, name: &str) -> Plugin {
    serde_json::from_value(json!({
        "id": id, "name": name, "description": "", "path": format!("{id}.wasm"),
        "repo": null, "repov": null, "capabilities": [], "settings": {}, "libraries": [],
        "installed": true, "publisher": null, "version": 1
    }))
    .unwrap()
}

fn cookie(name: &str, domain: &str) -> BrowserCookie {
    BrowserCookie {
        name: name.into(),
        value: "v".into(),
        domain: domain.into(),
        path: String::new(),
        secure: true,
        expires: Some(1_900_000_000),
    }
}

#[test]
fn domains_read_as_the_server_reads_them() {
    assert_eq!(
        normalize_domain(" .A.Example ").as_deref(),
        Some("a.example")
    );
    for refused in [
        "",
        "localhost",
        "com",
        "10.0.0.1",
        "a.example:8080",
        "https://a.example",
        "a..example",
        "a example.com",
    ] {
        assert_eq!(normalize_domain(refused), None, "{refused}");
    }
    assert_eq!(
        check_domain("https://WWW.A.Example./p?x").as_deref(),
        Some("a.example")
    );
    assert_eq!(
        check_domain("http://sub.a.example:8080/").as_deref(),
        Some("sub.a.example")
    );
    assert_eq!(check_domain("https://user@a.example/"), None);
    assert_eq!(check_domain("ftp://a.example/"), None);
    // `https://www.com/` is no check of `com`.
    assert_eq!(check_domain("https://www.com/"), None);
    assert!(covers("a.example", "a.example"));
    assert!(covers("a.example", "x.a.example"));
    assert!(!covers("a.example", "xa.example"));
}

#[test]
fn the_list_is_kept_current_by_the_events_oldest_first() {
    let mut list = BlockerList::new(vec![
        verify("b", 20, "b.example"),
        verify("a", 10, "a.example"),
    ]);
    let ids = |list: &BlockerList| -> Vec<String> {
        list.blockers().iter().map(|b| b.id.clone()).collect()
    };
    assert_eq!(ids(&list), ["a", "b"]);
    let change = |action, blocker| BlockerWithAction { action, blocker };
    let mut joined = verify("b", 20, "b.example");
    joined.waiting = vec![work(BlockedWorkKind::Download)];
    list.apply(BlockersMessage {
        blockers: vec![
            change(ElementAction::Added, sign_in("c", 5, "p1")),
            change(ElementAction::Updated, joined),
            change(ElementAction::Deleted, verify("a", 10, "a.example")),
        ],
    });
    assert_eq!(ids(&list), ["c", "b"]);
    assert_eq!(list.get("b").unwrap().waiting.len(), 1);
    // A deletion of one not known, an update of one not known: in, as it is.
    list.apply(BlockersMessage {
        blockers: vec![
            change(ElementAction::Deleted, verify("z", 1, "z.example")),
            change(ElementAction::Updated, verify("d", 30, "d.example")),
        ],
    });
    assert_eq!(ids(&list), ["c", "b", "d"]);
    list.remove("c");
    assert_eq!(list.len(), 2);
}

#[test]
fn says_what_to_do_and_what_waits() {
    let plugins = [plugin("p1", "Some plugin"), plugin("p2", "  ")];
    assert_eq!(
        to_do(&verify("a", 1, "a.example").need, &plugins),
        "Pass the check on a.example"
    );
    assert_eq!(
        to_do(&sign_in("b", 1, "p1").need, &plugins),
        "Sign in for Some plugin"
    );
    // A plugin not listed, or without a name: its id.
    assert_eq!(
        to_do(&sign_in("c", 1, "p9").need, &plugins),
        "Sign in for p9"
    );
    assert_eq!(
        to_do(&sign_in("d", 1, "p2").need, &plugins),
        "Sign in for p2"
    );

    use BlockedWorkKind::*;
    assert_eq!(waiting_text(&[]), None);
    assert_eq!(
        waiting_text(&[work(Download)]).as_deref(),
        Some("1 download waits")
    );
    assert_eq!(
        waiting_text(&[
            work(QueueImport),
            work(Download),
            work(Download),
            work(Download)
        ])
        .as_deref(),
        Some("3 downloads and 1 import wait")
    );
    assert_eq!(
        waiting_text(&[
            work(PersonSearch),
            work(FollowCheck),
            work(AutoImport),
            work(AutoImport),
            work(Download)
        ])
        .as_deref(),
        Some("1 download, 2 auto imports, 1 follow check and 1 search wait")
    );
    assert_eq!(badge(0), None);
    assert_eq!(badge(3).as_deref(), Some("3"));
    assert_eq!(badge(120).as_deref(), Some("99+"));
}

#[test]
fn a_row_says_how_to_solve_it() {
    let plugins = [plugin("p1", "Some plugin")];
    let mut check = verify("a", 1, "a.example");
    check.waiting = vec![work(BlockedWorkKind::QueueImport)];
    let row = BlockerRow::new(&check, &plugins, &PluginSite::default());
    assert_eq!(row.title, "Pass the check on a.example");
    assert_eq!(row.waiting.as_deref(), Some("1 import waits"));
    assert_eq!(
        row.solve,
        Solve::Verify(SiteCheck {
            url: "https://www.a.example/check".into(),
            domain: "a.example".into()
        })
    );

    // A plugin without a site to sign in on: its credential.
    let blocker = sign_in("b", 2, "p1");
    let row = BlockerRow::new(&blocker, &plugins, &PluginSite::default());
    assert_eq!(row.reason.as_deref(), Some("Session expired"));
    assert_eq!(
        row.solve,
        Solve::Credential {
            plugin: "p1".into(),
            credential: Some("c1".into()),
            site: false,
        }
    );
    assert_eq!(row.solve.label(), "Open Plugins");
    // A gallery-dl site's: its Sites page.
    let mut on_sites = plugins.clone();
    on_sites[0].path = format!("{}some-site", crate::app::sites::PLUGIN_PREFIX);
    let solve = BlockerRow::new(&blocker, &on_sites, &PluginSite::default()).solve;
    assert!(matches!(solve, Solve::Credential { site: true, .. }));
    assert_eq!(solve.label(), "Open Sites");
    let verify = Solve::Verify(SiteCheck::new("a.example", "https://a.example/check"));
    assert_eq!(verify.label(), "Verify…");
    assert_eq!(
        signed_in_on_site("Some plugin"),
        "Signed in to Some plugin. Its waiting work runs again."
    );
    // Domains only for check sessions (`None`): still its credential.
    let checks_only = PluginSite {
        domains: vec!["a.example".into()],
        sign_in: PluginSignIn::None,
    };
    assert!(matches!(
        BlockerRow::new(&blocker, &plugins, &checks_only).solve,
        Solve::Credential { .. }
    ));
    assert_eq!(checks_only.sign_in_button(), SignInButton::Hidden);
    // A site that signs it in: there, through its sessions.
    let site = PluginSite {
        domains: vec![
            ".A.example".into(),
            "a.example".into(),
            "b.example".into(),
            "bad".into(),
        ],
        sign_in: PluginSignIn::Required,
    };
    assert_eq!(site.sign_in_button(), SignInButton::Shown);
    let Solve::SignInOnSite(flow) = BlockerRow::new(&blocker, &plugins, &site).solve else {
        panic!("on the site");
    };
    assert_eq!(flow.url, "https://a.example/");
    assert_eq!(flow.domains, ["a.example", "b.example"]);
    assert_eq!(flow.title(), "Sign in for Some plugin");
    let optional = PluginSite {
        sign_in: PluginSignIn::Optional,
        ..site.clone()
    };
    assert_eq!(optional.sign_in_button(), SignInButton::Offered);
    assert_eq!(
        PluginSite {
            domains: vec![],
            ..site
        }
        .sign_in_button(),
        SignInButton::Hidden
    );

    // As a server reports its plugins: their domains and how much they sign in.
    let read: Plugin = serde_json::from_value(json!({
        "id": "p3", "name": "Site plugin", "description": "", "path": "p3.wasm",
        "repo": null, "repov": null, "capabilities": [], "settings": {}, "libraries": [],
        "installed": true, "publisher": null, "version": 1,
        "domains": ["a.example"], "signIn": "optional"
    }))
    .unwrap();
    assert_eq!(
        PluginSite::of(&read),
        PluginSite {
            domains: vec!["a.example".into()],
            sign_in: PluginSignIn::Optional
        }
    );
    assert_eq!(PluginSite::of(&plugins[0]), PluginSite::default());

    // The list's rows, the site given by plugin id.
    let list = BlockerList::new(vec![check, blocker]);
    let rows = list.rows(&plugins, |_| PluginSite::default());
    assert_eq!(rows.len(), 2);
    assert!(matches!(rows[1].solve, Solve::Credential { .. }));
}

#[test]
fn a_session_keeps_the_cookies_the_server_stores() {
    let cookies = [
        cookie("check", ".A.example"),
        cookie("sub", "www.a.example"),
        cookie("bare", ""),
        // Another site's, a parent's, unsendable ones: left out.
        cookie("other", "other.example"),
        cookie("parent", "example"),
        cookie("bad name", "a.example"),
        cookie("", "a.example"),
        BrowserCookie {
            value: "a;b".into(),
            ..cookie("semicolon", "a.example")
        },
        BrowserCookie {
            path: "relative".into(),
            ..cookie("path", "a.example")
        },
        // Not ASCII: no header carries it.
        cookie("café", "a.example"),
        BrowserCookie {
            value: "München".into(),
            ..cookie("city", "a.example")
        },
    ];
    let check = SiteCheck::of_url("https://www.a.example/check").unwrap();
    let session = check
        .session(&cookies, " \"Mozilla/5.0 (Linux; wv) Test\" ")
        .unwrap();
    assert_eq!(session.domain, "a.example");
    // Exactly the browser's: a check's cookies work with that one only.
    assert_eq!(session.user_agent, "Mozilla/5.0 (Linux; wv) Test");
    assert_eq!(session.stored, 0);
    let kept: Vec<(&str, &str, &str)> = (session.cookies.iter())
        .map(|c| (c.name.as_str(), c.domain.as_str(), c.path.as_str()))
        .collect();
    assert_eq!(
        kept,
        [
            ("check", ".a.example", "/"),
            ("sub", "www.a.example", "/"),
            ("bare", ".a.example", "/"),
        ]
    );
    assert_eq!(session.cookies[0].expiration, Some(1_900_000_000.0));
    assert!(session.cookies[0].secure);
    // As the server reads it.
    let value = serde_json::to_value(&session).unwrap();
    assert_eq!(value["userAgent"], "Mozilla/5.0 (Linux; wv) Test");
    assert_eq!(value["cookies"][0]["domain"], ".a.example");

    assert_eq!(
        check.session(&[cookie("other", "other.example")], "UA"),
        Err(NO_SESSION_COOKIES)
    );
    assert_eq!(check.session(&cookies, "  "), Err(NO_USER_AGENT));
    assert_eq!(check.session(&cookies, "Mozilla/5.0 é"), Err(NO_USER_AGENT));
    assert_eq!(
        check.session(&cookies, "Mozilla/5.0\tTest"),
        Err(NO_USER_AGENT)
    );

    // A sign-in on a site: a session per domain the browser has cookies of.
    let flow = SiteSignInFlow {
        plugin: "p1".into(),
        name: "Some plugin".into(),
        url: "https://a.example/".into(),
        domains: vec!["a.example".into(), "b.example".into(), "c.example".into()],
    };
    let sessions = flow
        .sessions(&[cookie("s", ".a.example"), cookie("t", "c.example")], "UA")
        .unwrap();
    let domains: Vec<&str> = sessions.iter().map(|s| s.domain.as_str()).collect();
    assert_eq!(domains, ["a.example", "c.example"]);
    assert_eq!(flow.sessions(&[], "UA"), Err(NO_SESSION_COOKIES));
    assert_eq!(flow.sessions(&cookies, ""), Err(NO_USER_AGENT));
}

#[test]
fn says_why_an_action_failed() {
    let refused = Error::from_status(403, Some("/sessions"), b"{}");
    assert!(hidden(&refused));
    assert_eq!(
        failure("save the check", &refused),
        "Couldn’t save the check: only the server's admins can do this."
    );
    assert!(!hidden(&Error::from_status(500, None, b"{}")));
    // A 404: a blocker closed already, a server without sessions.
    let missing = Error::from_status(404, Some("/blockers/b1"), b"{}");
    assert_eq!(
        failure("dismiss it", &missing),
        "Couldn’t dismiss it: it is done already."
    );
    assert_eq!(
        session_failure("save the check", &missing),
        format!("Couldn’t save the check: {NO_SESSIONS}")
    );
}

#[cfg(feature = "sqlite")]
mod live {
    use std::sync::Arc;

    use serde_json::{Value, json};

    use super::{Blockers, PluginSite, SignInButton, SiteCheck, Solve, cookie};
    use crate::Error;
    use crate::app::ServerCopy;
    use crate::mirror::tests::{FakeServer, TempDir, sample_library, server_api, until};
    use crate::mirror::{ConnectionState, MirrorEvent, MirrorOptions};
    use crate::transport::{Body, Method, Request, Response};

    fn ok(value: Value) -> Option<crate::Result<Response>> {
        Some(Ok(crate::test_support::FakeTransport::json(value)))
    }

    fn blocker(id: &str, opened: i64) -> Value {
        json!({"id": id, "need": {"type": "signIn", "plugin": "p1"}, "opened": opened,
            "waiting": [{"kind": "download", "library": "lib"}]})
    }

    async fn opened(dir: &TempDir) -> ServerCopy {
        ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
            .await
            .unwrap()
    }

    /// Connects, and waits until the copy told so: the blockers opened after it read
    /// once. Opened between the copy having its `api` and that event, they would read
    /// again at the event, at any moment of the test.
    async fn connect(copy: &ServerCopy, fake: &Arc<FakeServer>) {
        let mut events = copy.mirror().subscribe();
        let server = Arc::clone(fake);
        copy.connect(async move { Ok::<_, Error>(server_api(server)) });
        let connected = async {
            while !matches!(
                events.recv().await,
                Ok(MirrorEvent::Connection(ConnectionState::Connected))
            ) {}
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), connected)
            .await
            .expect("timed out: connected");
    }

    async fn connected(fake: &Arc<FakeServer>, dir: &TempDir) -> ServerCopy {
        let copy = opened(dir).await;
        connect(&copy, fake).await;
        copy
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn opened_before_the_connection_they_are_read_once_connected() {
        let dir = TempDir::new();
        let fake = FakeServer::new(vec![sample_library("lib")]);
        *fake.plugins.lock().unwrap() =
            Some(Arc::new(|request: &Request| match request.path.as_str() {
                "/blockers" => ok(json!([blocker("b1", 10)])),
                "/plugins" => ok(json!([])),
                _ => None,
            }));
        let copy = opened(&dir).await;
        let blockers = Blockers::open(copy.clone(), || {});
        assert!(!blockers.loaded());

        connect(&copy, &fake).await;
        until("read", async || blockers.count() == 1).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn follows_the_server_s_blockers() {
        let dir = TempDir::new();
        let fake = FakeServer::new(vec![sample_library("lib")]);
        *fake.plugins.lock().unwrap() = Some(Arc::new(|request: &Request| {
            match (request.method, request.path.as_str()) {
                (Method::Get, "/blockers") => ok(json!([blocker("b1", 10)])),
                (Method::Get, "/plugins") => ok(json!([{
                    "id": "p1", "name": "Some plugin", "description": "", "path": "p1.wasm",
                    "repo": null, "repov": null, "capabilities": [], "settings": {},
                    "libraries": [], "installed": true, "publisher": null, "version": 1,
                    "domains": ["a.example"], "signIn": "required"}])),
                (Method::Delete, "/blockers/b2") => ok(blocker("b2", 5)),
                (Method::Put, "/sessions") => match &request.body {
                    Some(Body::Json(sent)) => ok(sent.clone()),
                    _ => None,
                },
                _ => None,
            }
        }));
        let copy = connected(&fake, &dir).await;
        let blockers = Blockers::open(copy.clone(), || {});
        until("read", async || blockers.loaded()).await;
        until("read", async || blockers.count() == 1).await;
        let rows = blockers.rows();
        assert_eq!(rows[0].title, "Sign in for Some plugin");
        assert_eq!(rows[0].waiting.as_deref(), Some("1 download waits"));
        // The plugin signs in on its site, as the server reports it: no `rows_with`.
        let Solve::SignInOnSite(flow) = &rows[0].solve else {
            panic!("on its site: {:?}", rows[0].solve);
        };
        assert_eq!(flow.url, "https://a.example/");
        assert_eq!(flow.domains, ["a.example"]);
        assert_eq!(
            PluginSite::of(&blockers.plugins()[0]).sign_in_button(),
            SignInButton::Shown
        );
        assert!(!blockers.hidden());

        fake.send_event(
            "blockers",
            "blockers",
            json!({"blockers": [{"action": "added", "blocker": blocker("b2", 5)}]}),
        );
        until("added", async || blockers.count() == 2).await;
        assert_eq!(blockers.blockers()[0].id, "b2");
        assert_eq!(blockers.badge().as_deref(), Some("2"));

        // A session stored: as the server stored it.
        let session = SiteCheck::of_url("https://a.example/")
            .unwrap()
            .session(&[cookie("c", ".a.example")], "UA")
            .unwrap();
        let stored = blockers.store_session(&session).await.unwrap();
        assert_eq!(stored.domain, "a.example");

        // Dismissed: out at once.
        let closed = blockers.dismiss("b2").await.unwrap();
        assert_eq!(closed.id, "b2");
        assert_eq!(blockers.count(), 1);

        fake.send_event(
            "blockers",
            "blockers",
            json!({"blockers": [{"action": "deleted", "blocker": blocker("b1", 10)}]}),
        );
        until("solved", async || blockers.count() == 0).await;
        assert_eq!(blockers.badge(), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_user_who_isn_t_an_admin_sees_nothing() {
        let dir = TempDir::new();
        let fake = FakeServer::new(vec![sample_library("lib")]);
        *fake.plugins.lock().unwrap() = Some(Arc::new(|request: &Request| {
            // The transports map a status to its error.
            (request.path == "/blockers").then(|| {
                Err(Error::from_status(
                    403,
                    Some("/blockers"),
                    br#"{"message":"admins only"}"#,
                ))
            })
        }));
        let copy = connected(&fake, &dir).await;
        let blockers = Blockers::open(copy, || {});
        until("read", async || blockers.loaded()).await;
        assert!(blockers.hidden());
        assert_eq!(blockers.count(), 0);
        assert_eq!(blockers.error(), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn not_signed_in_isn_t_a_refusal() {
        let dir = TempDir::new();
        let fake = FakeServer::new(vec![sample_library("lib")]);
        *fake.plugins.lock().unwrap() = Some(Arc::new(|request: &Request| {
            (request.path == "/blockers")
                .then(|| Err(Error::from_status(401, Some("/blockers"), b"{}")))
        }));
        let copy = connected(&fake, &dir).await;
        let blockers = Blockers::open(copy, || {});
        until("read", async || blockers.error().is_some()).await;
        // Read again on reconnecting.
        assert!(!blockers.hidden());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_sign_in_of_a_plugin_installed_since_reads_the_plugins_again() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = TempDir::new();
        let fake = FakeServer::new(vec![sample_library("lib")]);
        let installed = Arc::new(AtomicBool::new(false));
        let is_installed = Arc::clone(&installed);
        *fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &Request| {
            match request.path.as_str() {
                "/blockers" => ok(json!([])),
                "/plugins" if is_installed.load(Ordering::SeqCst) => ok(json!([{
                    "id": "p1", "name": "Some plugin", "description": "", "path": "p1.wasm",
                    "repo": null, "repov": null, "capabilities": [], "settings": {},
                    "libraries": [], "installed": true, "publisher": null, "version": 1,
                    "domains": ["a.example"], "signIn": "required"}])),
                "/plugins" => ok(json!([])),
                _ => None,
            }
        }));
        let copy = connected(&fake, &dir).await;
        let blockers = Blockers::open(copy, || {});
        until("read", async || blockers.loaded()).await;

        installed.store(true, Ordering::SeqCst);
        fake.send_event(
            "blockers",
            "blockers",
            json!({"blockers": [{"action": "added", "blocker": blocker("b1", 10)}]}),
        );
        until("its plugin read", async || blockers.plugins().len() == 1).await;
        let rows = blockers.rows();
        assert_eq!(rows[0].title, "Sign in for Some plugin");
        assert!(matches!(rows[0].solve, Solve::SignInOnSite(_)));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refresh_that_reads_the_list_shows_it_again() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = TempDir::new();
        let fake = FakeServer::new(vec![sample_library("lib")]);
        let admin = Arc::new(AtomicBool::new(false));
        let is_admin = Arc::clone(&admin);
        *fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &Request| {
            match (request.path.as_str(), is_admin.load(Ordering::SeqCst)) {
                ("/blockers", false) => Some(Err(Error::from_status(
                    403,
                    Some("/blockers"),
                    br#"{"message":"admins only"}"#,
                ))),
                ("/blockers", true) => ok(json!([blocker("b1", 10)])),
                ("/plugins", _) => ok(json!([])),
                _ => None,
            }
        }));
        let copy = connected(&fake, &dir).await;
        let blockers = Blockers::open(copy, || {});
        until("read", async || blockers.loaded()).await;
        assert!(blockers.hidden());

        // Made an admin: read again, the list shows.
        admin.store(true, Ordering::SeqCst);
        blockers.refresh().await;
        assert!(!blockers.hidden());
        assert_eq!(blockers.count(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_event_met_while_a_refresh_reads_is_kept() {
        use std::sync::OnceLock;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};
        let dir = TempDir::new();
        let fake = FakeServer::new(vec![sample_library("lib")]);
        let reads = Arc::new(AtomicUsize::new(0));
        let live: Arc<OnceLock<Blockers>> = Arc::new(OnceLock::new());
        let (handler_reads, handler_live) = (Arc::clone(&reads), Arc::clone(&live));
        let weak_fake = Arc::downgrade(&fake);
        *fake.plugins.lock().unwrap() = Some(Arc::new(move |request: &Request| {
            match request.path.as_str() {
                "/blockers" => ok(json!([blocker("b1", 10)])),
                "/plugins" => {
                    // The refresh's read: b1 is solved after its list was read, before
                    // it ends; the event is applied meanwhile.
                    if handler_reads.fetch_add(1, Ordering::SeqCst) == 1
                        && let (Some(fake), Some(blockers)) =
                            (weak_fake.upgrade(), handler_live.get())
                    {
                        fake.send_event(
                            "blockers",
                            "blockers",
                            json!({"blockers": [{"action": "deleted", "blocker": blocker("b1", 10)}]}),
                        );
                        let deadline = Instant::now() + Duration::from_secs(5);
                        while blockers.count() != 0 && Instant::now() < deadline {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                    ok(json!([]))
                }
                _ => None,
            }
        }));
        let copy = connected(&fake, &dir).await;
        let blockers = Blockers::open(copy, || {});
        assert!(live.set(blockers.clone()).is_ok());
        until("read", async || blockers.count() == 1).await;

        blockers.refresh().await;
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        // Its list had b1; the deletion met meanwhile still wins.
        assert_eq!(blockers.count(), 0);
    }
}
