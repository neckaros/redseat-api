use crate::cloud::{CloudServer, ServerDirect, ServerDirectAddresses};
use crate::transport::Method;

use super::{Address, Membership, Removal, Route, ServerOverview};

fn server() -> CloudServer {
    CloudServer {
        id: "srv".into(),
        name: Some("Home".into()),
        url: String::new(),
        port: Some(8443),
        local: None,
        direct: Some(ServerDirect {
            label: "abc".into(),
            zone: "redseat.direct".into(),
            port: 8443,
            addresses: ServerDirectAddresses {
                lan: vec!["192.168.1.10".into()],
                ipv4: Some("203.0.113.5".into()),
                ipv6: vec!["2a01:e0a::1".into()],
            },
            updated_at: 1_700_000_000_000,
        }),
        domain: Some("media.example.org".into()),
        member: Some(true),
        uid: Some("owner".into()),
    }
}

#[test]
fn the_user_is_owner_member_or_saved() {
    let server = server();
    assert_eq!(Membership::of(&server, "owner"), Membership::Owner);
    assert_eq!(Membership::of(&server, "guest"), Membership::Member);
    let saved = CloudServer {
        member: Some(false),
        uid: None,
        ..server
    };
    assert_eq!(Membership::of(&saved, "guest"), Membership::Saved);
    assert_eq!(Membership::Saved.label(), "Saved");
}

#[test]
fn the_overview_lists_what_the_cloud_knows() {
    let overview = ServerOverview::new(&server(), "owner");
    assert_eq!(overview.name, "Home");
    assert_eq!(overview.domain.as_deref(), Some("media.example.org:8443"));
    assert_eq!(
        overview.direct_host.as_deref(),
        Some("*.abc.redseat.direct:8443")
    );
    assert_eq!(
        overview.addresses,
        vec![
            Address {
                kind: "LAN",
                value: "192.168.1.10".into()
            },
            Address {
                kind: "IPv4",
                value: "203.0.113.5".into()
            },
            Address {
                kind: "IPv6",
                value: "2a01:e0a::1".into()
            },
        ]
    );
    assert_eq!(
        overview.reported(1_700_000_000_000 + 3 * 60_000).as_deref(),
        Some("3 minutes ago")
    );
    assert_eq!(overview.removal, Removal::Delete);

    // A server only saved: no name, nothing about its addresses.
    let saved = CloudServer {
        name: None,
        direct: None,
        domain: None,
        member: Some(false),
        uid: None,
        ..server()
    };
    let overview = ServerOverview::new(&saved, "guest");
    assert_eq!(overview.name, "srv");
    assert_eq!(overview.domain, None);
    assert_eq!(overview.direct_host, None);
    assert_eq!(overview.reported_at, None);
    assert!(overview.addresses.is_empty());
    assert_eq!(overview.removal, Removal::Remove);
}

#[test]
fn the_route_is_read_from_the_address_connected_to() {
    let server = server();
    assert_eq!(
        Route::of(&server, "https://192-168-1-10.abc.redseat.direct:8443"),
        Route::LocalNetwork
    );
    assert_eq!(
        Route::of(&server, "https://2a01-e0a--1.abc.redseat.direct:8443"),
        Route::Internet
    );
    assert_eq!(
        Route::of(&server, "https://media.example.org:8443"),
        Route::CustomDomain
    );
    assert_eq!(Route::of(&server, "http://localhost:8080"), Route::Other);
}

#[test]
fn only_deleting_asks_for_the_name() {
    assert!(Removal::Delete.confirmed(" Home", "Home "));
    assert!(!Removal::Delete.confirmed("Home", "Hom"));
    assert!(Removal::Leave.confirmed("Home", ""));
    assert_eq!(Removal::Delete.question("Home"), "Delete “Home”?");
    assert_eq!(
        Removal::Delete.name_prompt(" Home"),
        "Type “Home” to confirm"
    );
}

#[test]
fn a_removal_says_what_it_did_or_why_it_failed() {
    assert_eq!(Removal::Leave.done("Home"), "You left “Home”.");
    let refused = crate::Error::from_status(403, None, br#"{"message":"Not the owner"}"#);
    assert!(
        Removal::Delete
            .failure("Home", &refused)
            .starts_with("Couldn’t delete “Home”: ")
    );
    let offline = crate::Error::Network {
        message: "dns".into(),
        path: None,
    };
    assert_eq!(
        Removal::Remove.failure("Home", &offline),
        "Couldn’t remove “Home”: the Redseat cloud can’t be reached. Check your connection."
    );
}

#[test]
fn each_removal_has_its_cloud_call() {
    let delete = Removal::Delete.call("srv", "sess");
    assert_eq!(delete.request.method, Method::Delete);
    assert_eq!(delete.request.path, "/api/servers/srv");
    let leave = Removal::Leave.call("srv", "sess");
    assert_eq!(leave.request.path, "/servers/srv/saved");
    assert_eq!(
        Removal::Remove.call("srv", "sess").request.path,
        "/servers/srv/saved"
    );
}

#[cfg(feature = "mirror")]
mod connection {
    use std::sync::Arc;

    use crate::AuthorizedUrl;
    use crate::app::ServerCopy;
    use crate::error::Error;
    use crate::mirror::MirrorOptions;
    use crate::mirror::tests::{FakeServer, TempDir, sample_library, server_api, until};

    use super::super::{Connection, Route};
    use super::server;

    #[tokio::test]
    async fn the_connection_says_which_way_it_goes() {
        let dir = TempDir::new();
        let path = dir.0.join("server").join("mirror.db");
        let copy = ServerCopy::open(MirrorOptions::new(path), |_: &crate::app::Change| {})
            .await
            .unwrap();
        let server = server();
        assert_eq!(Connection::of(&server, &copy).status, "Not connected");

        let fake = FakeServer::new(vec![sample_library("photos")]);
        let api = Arc::clone(&fake);
        copy.connect(async move { Ok::<_, Error>(server_api(api)) });
        until("connected", async || {
            Connection::of(&server, &copy).connected
        })
        .await;
        copy.set_base(AuthorizedUrl {
            url: "https://192-168-1-10.abc.redseat.direct:8443".into(),
            token: "t".into(),
            expires: i64::MAX,
        });
        let connection = Connection::of(&server, &copy);
        assert_eq!(connection.route, Some(Route::LocalNetwork));
        // The route has its own row: the status does not repeat it.
        assert_eq!(connection.status, "Connected");
    }
}
