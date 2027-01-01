use std::sync::{Arc, Mutex};

use super::*;
use crate::app::MemoryTokenStore;
use crate::client::ServerTokenSource;
use crate::test_support::FakeTransport;
use crate::transport::{Method, Request};

/// What the fake cloud answers.
#[derive(Clone, Copy, PartialEq)]
enum Reply {
    Ok,
    /// 401.
    Refused,
    /// The network is down.
    Offline,
}

struct Cloud {
    session: Reply,
    servers: Reply,
    sign_in: Reply,
    /// The user the cloud signs in.
    user: &'static str,
}

fn failure(reply: Reply, path: &str) -> crate::error::Result<crate::transport::Response> {
    match reply {
        Reply::Refused => Err(Error::from_status(401, Some(path), b"")),
        _ => Err(Error::Network {
            message: "connection refused".into(),
            path: Some(path.into()),
        }),
    }
}

fn server(id: &str) -> serde_json::Value {
    serde_json::json!({"id": id, "name": id, "url": ""})
}

fn user(id: &str) -> CloudUser {
    CloudUser {
        id: id.into(),
        email: Some(format!("{id}@example.com")),
        name: Some(format!("{id} Lovelace")),
        image: None,
    }
}

fn cloud_server(id: &str) -> CloudServer {
    serde_json::from_value(server(id)).unwrap()
}

struct Fixture {
    account: Account,
    cloud: Arc<Mutex<Cloud>>,
    fake: Arc<FakeTransport>,
    store: Arc<MemoryTokenStore>,
    told: Arc<Mutex<Vec<AccountChange>>>,
}

impl Fixture {
    fn new(saved: Option<&str>, remembered: Remembered) -> Fixture {
        let cloud = Arc::new(Mutex::new(Cloud {
            session: Reply::Ok,
            servers: Reply::Ok,
            sign_in: Reply::Ok,
            user: "ada",
        }));
        let answers = Arc::clone(&cloud);
        let fake = FakeTransport::new(move |request: &Request| {
            let cloud = answers.lock().unwrap();
            let path = request.path.as_str();
            let user = cloud.user;
            match path {
                "/api/auth/get-session" if cloud.session == Reply::Ok => {
                    Ok(FakeTransport::json(serde_json::json!({
                        "session": {"expiresAt": "2027-01-01T00:00:00.000Z"},
                        "user": {"id": user, "email": format!("{user}@example.com"),
                                 "name": format!("{user} Lovelace")}
                    })))
                }
                "/api/auth/get-session" => failure(cloud.session, path),
                "/api/auth/sign-in/social" if cloud.sign_in == Reply::Ok => {
                    Ok(FakeTransport::json(
                        serde_json::json!({"token": "new-token", "redirect": false}),
                    ))
                }
                "/api/auth/sign-in/social" => failure(cloud.sign_in, path),
                "/api/servers" if cloud.servers == Reply::Ok => {
                    Ok(FakeTransport::json(serde_json::json!([
                        server("home"),
                        server("office")
                    ])))
                }
                "/api/servers" => failure(cloud.servers, path),
                "/api/auth/sign-out" => Ok(FakeTransport::json(serde_json::json!({}))),
                "/servers/home/token" => Ok(FakeTransport::json(
                    serde_json::json!({"token": "server-token", "expires": 1}),
                )),
                other => panic!("unexpected {other}"),
            }
        });
        let store = Arc::new(match saved {
            Some(token) => MemoryTokenStore::with_token(token),
            None => MemoryTokenStore::default(),
        });
        let told = Arc::new(Mutex::new(Vec::new()));
        let listener = {
            let told = Arc::clone(&told);
            move |change| told.lock().unwrap().push(change)
        };
        let account = Account::new(
            CloudClient::new(fake.clone()),
            store.clone(),
            remembered,
            listener,
        );
        Fixture {
            account,
            cloud,
            fake,
            store,
            told,
        }
    }

    fn set(&self, change: impl FnOnce(&mut Cloud)) {
        change(&mut self.cloud.lock().unwrap());
    }

    /// The changes told since last asked.
    fn told(&self) -> Vec<AccountChange> {
        std::mem::take(&mut *self.told.lock().unwrap())
    }

    fn saved(&self) -> Option<String> {
        self.store.load().unwrap()
    }

    /// The bearer tokens sent to `path`.
    fn bearers(&self, path: &str) -> Vec<String> {
        (self.fake.requests().into_iter())
            .filter(|request| request.path == path)
            .filter_map(|request| {
                (request.headers.iter())
                    .find(|(name, _)| name == "Authorization")
                    .map(|(_, value)| value.trim_start_matches("Bearer ").to_owned())
            })
            .collect()
    }
}

fn remembered(id: &str, servers: &[&str]) -> Remembered {
    Remembered {
        user: Some(user(id)),
        servers: servers.iter().map(|id| cloud_server(id)).collect(),
    }
}

fn ids(servers: &Servers) -> Vec<&str> {
    servers.list().iter().map(|s| s.id.as_str()).collect()
}

#[tokio::test]
async fn a_saved_session_signs_in_and_lists_the_servers() {
    let fixture = Fixture::new(Some("saved"), Remembered::default());
    assert_eq!(fixture.account.phase(), Phase::Restoring);

    fixture.account.restore().await;

    let Phase::In { session, offline } = fixture.account.phase() else {
        panic!("{:?}", fixture.account.phase());
    };
    assert!(!offline);
    assert_eq!(
        (session.token.as_str(), session.user.id.as_str()),
        ("saved", "ada")
    );
    assert_eq!(
        fixture.account.display_name().as_deref(),
        Some("ada Lovelace")
    );
    assert_eq!(ids(&fixture.account.servers()), ["home", "office"]);
    assert!(matches!(
        fixture.account.servers(),
        Servers::Listed { stale: None, .. }
    ));
    // What the app keeps for an offline start.
    assert_eq!(
        fixture.account.remembered(),
        remembered("ada", &["home", "office"])
    );
    let told = fixture.told();
    for change in [
        AccountChange::Phase,
        AccountChange::Servers,
        AccountChange::Remembered,
    ] {
        assert!(told.contains(&change), "{change:?} in {told:?}");
    }
    // The server connections get their tokens with the session.
    let token = fixture
        .account
        .token_source()
        .server_token("home")
        .await
        .unwrap();
    assert_eq!(token.token, "server-token");
    assert_eq!(fixture.bearers("/servers/home/token"), ["saved"]);
}

#[tokio::test]
async fn nothing_saved_is_signed_out_without_asking_the_cloud() {
    let fixture = Fixture::new(None, Remembered::default());
    fixture.account.restore().await;
    assert_eq!(fixture.account.phase(), Phase::out());
    assert!(fixture.fake.requests().is_empty());
    assert_eq!(fixture.told(), [AccountChange::Phase]);
}

#[tokio::test]
async fn an_expired_session_is_forgotten() {
    let fixture = Fixture::new(Some("old"), remembered("ada", &["home"]));
    fixture.set(|cloud| cloud.session = Reply::Refused);
    fixture.account.restore().await;

    let notice = Some(text::SESSION_EXPIRED.to_owned());
    assert_eq!(
        fixture.account.phase(),
        Phase::Out {
            notice,
            error: None
        }
    );
    assert_eq!(fixture.saved(), None);
    assert_eq!(fixture.account.servers(), Servers::None);
    assert!(fixture.bearers("/api/servers").is_empty());
}

#[tokio::test]
async fn offline_with_a_known_user_starts_on_the_last_servers() {
    let fixture = Fixture::new(Some("saved"), remembered("ada", &["home"]));
    fixture.set(|cloud| cloud.session = Reply::Offline);
    fixture.account.restore().await;

    let Phase::In { session, offline } = fixture.account.phase() else {
        panic!("{:?}", fixture.account.phase());
    };
    assert!(offline && fixture.account.is_offline());
    assert_eq!((session.token.as_str(), session.expires_at), ("saved", 0));
    assert_eq!(session.user, user("ada"));
    let Servers::Listed { servers, stale } = fixture.account.servers() else {
        panic!("{:?}", fixture.account.servers());
    };
    assert_eq!(servers, [cloud_server("home")]);
    assert!(stale.unwrap().starts_with("Cannot list your servers: "));
    assert_eq!(fixture.saved().as_deref(), Some("saved"));

    // Still offline: nothing changes.
    fixture.told();
    fixture.account.reconnect().await;
    assert!(fixture.account.is_offline());

    // Back online: the session checked, the servers listed again.
    fixture.set(|cloud| cloud.session = Reply::Ok);
    fixture.account.reconnect().await;
    assert!(!fixture.account.is_offline());
    assert!(matches!(
        fixture.account.servers(),
        Servers::Listed { stale: None, .. }
    ));
    assert_eq!(ids(&fixture.account.servers()), ["home", "office"]);
    assert!(fixture.told().contains(&AccountChange::Phase));
}

#[tokio::test]
async fn offline_without_a_known_user_fails_with_retry_and_sign_in_again() {
    let fixture = Fixture::new(Some("saved"), Remembered::default());
    fixture.set(|cloud| cloud.session = Reply::Offline);
    fixture.account.restore().await;

    let Phase::Failed(message) = fixture.account.phase() else {
        panic!("{:?}", fixture.account.phase());
    };
    assert!(
        message.starts_with("Cannot reach the Redseat cloud"),
        "{message}"
    );
    assert_eq!(fixture.saved().as_deref(), Some("saved"));

    // Retry, once reachable.
    fixture.set(|cloud| cloud.session = Reply::Ok);
    fixture.account.restore().await;
    assert!(fixture.account.session().is_some());

    // Or Sign in again: the saved token forgotten and revoked.
    fixture.set(|cloud| cloud.session = Reply::Offline);
    fixture.account.restore().await;
    fixture.account.sign_out().await;
    assert_eq!(fixture.account.phase(), Phase::out());
    assert_eq!(fixture.saved(), None);
    assert_eq!(fixture.bearers("/api/auth/sign-out"), ["saved"]);
}

#[tokio::test]
async fn signs_in_with_an_id_token() {
    let fixture = Fixture::new(None, Remembered::default());
    fixture.account.restore().await;
    fixture.account.sign_in_with_id_token("google-id").await;

    let session = fixture.account.session().unwrap();
    assert_eq!(session.token, "new-token");
    assert_eq!(fixture.saved().as_deref(), Some("new-token"));
    assert_eq!(ids(&fixture.account.servers()), ["home", "office"]);
    assert_eq!(fixture.bearers("/api/servers"), ["new-token"]);
    assert_eq!(fixture.account.warning(), None);

    // A refused one says why, signed out.
    fixture.set(|cloud| cloud.sign_in = Reply::Refused);
    fixture.account.sign_in_with_id_token("other").await;
    let Phase::Out { error: Some(_), .. } = fixture.account.phase() else {
        panic!("{:?}", fixture.account.phase());
    };
}

#[tokio::test]
async fn another_user_does_not_get_the_last_ones_servers() {
    let fixture = Fixture::new(None, remembered("bob", &["bobs"]));
    fixture.set(|cloud| cloud.servers = Reply::Offline);
    fixture.account.sign_in_with_id_token("google-id").await;

    assert_eq!(fixture.account.remembered(), remembered("ada", &[]));
    assert!(matches!(fixture.account.servers(), Servers::Failed(_)));
}

#[tokio::test]
async fn sign_out_forgets_the_token_and_revokes_it() {
    let fixture = Fixture::new(Some("saved"), Remembered::default());
    fixture.account.restore().await;
    fixture.told();

    let revoke = fixture.account.sign_out();
    // Signed out at once; the revocation is the app's to run.
    assert_eq!(fixture.account.phase(), Phase::out());
    assert_eq!(fixture.account.servers(), Servers::None);
    assert_eq!(fixture.saved(), None);
    assert_eq!(
        fixture.told(),
        [AccountChange::Phase, AccountChange::Servers]
    );
    assert!(fixture.bearers("/api/auth/sign-out").is_empty());
    revoke.await;
    assert_eq!(fixture.bearers("/api/auth/sign-out"), ["saved"]);
    let sign_out = (fixture.fake.requests().into_iter())
        .find(|request| request.path == "/api/auth/sign-out")
        .unwrap();
    assert_eq!(sign_out.method, Method::Post);
    // Kept for the next offline start.
    assert_eq!(
        fixture.account.remembered(),
        remembered("ada", &["home", "office"])
    );
    // The server connections lose the session.
    fixture
        .account
        .token_source()
        .server_token("home")
        .await
        .unwrap();
    assert_eq!(fixture.bearers("/servers/home/token"), [""]);
}

#[tokio::test]
async fn a_failed_listing_falls_back_to_the_last_servers() {
    let fixture = Fixture::new(Some("saved"), remembered("ada", &["home"]));
    fixture.set(|cloud| cloud.servers = Reply::Offline);
    fixture.account.restore().await;
    let Servers::Listed { servers, stale } = fixture.account.servers() else {
        panic!("{:?}", fixture.account.servers());
    };
    assert_eq!(servers, [cloud_server("home")]);
    assert!(stale.is_some());

    fixture.set(|cloud| cloud.servers = Reply::Ok);
    fixture.account.reload_servers().await;
    assert_eq!(ids(&fixture.account.servers()), ["home", "office"]);
    assert!(fixture.told().contains(&AccountChange::Remembered));

    // Without servers known from before, the listing fails.
    let fixture = Fixture::new(Some("saved"), Remembered::default());
    fixture.set(|cloud| cloud.servers = Reply::Offline);
    fixture.account.restore().await;
    let Servers::Failed(message) = fixture.account.servers() else {
        panic!("{:?}", fixture.account.servers());
    };
    assert!(message.starts_with("Cannot list your servers: "));
}

#[tokio::test]
async fn a_refused_listing_ends_the_session() {
    let fixture = Fixture::new(Some("saved"), Remembered::default());
    fixture.account.restore().await;
    fixture.set(|cloud| cloud.servers = Reply::Refused);
    fixture.account.reload_servers().await;

    let notice = Some(text::SESSION_EXPIRED.to_owned());
    assert_eq!(
        fixture.account.phase(),
        Phase::Out {
            notice,
            error: None
        }
    );
    assert_eq!(fixture.saved(), None);
}

#[tokio::test]
async fn the_page_parsers_are_changed_as_the_account_has_them() {
    use crate::app::page_capture::PageParser;
    use crate::transport::Body;

    let parser = |id: &str| PageParser {
        id: id.into(),
        pattern: "site".into(),
        ..Default::default()
    };
    // Another device adds `b` just before this one's first change is saved.
    let stored = Arc::new(Mutex::new((1, vec![serde_json::json!(parser("a"))])));
    let kept = Arc::clone(&stored);
    let raced = Mutex::new(false);
    let fake = FakeTransport::new(move |request: &Request| {
        let mut kept = kept.lock().unwrap();
        match (request.path.as_str(), &request.method) {
            ("/api/auth/get-session", _) => Ok(FakeTransport::json(serde_json::json!({
                "session": {"expiresAt": "2027-01-01T00:00:00.000Z"}, "user": {"id": "ada"},
            }))),
            ("/api/servers", _) => Ok(FakeTransport::json(serde_json::json!([]))),
            ("/api/page-parsers", Method::Get) => Ok(FakeTransport::json(
                serde_json::json!({"version": kept.0, "parsers": kept.1}),
            )),
            ("/api/page-parsers", Method::Put) => {
                let Some(Body::Json(sent)) = &request.body else {
                    panic!("no parsers");
                };
                if !std::mem::replace(&mut *raced.lock().unwrap(), true) {
                    kept.0 += 1;
                    kept.1.push(serde_json::json!(parser("b")));
                }
                if sent["version"] != kept.0 {
                    return Err(Error::from_status(409, None, b"{}"));
                }
                *kept = (kept.0 + 1, sent["parsers"].as_array().unwrap().clone());
                Ok(FakeTransport::json(serde_json::json!({"version": kept.0})))
            }
            other => panic!("unexpected {other:?}"),
        }
    });
    let account = Account::new(
        CloudClient::new(fake.clone()),
        Arc::new(MemoryTokenStore::with_token("saved")),
        Remembered::default(),
        |_| {},
    );
    assert_eq!(
        account.page_parsers().await.unwrap_err().kind(),
        ErrorKind::Unauthorized,
        "not signed in yet"
    );
    account.restore().await;
    let ids = |parsers: &PageParsers| -> Vec<String> {
        parsers.own().iter().map(|p| p.id.clone()).collect()
    };
    assert_eq!(ids(&account.page_parsers().await.unwrap()), ["a"]);

    let changed = (account.change_page_parsers(|parsers| parsers.put(parser("c")))).await;
    assert_eq!(ids(&changed.unwrap()), ["a", "b", "c"]);
    assert_eq!(stored.lock().unwrap().0, 3);

    // Nothing to save when nothing changes.
    let asked = fake.requests().len();
    let same = (account.change_page_parsers(|parsers| parsers.remove("z"))).await;
    assert_eq!(ids(&same.unwrap()), ["a", "b", "c"]);
    assert_eq!(fake.requests().len(), asked + 1);
}

/// Holds every request until a permit is given.
struct Gated {
    fake: Arc<FakeTransport>,
    gate: Arc<tokio::sync::Semaphore>,
    waiting: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl crate::transport::Transport for Gated {
    async fn request(&self, request: Request) -> crate::error::Result<crate::transport::Response> {
        (self.waiting).fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _permit = self.gate.acquire().await;
        self.fake.request(request).await
    }
}

#[tokio::test]
async fn a_sign_out_during_a_restore_wins() {
    let fixture = Fixture::new(Some("saved"), Remembered::default());
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let waiting = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let transport = Gated {
        fake: fixture.fake.clone(),
        gate: Arc::clone(&gate),
        waiting: Arc::clone(&waiting),
    };
    let account = Account::new(
        CloudClient::new(Arc::new(transport)),
        fixture.store.clone(),
        Remembered::default(),
        |_| {},
    )
    .with_device(this_device());
    let restore = tokio::spawn({
        let account = account.clone();
        async move { account.restore().await }
    });
    while waiting.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    // The cloud has not answered yet: the user signs out.
    let revoke = account.sign_out();
    gate.add_permits(10);
    restore.await.unwrap();
    revoke.await;
    assert_eq!(account.phase(), Phase::out());
    assert_eq!(account.servers(), Servers::None);
    assert_eq!(fixture.saved(), None);
    assert!(
        fixture.bearers("/api/devices").is_empty(),
        "no device of a session signed out"
    );
}

#[tokio::test]
async fn a_tab_is_pinned_and_unpinned_in_the_account() {
    use crate::cloud::TabToPin;
    use crate::transport::Body;

    let kept = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let stored = Arc::clone(&kept);
    let fake = FakeTransport::new(move |request: &Request| {
        let mut kept = stored.lock().unwrap();
        match (request.path.as_str(), &request.method) {
            ("/api/auth/get-session", _) => Ok(FakeTransport::json(serde_json::json!({
                "session": {"expiresAt": "2027-01-01T00:00:00.000Z"}, "user": {"id": "ada"},
            }))),
            ("/api/servers", _) => Ok(FakeTransport::json(serde_json::json!([]))),
            ("/api/pinned-tabs", Method::Get) => {
                Ok(FakeTransport::json(serde_json::json!({"tabs": *kept})))
            }
            ("/api/pinned-tabs", Method::Post) => {
                let Some(Body::Json(sent)) = &request.body else {
                    panic!("no tab");
                };
                let mut tab = sent.clone();
                tab["id"] = "t/1".into();
                kept.push(tab);
                Ok(FakeTransport::json(serde_json::json!({"id": "t/1"})))
            }
            ("/api/pinned-tabs/t%2F1", Method::Delete) => {
                kept.clear();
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
    assert_eq!(
        account.pinned_tabs().await.unwrap_err().kind(),
        ErrorKind::Unauthorized,
        "not signed in yet"
    );
    account.restore().await;
    let tab = TabToPin {
        server: "home".into(),
        library: "photos".into(),
        url: "https://site.example/a".into(),
        title: "A page".into(),
    };
    let pinned = account.pin_tab(tab.clone()).await.unwrap();
    assert_eq!((pinned.id.as_str(), &pinned.tab), ("t/1", &tab));
    assert_eq!(account.pinned_tabs().await.unwrap(), [pinned]);
    // What the cloud is sent and answers: one flat object.
    assert_eq!(kept.lock().unwrap()[0]["library"], "photos");

    account.unpin_tab("t/1").await.unwrap();
    assert!(account.pinned_tabs().await.unwrap().is_empty());
}

fn this_device() -> crate::app::devices::ThisDevice {
    crate::app::devices::ThisDevice {
        name: "DESK".into(),
        kind: crate::cloud::DeviceKind::Computer,
        version: "1.2.3".into(),
        key: crate::app::devices::device_key(&MemoryTokenStore::default()).unwrap(),
    }
}

/// An account on a saved session, on a cloud that keeps devices or an older one.
async fn on_a_device(cloud_knows: bool) -> (Account, Arc<FakeTransport>) {
    let fake = FakeTransport::new(move |request: &Request| {
        match (request.path.as_str(), &request.method) {
            ("/api/auth/get-session", _) => Ok(FakeTransport::json(serde_json::json!({
                "session": {"expiresAt": "2027-01-01T00:00:00.000Z"}, "user": {"id": "ada"},
            }))),
            ("/api/servers", _) => Ok(FakeTransport::json(serde_json::json!([]))),
            (path, _) if !cloud_knows => Err(Error::from_status(404, Some(path), b"")),
            ("/api/devices", Method::Put) => Ok(FakeTransport::json(
                serde_json::json!({"id": "me", "name": "Desk"}),
            )),
            ("/api/devices", Method::Get) => Ok(FakeTransport::json(serde_json::json!({
                "devices": [{"id": "me", "signedIn": 1, "lastUsed": 2, "current": true}]
            }))),
            ("/api/devices/t%2Fv", Method::Patch | Method::Delete) => {
                Ok(FakeTransport::bytes(Vec::new()))
            }
            other => panic!("unexpected {other:?}"),
        }
    });
    let account = Account::new(
        CloudClient::new(fake.clone()),
        Arc::new(MemoryTokenStore::with_token("saved")),
        Remembered::default(),
        |_| {},
    )
    .with_device(this_device());
    (account, fake)
}

#[tokio::test]
async fn a_device_says_what_it_is_once_signed_in_and_changes_the_others() {
    use crate::transport::Body;

    let (account, fake) = on_a_device(true).await;
    assert_eq!(
        account.devices().await.unwrap_err().kind(),
        ErrorKind::Unauthorized,
        "not signed in yet"
    );
    account.restore().await;
    let Some(Body::Json(told)) = fake.requests().pop().unwrap().body else {
        panic!("nothing told");
    };
    assert_eq!(told["name"], "DESK");
    assert_eq!(told["kind"], "computer");
    assert_eq!(told["version"], "1.2.3");
    assert_eq!(told["platform"], std::env::consts::OS);
    assert_eq!(told["key"].as_str().unwrap().len(), 1622);

    assert!(account.devices().await.unwrap()[0].current);
    account.rename_device("t/v", " Living room ").await.unwrap();
    account.sign_out_device("t/v").await.unwrap();
    let sent = fake.requests();
    let [.., rename, sign_out] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!(
        rename.body,
        Some(Body::Json(serde_json::json!({"name": "Living room"})))
    );
    assert_eq!(sign_out.method, Method::Delete);
    let signed = ("Authorization".to_owned(), "Bearer saved".to_owned());
    for request in sent.iter().filter(|sent| sent.path.contains("/devices")) {
        assert!(request.headers.contains(&signed), "{request:?}");
    }
}

#[tokio::test]
async fn an_older_cloud_that_keeps_no_devices_signs_in_all_the_same() {
    let (account, _) = on_a_device(false).await;
    account.restore().await;
    assert!(matches!(account.phase(), Phase::In { offline: false, .. }));
    assert_eq!(account.warning(), None);
    let refused = account.devices().await.unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::NotFound);
}

#[test]
fn the_display_name_is_the_name_else_the_email_else_the_id() {
    let mut someone = user("ada");
    assert_eq!(display_name(&someone), "ada Lovelace");
    someone.name = Some("  ".into());
    assert_eq!(display_name(&someone), "ada@example.com");
    someone.email = None;
    assert_eq!(display_name(&someone), "ada");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_actions_can_run_on_a_multithreaded_runtime() {
    fn send<T: Send>(_: &T) {}
    let fixture = Fixture::new(None, Remembered::default());
    send(&fixture.account.restore());
    send(&fixture.account.reconnect());
    send(&fixture.account.sign_in_with_id_token("x"));
    send(&fixture.account.reload_servers());
    send(&fixture.account.page_parsers());
    send(&fixture.account.change_page_parsers(|_| {}));
    send(&fixture.account.pinned_tabs());
    send(&fixture.account.unpin_tab("x"));
    send(&fixture.account.sign_out());
    #[cfg(feature = "desktop-auth")]
    send(&fixture.account.sign_in_google(|_| true));
}

#[cfg(feature = "desktop-auth")]
mod google {
    use std::time::Duration;

    use super::*;
    use crate::google::GoogleDesktopConfig;

    fn waiting(account: &Account) -> bool {
        matches!(account.phase(), Phase::Google { .. })
    }

    async fn until(account: &Account, check: impl Fn(&Account) -> bool) {
        for _ in 0..500 {
            if check(account) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{:?}", account.phase());
    }

    fn account() -> Account {
        let config = GoogleDesktopConfig::new("client", "secret");
        Fixture::new(None, Remembered::default())
            .account
            .with_google(Ok(config))
    }

    #[test]
    fn without_a_google_client_sign_in_is_unavailable() {
        let fixture = Fixture::new(None, Remembered::default());
        assert_eq!(
            fixture.account.sign_in_unavailable().as_deref(),
            Some(text::GOOGLE_NOT_CONFIGURED)
        );
        assert!(google_config(None).is_err());
        let invalid = google_config(Some(r#"{"web":{}}"#)).unwrap_err();
        assert!(invalid.starts_with("The Google client embedded in this build is invalid"));
        let json = r#"{"installed":{"client_id":"id","client_secret":"secret"}}"#;
        assert_eq!(google_config(Some(json)).unwrap().client_id, "id");
    }

    #[tokio::test]
    async fn a_sign_in_waits_in_the_browser_until_cancelled() {
        let account = account();
        assert_eq!(account.sign_in_unavailable(), None);
        let opened = Arc::new(Mutex::new(None));
        let task = {
            let (account, opened) = (account.clone(), Arc::clone(&opened));
            tokio::spawn(async move {
                (account.sign_in_google(move |url| {
                    *opened.lock().unwrap() = Some(url.to_owned());
                    false
                }))
                .await
            })
        };
        until(&account, waiting).await;
        let Phase::Google {
            url,
            browser_failed,
        } = account.phase()
        else {
            unreachable!();
        };
        assert!(browser_failed);
        assert_eq!(opened.lock().unwrap().as_deref(), Some(url.as_str()));
        assert!(url.contains("client_id=client"));

        account.cancel();
        assert_eq!(account.phase(), Phase::out());
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(account.phase(), Phase::out());
    }

    #[tokio::test]
    async fn a_dropped_sign_in_leaves_the_user_signed_out() {
        let account = account();
        let task = {
            let account = account.clone();
            tokio::spawn(async move { account.sign_in_google(|_| true).await })
        };
        until(&account, waiting).await;
        task.abort();
        let _ = task.await;
        assert_eq!(account.phase(), Phase::out());
    }
}
