use rs_plugin_common_interfaces::request::{
    RsProcessingStatus, RsRequest, RsRequestStatus, RsRequireUser, RsUserAction,
};

use super::{
    CHECK_ELSEWHERE, CHECK_UNUSABLE, ChoiceAction, PlayReadiness, PrepareProgress, choice, waits,
};
use crate::types::request_processing::{MediaReadiness, RsRequestProcessing};

fn waiting(status: RsRequestStatus, require_user: Option<RsRequireUser>) -> RsRequest {
    RsRequest {
        url: "magnet:?xt=urn:btih:abc".into(),
        status,
        require_user,
        plugin_name: Some("TorBox".into()),
        ..Default::default()
    }
}

fn labels(request: &RsRequest, play_another: bool) -> Vec<(ChoiceAction, String, bool)> {
    (choice(request, play_another).unwrap().options.into_iter())
        .map(|o| (o.action, o.label, o.available))
        .collect()
}

#[test]
fn a_source_a_service_must_fetch_offers_prepare() {
    let request = waiting(RsRequestStatus::RequireAdd, None);
    assert!(waits(&request));
    let shown = choice(&request, true).unwrap();
    assert_eq!(shown.title, "This source needs preparing");
    assert!(shown.message.starts_with("TorBox must fetch it first."));
    assert_eq!(
        labels(&request, true),
        [
            (ChoiceAction::Prepare, "Prepare".into(), true),
            (
                ChoiceAction::PlayAnother,
                "Play Another Source".into(),
                true
            ),
            (ChoiceAction::Cancel, "Cancel".into(), true),
        ]
    );
    // A title whose sources can't be played elsewhere: no Play Another Source.
    assert_eq!(
        labels(&request, false),
        [
            (ChoiceAction::Prepare, "Prepare".into(), true),
            (ChoiceAction::Cancel, "Cancel".into(), true),
        ]
    );
}

#[test]
fn a_person_must_act_open_in_browser_or_verify() {
    let url = "https://site.example/file/1".to_owned();
    let browser = waiting(
        RsRequestStatus::RequireUser,
        Some(RsRequireUser {
            action: RsUserAction::Browser,
            url: url.clone(),
        }),
    );
    assert_eq!(
        labels(&browser, true)[0],
        (
            ChoiceAction::OpenInBrowser { url: url.clone() },
            "Open in Browser".into(),
            true
        )
    );
    let verify = waiting(
        RsRequestStatus::RequireUser,
        Some(RsRequireUser {
            action: RsUserAction::Verify,
            url: url.clone(),
        }),
    );
    let shown = choice(&verify, true).unwrap();
    let first = &shown.options[0];
    // Usable: the check's page, and the domain the server stores its session under.
    assert_eq!(
        first.action,
        ChoiceAction::Verify {
            url: url.clone(),
            domain: "site.example".into()
        }
    );
    assert!(first.available);
    assert_eq!(first.note, None);
    assert_eq!(shown.options.len(), 3);
    // The server's domain: lower case, without `www.` nor a trailing dot.
    let www = waiting(
        RsRequestStatus::RequireUser,
        Some(RsRequireUser {
            action: RsUserAction::Verify,
            url: "https://WWW.Site.Example./check?x=1".into(),
        }),
    );
    let www = choice(&www, false).unwrap();
    assert!(matches!(&www.options[0].action,
        ChoiceAction::Verify { domain, .. } if domain == "site.example"));
    // An address no session can be stored for: shown, not usable.
    for unusable in [
        "https://192.168.1.2/check",
        "ftp://site.example/",
        "https://localhost/",
    ] {
        let request = waiting(
            RsRequestStatus::RequireUser,
            Some(RsRequireUser {
                action: RsUserAction::Verify,
                url: unusable.into(),
            }),
        );
        let first = choice(&request, false).unwrap().options.remove(0);
        assert!(!first.available, "{unusable}");
        assert_eq!(first.note.as_deref(), Some(CHECK_UNUSABLE));
        // Its note stays in an app without a browser.
        let first = choice(&request, false)
            .unwrap()
            .without_browser()
            .options
            .remove(0);
        assert_eq!(first.note.as_deref(), Some(CHECK_UNUSABLE));
    }
    // An app without a browser (the TV app's handle): shown, not usable.
    let PlayReadiness::Choice(tv) = PlayReadiness::Choice(www.clone()).without_browser() else {
        panic!("a choice");
    };
    assert!(!tv.options[0].available);
    assert_eq!(tv.options[0].note.as_deref(), Some(CHECK_ELSEWHERE));
    // No action said: only another source, or Cancel.
    let unknown = waiting(RsRequestStatus::RequireUser, None);
    assert_eq!(
        labels(&unknown, true),
        [
            (
                ChoiceAction::PlayAnother,
                "Play Another Source".into(),
                true
            ),
            (ChoiceAction::Cancel, "Cancel".into(), true),
        ]
    );
}

#[test]
fn a_readable_source_offers_nothing() {
    for status in [
        RsRequestStatus::Unprocessed,
        RsRequestStatus::NeedFileSelection,
        RsRequestStatus::FinalPrivate,
        RsRequestStatus::FinalPublic,
    ] {
        let request = waiting(status, None);
        assert!(!waits(&request));
        assert_eq!(choice(&request, true), None);
    }
}

fn processing(status: RsProcessingStatus, progress: u32) -> RsRequestProcessing {
    RsRequestProcessing {
        id: "rp1".into(),
        progress,
        status,
        media_ref: Some("m1".into()),
        ..Default::default()
    }
}

#[test]
fn a_preparation_says_where_it_is() {
    let status = |status, progress| PrepareProgress::of(&processing(status, progress)).status;
    assert_eq!(status(RsProcessingStatus::Pending, 0), "Waiting to start…");
    assert_eq!(status(RsProcessingStatus::Processing, 42), "Preparing… 42%");
    assert_eq!(status(RsProcessingStatus::Paused, 42), "Paused at 42%");
    assert_eq!(status(RsProcessingStatus::Finished, 100), "Ready");
    assert_eq!(
        PrepareProgress::of(&processing(RsProcessingStatus::Processing, 250)).percent,
        100
    );
}

#[test]
fn the_server_s_readiness_as_the_app_shows_it() {
    assert_eq!(
        PlayReadiness::of(&MediaReadiness::Ready, true),
        PlayReadiness::Ready
    );
    let request = waiting(RsRequestStatus::RequireAdd, None);
    let PlayReadiness::Choice(shown) =
        PlayReadiness::of(&MediaReadiness::RequireAdd { request }, true)
    else {
        panic!("a choice");
    };
    assert_eq!(shown.options[0].action, ChoiceAction::Prepare);
    let preparing = MediaReadiness::Preparing {
        processing: processing(RsProcessingStatus::Processing, 10),
    };
    assert_eq!(
        PlayReadiness::of(&preparing, true),
        PlayReadiness::Preparing(PrepareProgress {
            percent: 10,
            status: "Preparing… 10%".into(),
            eta: None,
        })
    );
    let mut failed = processing(RsProcessingStatus::Error, 10);
    failed.error = Some("no slot left".into());
    assert_eq!(
        PlayReadiness::of(&MediaReadiness::Preparing { processing: failed }, true),
        PlayReadiness::Failed("The preparation failed: no slot left".into())
    );
}

#[test]
fn a_read_refused_with_409_says_what_the_media_waits_for() {
    let body = br#"{"state":"requireAdd","request":{"url":"magnet:?xt=1","status":"requireAdd"}}"#;
    let error = crate::Error::from_status(409, Some("/libraries/v/medias/m1"), body);
    assert_eq!(error.kind(), crate::ErrorKind::NotReady);
    assert_eq!(error.status(), Some(409));
    let Some(MediaReadiness::RequireAdd { request }) = error.readiness() else {
        panic!("{error:?}");
    };
    assert_eq!(request.url, "magnet:?xt=1");
    // Another conflict stays one.
    let busy = crate::Error::from_status(409, None, br#"{"message":"busy"}"#);
    assert_eq!(busy.kind(), crate::ErrorKind::Transport);
    assert_eq!(busy.readiness(), None);
}

#[cfg(feature = "sqlite")]
mod check {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use rs_plugin_common_interfaces::request::RsProcessingStatus;
    use serde_json::{Value, json};

    use super::processing;
    use crate::Error;
    use crate::app::ServerCopy;
    use crate::app::readiness::{ChoiceAction, PlayReadiness, PrepareProgress, ReadyCheck};
    use crate::mirror::MirrorOptions;
    use crate::mirror::tests::{FakeServer, TempDir, sample_library, server_api, until};
    use crate::transport::{Body, Request, Response};
    use crate::types::ElementAction;
    use crate::types::request_processing::{RequestProcessingMessage, RequestProcessingWithAction};

    fn ok(value: Value) -> Option<crate::Result<Response>> {
        Some(Ok(Response {
            status: 200,
            headers: Vec::new(),
            body: value.to_string().into_bytes(),
        }))
    }

    fn event(fake: &FakeServer, action: ElementAction, status: RsProcessingStatus, progress: u32) {
        let message = RequestProcessingMessage {
            library: "v".into(),
            processings: vec![RequestProcessingWithAction {
                action,
                processing: processing(status, progress),
            }],
        };
        let payload = serde_json::to_value(message).unwrap();
        fake.send_event("request_processing", "requestProcessing", payload);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_virtual_media_waits_for_the_choice_then_prepares_and_plays_once_ready() {
        let dir = TempDir::new();
        let mut virtual_library = sample_library("v");
        virtual_library.info["source"] = json!("virtual");
        let fake = FakeServer::new(vec![virtual_library, sample_library("photos")]);
        let readiness = Arc::new(Mutex::new(json!({"state": "requireAdd", "request": {
            "url": "magnet:?xt=urn:btih:abc", "status": "requireAdd", "pluginName": "TorBox"}})));
        *fake.plugins.lock().unwrap() = Some(Arc::new({
            let readiness = Arc::clone(&readiness);
            move |request: &Request| match request.path.as_str() {
                "/libraries/v/medias/m1/readiness" => ok(readiness.lock().unwrap().clone()),
                "/libraries/v/plugins/requests/add" => {
                    ok(serde_json::to_value(processing(RsProcessingStatus::Pending, 0)).unwrap())
                }
                _ => None,
            }
        }));
        let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
            .await
            .unwrap();
        let server = Arc::clone(&fake);
        copy.connect(async move { Ok::<_, Error>(server_api(server)) });
        until("connected", async || {
            copy.mirror().library_api("v").is_some() && fake.has_event_stream()
        })
        .await;
        until("listed", async || {
            copy.mirror().library("v").await.unwrap().is_some()
        })
        .await;

        let told = Arc::new(AtomicUsize::new(0));
        let check = {
            let told = Arc::clone(&told);
            ReadyCheck::new(copy.clone(), "v", "m1", true, move || {
                told.fetch_add(1, Ordering::SeqCst);
            })
        };
        assert_eq!(check.view(), PlayReadiness::Checking);
        let PlayReadiness::Choice(shown) = check.check().await else {
            panic!("a choice: {:?}", check.view());
        };
        assert_eq!(shown.options[0].action, ChoiceAction::Prepare);
        until("told", async || told.load(Ordering::SeqCst) > 0).await;

        // Prepare: the add flow with the media, then its progress from the events.
        let starting = PlayReadiness::Preparing(PrepareProgress {
            percent: 0,
            status: "Waiting to start…".into(),
            eta: None,
        });
        assert_eq!(check.prepare().await, starting);
        let requests = fake.requests();
        let add = (requests.iter())
            .find(|r| r.path.ends_with("/requests/add"))
            .expect("added");
        let Some(Body::Json(sent)) = &add.body else {
            panic!("a JSON body");
        };
        assert_eq!(sent["mediaRef"], "m1");
        assert_eq!(sent["request"]["url"], "magnet:?xt=urn:btih:abc");
        // Asked once: Prepare is no longer offered.
        assert_eq!(check.prepare().await, starting);

        event(
            &fake,
            ElementAction::Updated,
            RsProcessingStatus::Processing,
            42,
        );
        until(
            "progress",
            async || matches!(check.view(), PlayReadiness::Preparing(p) if p.percent == 42),
        )
        .await;

        // Done while the events were cut: asked again once reconnected, it plays.
        *readiness.lock().unwrap() = json!({"state": "ready"});
        fake.close_events();
        until("ready", async || check.view() == PlayReadiness::Ready).await;

        // Another library's media plays without asking.
        let other = ReadyCheck::new(copy.clone(), "photos", "m2", false, || {});
        assert_eq!(other.check().await, PlayReadiness::Ready);
        assert!(
            (fake.requests().iter()).all(|r| !r.path.starts_with("/libraries/photos/medias/m2")),
            "asked"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn verify_stores_the_browser_s_session_then_asks_again() {
        use crate::app::blockers::SiteCheck;
        use crate::app::sites::BrowserCookie;
        use crate::transport::Method;

        let dir = TempDir::new();
        let mut virtual_library = sample_library("v");
        virtual_library.info["source"] = json!("virtual");
        let fake = FakeServer::new(vec![virtual_library]);
        let readiness = Arc::new(Mutex::new(json!({"state": "requireUser", "request": {
            "url": "https://www.a.example/v/1", "status": "requireUser",
            "requireUser": {"action": "verify", "url": "https://www.a.example/check"}}})));
        *fake.plugins.lock().unwrap() = Some(Arc::new({
            let readiness = Arc::clone(&readiness);
            move |request: &Request| match (request.method, request.path.as_str()) {
                (Method::Get, "/libraries/v/medias/m1/readiness") => {
                    ok(readiness.lock().unwrap().clone())
                }
                (Method::Put, "/sessions") => {
                    // The server solves the check: the media reads now.
                    *readiness.lock().unwrap() = json!({"state": "ready"});
                    let Some(Body::Json(sent)) = &request.body else {
                        return None;
                    };
                    let mut stored = sent.clone();
                    stored["stored"] = json!(5);
                    ok(stored)
                }
                _ => None,
            }
        }));
        let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
            .await
            .unwrap();
        let server = Arc::clone(&fake);
        copy.connect(async move { Ok::<_, Error>(server_api(server)) });
        until("connected", async || {
            copy.api().is_some() && copy.mirror().library("v").await.unwrap().is_some()
        })
        .await;

        let check = ReadyCheck::new(copy.clone(), "v", "m1", false, || {});
        let PlayReadiness::Choice(shown) = check.check().await else {
            panic!("a choice: {:?}", check.view());
        };
        let ChoiceAction::Verify { url, domain } = shown.options[0].action.clone() else {
            panic!("verify: {shown:?}");
        };
        assert!(shown.options[0].available);
        assert_eq!(
            (url.as_str(), domain.as_str()),
            ("https://www.a.example/check", "a.example")
        );

        // The browser passed it: its cookies and user agent make the session.
        let cookies = [BrowserCookie {
            name: "check".into(),
            value: "v".into(),
            domain: ".a.example".into(),
            path: "/".into(),
            secure: true,
            expires: None,
        }];
        let site = SiteCheck::of_url(&url).unwrap();
        assert_eq!(site.domain, domain);
        let session = site.session(&cookies, "Mozilla/5.0 Test").unwrap();
        assert_eq!(check.store_session(&session).await, PlayReadiness::Ready);
        let requests = fake.requests();
        let put = (requests.iter())
            .find(|r| r.method == Method::Put)
            .expect("stored");
        let Some(Body::Json(sent)) = &put.body else {
            panic!("a JSON body");
        };
        assert_eq!(sent["domain"], "a.example");
        assert_eq!(sent["userAgent"], "Mozilla/5.0 Test");
        assert_eq!(sent["cookies"][0]["name"], "check");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_read_s_409_reads_as_the_readiness() {
        let dir = TempDir::new();
        let mut virtual_library = sample_library("v");
        virtual_library.info["source"] = json!("virtual");
        let fake = FakeServer::new(vec![virtual_library]);
        *fake.plugins.lock().unwrap() = Some(Arc::new(|request: &Request| {
            (request.path == "/libraries/v/medias/m1/readiness").then(|| {
                Err(Error::from_status(
                    409,
                    Some(&request.path),
                    br#"{"state":"requireUser","request":{"url":"https://site.example/1",
                        "status":"requireUser","requireUser":{"action":"browser",
                        "url":"https://site.example/1"}}}"#,
                ))
            })
        }));
        let copy = ServerCopy::open(MirrorOptions::new(dir.0.join("mirror.db")), |_: &_| {})
            .await
            .unwrap();
        let server = Arc::clone(&fake);
        copy.connect(async move { Ok::<_, Error>(server_api(server)) });
        until("connected", async || {
            copy.mirror().library_api("v").is_some()
        })
        .await;
        let check = ReadyCheck::new(copy, "v", "m1", false, || {});
        let PlayReadiness::Choice(shown) = check.check().await else {
            panic!("a choice: {:?}", check.view());
        };
        assert_eq!(
            shown.options[0].action,
            ChoiceAction::OpenInBrowser {
                url: "https://site.example/1".into()
            }
        );
        // Prepare is not offered: nothing is sent.
        assert_eq!(check.prepare().await, PlayReadiness::Choice(shown));
    }
}
