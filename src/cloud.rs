//! The Redseat cloud (`https://www.redseat.cloud`): sign-in and the control plane.
//!
//! - Sign-in, session check and sign-out: port of the mobile app's
//!   `packages/core/src/services/auth.ts` (better-auth, `/api/auth/*`).
//! - Control plane: port of `@redseat/api-http` `control-plane.ts` (server list, server
//!   token).
//!
//! The cloud session token is sent as `Authorization: Bearer` to the cloud only, never
//! to a Redseat server. Servers get the short-lived [`ServerToken`] instead.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::call::Call;
use crate::error::{Error, Result};
use crate::transport::{Response, Transport};

/// Default cloud address.
pub const DEFAULT_CLOUD_URL: &str = "https://www.redseat.cloud";

/// The signed-in user, as the cloud knows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudUser {
    /// The user id. Firebase uid for accounts created before better-auth: Redseat
    /// servers key on it.
    pub id: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub image: Option<String>,
}

/// A cloud session. Sessions last 30 days and the cloud extends them when used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudSession {
    /// Sent as `Authorization: Bearer` to the cloud. Keep it like a password.
    pub token: String,
    /// Unix milliseconds.
    pub expires_at: i64,
    pub user: CloudUser,
}

/// Addresses a server reported for direct HTTPS (TS `IServerDirectAddresses`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerDirectAddresses {
    #[serde(default)]
    pub lan: Vec<String>,
    pub ipv4: Option<String>,
    #[serde(default)]
    pub ipv6: Vec<String>,
}

/// Direct HTTPS access to a server, given by the cloud only to users with access
/// (TS `IServerDirect`). URLs are `https://<ip-encoded>.<label>.<zone>:<port>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerDirect {
    pub label: String,
    pub zone: String,
    pub port: u16,
    #[serde(default)]
    pub addresses: ServerDirectAddresses,
    /// Unix milliseconds.
    #[serde(default)]
    pub updated_at: i64,
}

/// A server of the user's list (TS `IServer`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudServer {
    pub id: String,
    pub name: Option<String>,
    /// The custom domain, or empty: there is no fixed public name otherwise.
    #[serde(default)]
    pub url: String,
    /// With `domain`: its public port (absent means 443).
    pub port: Option<u16>,
    pub local: Option<String>,
    pub direct: Option<ServerDirect>,
    /// Custom domain served over HTTPS by the server's own reverse proxy.
    pub domain: Option<String>,
    /// Owner or member. `Some(false)`: the server is only saved in the list.
    pub member: Option<bool>,
    /// The id of the user who registered it. The cloud gives it only to that user.
    #[serde(default)]
    pub uid: Option<String>,
}

impl CloudServer {
    /// Whether `user_id` registered the server: only they may delete it
    /// ([`CloudClient::delete_server`]).
    pub fn owned_by(&self, user_id: &str) -> bool {
        self.uid.as_deref().is_some_and(|uid| uid == user_id)
    }
}

/// A token for one server, signed by the cloud (TS `IToken`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerToken {
    pub token: String,
    /// Unix milliseconds.
    pub expires: i64,
}

impl ServerToken {
    /// Whether the token expires within `margin` of `now` (Unix milliseconds): time to
    /// get a new one. [`crate::RedseatClient`] does with
    /// [`crate::client::DEFAULT_REFRESH_THRESHOLD`].
    pub fn expires_within(&self, now: i64, margin: Duration) -> bool {
        let margin = i64::try_from(margin.as_millis()).unwrap_or(i64::MAX);
        now >= self.expires.saturating_sub(margin)
    }
}

/// The user's page parsers, kept in their account: what the browsers of their apps read a
/// site's pages with (`app::page_capture::PageParsers`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct StoredPageParsers {
    /// Raised by each change; 0 when none was ever saved.
    pub version: i64,
    /// In the browser extension's format.
    pub parsers: Vec<serde_json::Value>,
}

/// A tab to pin in the browser of a library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabToPin {
    /// The ids of the server and of its library.
    pub server: String,
    pub library: String,
    /// An `http` or `https` address.
    pub url: String,
    /// The page's title, empty when it has none. The cloud cuts a very long one.
    #[serde(default)]
    pub title: String,
}

/// A tab the user pinned in the browser of a library, kept in their account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedTab {
    pub id: String,
    #[serde(flatten)]
    pub tab: TabToPin,
}

/// What a device is, for its icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum DeviceKind {
    Tv,
    Phone,
    Tablet,
    Computer,
    /// One a newer app names.
    #[serde(other)]
    Unknown,
}

/// What an app tells the cloud of the device it runs on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// The device's own name (its model, the computer's). Only its first one: the user may
    /// have renamed it since.
    pub name: String,
    pub kind: DeviceKind,
    /// `windows`, `macos`, `linux`, `ios`, `android`.
    pub platform: String,
    /// The app's version.
    pub version: String,
    /// The device's public key (`redseat_crypto::device`), base64url.
    pub key: String,
}

/// Where the user is signed in: an app that said what its device is ([`DeviceInfo`]), or
/// a session known by its browser at most (the web site, an older app).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: String,
    pub name: Option<String>,
    pub kind: Option<DeviceKind>,
    pub platform: Option<String>,
    pub version: Option<String>,
    pub key: Option<String>,
    /// Without a `name`: "Chrome", "Windows".
    pub browser: Option<String>,
    pub os: Option<String>,
    /// Unix milliseconds.
    pub signed_in: i64,
    /// Unix milliseconds. A session without a name says it to the day.
    pub last_used: i64,
    /// The one that asked.
    #[serde(default)]
    pub current: bool,
}

/// Client of the Redseat cloud. Cheap to clone.
#[derive(Clone)]
pub struct CloudClient {
    transport: Arc<dyn Transport>,
}

impl std::fmt::Debug for CloudClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudClient").finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct BetterAuthUser {
    id: String,
    email: Option<String>,
    name: Option<String>,
    image: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BetterAuthSessionInfo {
    expires_at: String,
}

#[derive(Deserialize)]
struct BetterAuthSession {
    session: Option<BetterAuthSessionInfo>,
    user: Option<BetterAuthUser>,
}

impl CloudClient {
    /// A client that reaches the cloud through `transport`, whose base URL is the cloud.
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        CloudClient { transport }
    }

    /// A client of [`DEFAULT_CLOUD_URL`] over HTTP.
    #[cfg(feature = "http")]
    pub fn http() -> Result<Self> {
        Self::http_with_url(DEFAULT_CLOUD_URL)
    }

    /// A client of the cloud at `base_url` over HTTP.
    #[cfg(feature = "http")]
    pub fn http_with_url(base_url: &str) -> Result<Self> {
        Ok(Self::new(Arc::new(crate::http::HttpTransport::new(
            base_url,
        )?)))
    }

    /// Exchanges a Google ID token for a cloud session. The token's audience must be one
    /// of the cloud's Google clients (web, TV or desktop).
    pub async fn sign_in_with_google_id_token(&self, id_token: &str) -> Result<CloudSession> {
        let read_session = self
            .run(calls::sign_in_with_google_id_token(id_token))
            .await?;
        self.run(read_session).await
    }

    /// The session of `token`, extended by the cloud when it is more than a day old.
    /// `None` when the session expired or was revoked.
    pub async fn get_session(&self, token: &str) -> Result<Option<CloudSession>> {
        self.run(calls::get_session(token)).await
    }

    /// Revokes the session on the cloud.
    pub async fn sign_out(&self, token: &str) -> Result<()> {
        self.run(calls::sign_out(token)).await
    }

    /// The servers of the user: owned, shared, and only saved.
    pub async fn list_servers(&self, session_token: &str) -> Result<Vec<CloudServer>> {
        self.run(calls::list_servers(session_token)).await
    }

    /// One server.
    pub async fn get_server(&self, server_id: &str, session_token: &str) -> Result<CloudServer> {
        self.run(calls::get_server(server_id, session_token)).await
    }

    /// A token for `server_id`, to send to that server as `Authorization: Bearer`.
    pub async fn fetch_server_token(
        &self,
        server_id: &str,
        session_token: &str,
    ) -> Result<ServerToken> {
        self.run(calls::fetch_server_token(server_id, session_token))
            .await
    }

    /// Takes `server_id` out of the user's servers: a member leaves it, a saved one is
    /// forgotten. The server itself stays registered.
    pub async fn remove_saved_server(&self, server_id: &str, session_token: &str) -> Result<()> {
        self.run(calls::remove_saved_server(server_id, session_token))
            .await
    }

    /// Unregisters `server_id` from the cloud, for every user it is shared with. Only
    /// its owner may ([`CloudServer::owned_by`]); the media on the server stays.
    pub async fn delete_server(&self, server_id: &str, session_token: &str) -> Result<()> {
        self.run(calls::delete_server(server_id, session_token))
            .await
    }

    /// The user's page parsers. `NotFound` from a cloud that doesn't keep them.
    pub async fn page_parsers(&self, session_token: &str) -> Result<StoredPageParsers> {
        self.run(calls::page_parsers(session_token)).await
    }

    /// Replaces the user's page parsers, `version` being the one read before the change.
    /// Their new version; `None`, nothing changed, when another device changed them since:
    /// read them again.
    pub async fn save_page_parsers(
        &self,
        stored: &StoredPageParsers,
        session_token: &str,
    ) -> Result<Option<i64>> {
        self.run(calls::save_page_parsers(stored, session_token))
            .await
    }

    /// The tabs the user pinned, in all their libraries, the first pinned first.
    /// `NotFound` from a cloud that doesn't keep them.
    pub async fn pinned_tabs(&self, session_token: &str) -> Result<Vec<PinnedTab>> {
        self.run(calls::pinned_tabs(session_token)).await
    }

    /// Pins `tab` and gives its id: the one it has when its address is pinned in that
    /// library already, which takes the new title.
    pub async fn pin_tab(&self, tab: &TabToPin, session_token: &str) -> Result<String> {
        self.run(calls::pin_tab(tab, session_token)).await
    }

    /// Unpins the tab `id`, on all the user's devices; no error when it isn't pinned.
    pub async fn unpin_tab(&self, id: &str, session_token: &str) -> Result<()> {
        self.run(calls::unpin_tab(id, session_token)).await
    }

    /// Where the user is signed in, the last used first. `NotFound` from a cloud that
    /// doesn't tell.
    pub async fn devices(&self, session_token: &str) -> Result<Vec<Device>> {
        self.run(calls::devices(session_token)).await
    }

    /// Says what the device of this session is, and gives its name: the one it has, or
    /// `info`'s the first time. An older session of the user with the same key ends.
    pub async fn register_device(&self, info: &DeviceInfo, session_token: &str) -> Result<String> {
        self.run(calls::register_device(info, session_token)).await
    }

    /// Renames the user's device `id`. `NotFound` when it is signed out, or never said
    /// what it is.
    pub async fn rename_device(&self, id: &str, name: &str, session_token: &str) -> Result<()> {
        self.run(calls::rename_device(id, name, session_token))
            .await
    }

    /// Ends the session of the user's device `id`; no error when it has. A server token it
    /// already has works until it expires.
    pub async fn sign_out_device(&self, id: &str, session_token: &str) -> Result<()> {
        self.run(calls::sign_out_device(id, session_token)).await
    }

    /// Runs `call` (one of [`calls`]): sends its request to the cloud and reads the
    /// answer.
    pub async fn run<T>(&self, call: Call<T>) -> Result<T> {
        let (request, read) = call.into_parts();
        read(self.transport.request(request).await)
    }
}

/// The cloud calls of [`CloudClient`] as [`Call`]s, for a host that sends requests
/// itself. Their requests carry the session token given, as `Authorization: Bearer`.
pub mod calls {
    use serde::Deserialize;

    use super::{
        CloudServer, CloudSession, Device, DeviceInfo, PinnedTab, ServerToken, StoredPageParsers,
        TabToPin, parse_session, sign_in_error,
    };
    use crate::call::Call;
    use crate::error::{Error, Result};
    use crate::library::path_segment;
    use crate::transport::{Request, Response};

    /// The first step of [`super::CloudClient::sign_in_with_google_id_token`]: the
    /// exchange of the Google ID token. Its answer is the second step, the call that
    /// reads the new session back (the exchange gives no expiry).
    pub fn sign_in_with_google_id_token(id_token: &str) -> Call<Call<CloudSession>> {
        let request = Request::post("/api/auth/sign-in/social").json(serde_json::json!({
            "provider": "google",
            "idToken": { "token": id_token },
        }));
        Call::new(request, |result| {
            #[derive(Deserialize)]
            struct SignInAnswer {
                token: Option<String>,
            }
            let answer: SignInAnswer = result.map_err(sign_in_error)?.json()?;
            let token = answer
                .token
                .filter(|t| !t.is_empty())
                .ok_or_else(|| Error::sign_in("Sign-in failed: no session token"))?;
            Ok(get_session(&token).map(|session| {
                session
                    .ok_or_else(|| Error::sign_in("Sign-in failed: the new session was not found"))
            }))
        })
    }

    /// [`super::CloudClient::get_session`]: `None` when the cloud refuses the token.
    pub fn get_session(token: &str) -> Call<Option<CloudSession>> {
        let request = Request::get("/api/auth/get-session").bearer(token);
        let token = token.to_owned();
        Call::new(request, move |result: Result<Response>| match result {
            Ok(response) => parse_session(&token, &response),
            Err(Error::Unauthorized { .. }) => Ok(None),
            Err(error) => Err(error),
        })
    }

    /// [`super::CloudClient::sign_out`].
    pub fn sign_out(token: &str) -> Call<()> {
        let request = Request::post("/api/auth/sign-out")
            .bearer(token)
            .json(serde_json::json!({}));
        Call::empty(request)
    }

    /// [`super::CloudClient::list_servers`].
    pub fn list_servers(session_token: &str) -> Call<Vec<CloudServer>> {
        Call::json(Request::get("/api/servers").bearer(session_token))
    }

    /// [`super::CloudClient::get_server`].
    pub fn get_server(server_id: &str, session_token: &str) -> Call<CloudServer> {
        let path = format!("/api/servers/{}", path_segment(server_id));
        Call::json(Request::get(path).bearer(session_token))
    }

    /// [`super::CloudClient::fetch_server_token`]: a token for `server_id`.
    pub fn fetch_server_token(server_id: &str, session_token: &str) -> Call<ServerToken> {
        let path = format!("/servers/{}/token", path_segment(server_id));
        Call::json(Request::get(path).bearer(session_token))
    }

    /// [`super::CloudClient::remove_saved_server`].
    pub fn remove_saved_server(server_id: &str, session_token: &str) -> Call<()> {
        let path = format!("/servers/{}/saved", path_segment(server_id));
        Call::empty(Request::delete(path).bearer(session_token))
    }

    /// [`super::CloudClient::delete_server`].
    pub fn delete_server(server_id: &str, session_token: &str) -> Call<()> {
        let path = format!("/api/servers/{}", path_segment(server_id));
        Call::empty(Request::delete(path).bearer(session_token))
    }

    /// [`super::CloudClient::page_parsers`].
    pub fn page_parsers(session_token: &str) -> Call<StoredPageParsers> {
        Call::json(Request::get("/api/page-parsers").bearer(session_token))
    }

    /// [`super::CloudClient::save_page_parsers`]: the new version, `None` when they were
    /// changed since `stored.version`.
    pub fn save_page_parsers(stored: &StoredPageParsers, session_token: &str) -> Call<Option<i64>> {
        #[derive(Deserialize)]
        struct Saved {
            version: i64,
        }
        let request = Request::put("/api/page-parsers")
            .bearer(session_token)
            .json(serde_json::json!(stored));
        Call::new(request, |result: Result<Response>| match result {
            Ok(response) => Ok(Some(response.json::<Saved>()?.version)),
            Err(error) if error.status() == Some(409) => Ok(None),
            Err(error) => Err(error),
        })
    }

    /// [`super::CloudClient::pinned_tabs`].
    pub fn pinned_tabs(session_token: &str) -> Call<Vec<PinnedTab>> {
        #[derive(Deserialize)]
        struct Pinned {
            tabs: Vec<PinnedTab>,
        }
        let request = Request::get("/api/pinned-tabs").bearer(session_token);
        Call::new(request, |result: Result<Response>| {
            Ok(result?.json::<Pinned>()?.tabs)
        })
    }

    /// [`super::CloudClient::pin_tab`].
    pub fn pin_tab(tab: &TabToPin, session_token: &str) -> Call<String> {
        #[derive(Deserialize)]
        struct Pinned {
            id: String,
        }
        let request = Request::post("/api/pinned-tabs")
            .bearer(session_token)
            .json(serde_json::json!(tab));
        Call::new(request, |result: Result<Response>| {
            Ok(result?.json::<Pinned>()?.id)
        })
    }

    /// [`super::CloudClient::unpin_tab`].
    pub fn unpin_tab(id: &str, session_token: &str) -> Call<()> {
        let path = format!("/api/pinned-tabs/{}", path_segment(id));
        Call::empty(Request::delete(path).bearer(session_token))
    }

    /// [`super::CloudClient::devices`].
    pub fn devices(session_token: &str) -> Call<Vec<Device>> {
        #[derive(Deserialize)]
        struct Devices {
            devices: Vec<Device>,
        }
        let request = Request::get("/api/devices").bearer(session_token);
        Call::new(request, |result: Result<Response>| {
            Ok(result?.json::<Devices>()?.devices)
        })
    }

    /// [`super::CloudClient::register_device`].
    pub fn register_device(info: &DeviceInfo, session_token: &str) -> Call<String> {
        #[derive(Deserialize)]
        struct Registered {
            name: String,
        }
        let request = Request::put("/api/devices")
            .bearer(session_token)
            .json(serde_json::json!(info));
        Call::new(request, |result: Result<Response>| {
            Ok(result?.json::<Registered>()?.name)
        })
    }

    /// [`super::CloudClient::rename_device`].
    pub fn rename_device(id: &str, name: &str, session_token: &str) -> Call<()> {
        let request = Request::patch(format!("/api/devices/{}", path_segment(id)))
            .bearer(session_token)
            .json(serde_json::json!({ "name": name }));
        Call::empty(request)
    }

    /// [`super::CloudClient::sign_out_device`].
    pub fn sign_out_device(id: &str, session_token: &str) -> Call<()> {
        let path = format!("/api/devices/{}", path_segment(id));
        Call::empty(Request::delete(path).bearer(session_token))
    }
}

/// Refusals of the sign-in are sign-in errors; network problems stay what they are.
fn sign_in_error(error: Error) -> Error {
    match error {
        Error::Unauthorized { message, .. }
        | Error::Forbidden { message, .. }
        | Error::Transport { message, .. } => Error::sign_in(format!("Sign-in failed: {message}")),
        other => other,
    }
}

fn parse_session(token: &str, response: &Response) -> Result<Option<CloudSession>> {
    let body: Option<BetterAuthSession> = response.json()?;
    let Some(BetterAuthSession {
        session: Some(session),
        user: Some(user),
    }) = body
    else {
        return Ok(None);
    };
    if user.id.is_empty() {
        return Ok(None);
    }
    let expires_at = OffsetDateTime::parse(&session.expires_at, &Rfc3339)
        .map_err(|e| Error::malformed(format!("session expiry: {e}"), None))?;
    Ok(Some(CloudSession {
        token: token.to_owned(),
        expires_at: (expires_at.unix_timestamp_nanos() / 1_000_000) as i64,
        user: CloudUser {
            id: user.id,
            email: user.email.filter(|s| !s.is_empty()),
            name: user.name.filter(|s| !s.is_empty()),
            image: user.image.filter(|s| !s.is_empty()),
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::FakeTransport;
    use crate::transport::{Body, Method};

    fn session_json() -> serde_json::Value {
        serde_json::json!({
            "session": {"expiresAt": "2027-01-01T00:00:00.000Z", "token": "ignored"},
            "user": {"id": "uid1", "email": "a@b.c", "name": "Ann", "image": null}
        })
    }

    #[tokio::test]
    async fn signs_in_with_a_google_id_token() {
        let fake = FakeTransport::new(|request| match request.path.as_str() {
            "/api/auth/sign-in/social" => Ok(FakeTransport::json(
                serde_json::json!({"token": "sess1", "redirect": false}),
            )),
            "/api/auth/get-session" => Ok(FakeTransport::json(session_json())),
            other => panic!("unexpected {other}"),
        });
        let cloud = CloudClient::new(fake.clone());
        let session = cloud.sign_in_with_google_id_token("gid").await.unwrap();

        assert_eq!(session.token, "sess1");
        assert_eq!(session.expires_at, 1_798_761_600_000);
        assert_eq!(session.user.id, "uid1");
        assert_eq!(session.user.email.as_deref(), Some("a@b.c"));
        assert_eq!(session.user.image, None);

        let requests = fake.requests();
        assert_eq!(requests[0].method, Method::Post);
        assert_eq!(
            requests[0].body,
            Some(Body::Json(serde_json::json!({
                "provider": "google",
                "idToken": {"token": "gid"}
            })))
        );
        assert!(
            requests[1]
                .headers
                .contains(&("Authorization".into(), "Bearer sess1".into()))
        );
    }

    #[tokio::test]
    async fn a_refused_sign_in_is_a_sign_in_error() {
        let fake = FakeTransport::new(|_| {
            Err(Error::from_status(
                401,
                None,
                br#"{"message":"Invalid token"}"#,
            ))
        });
        let error = CloudClient::new(fake)
            .sign_in_with_google_id_token("gid")
            .await
            .unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::SignIn);
        assert_eq!(error.to_string(), "Sign-in failed: Invalid token");
    }

    #[tokio::test]
    async fn a_registered_device_gets_the_name_it_has() {
        let fake = FakeTransport::new(|request| {
            assert_eq!(
                (request.method, request.path.as_str()),
                (Method::Put, "/api/devices")
            );
            Ok(FakeTransport::json(
                serde_json::json!({"id": "me", "name": "Office"}),
            ))
        });
        let info = DeviceInfo {
            name: "DESK".into(),
            kind: DeviceKind::Computer,
            platform: "windows".into(),
            version: "1".into(),
            key: "k".into(),
        };
        let name = CloudClient::new(fake).register_device(&info, "sess").await;
        assert_eq!(name.unwrap(), "Office");
    }

    #[tokio::test]
    async fn an_expired_session_is_none() {
        let fake = FakeTransport::new(|_| Err(Error::from_status(401, None, b"")));
        let cloud = CloudClient::new(fake);
        assert_eq!(cloud.get_session("old").await.unwrap(), None);

        let fake = FakeTransport::new(|_| Ok(FakeTransport::json(serde_json::Value::Null)));
        assert_eq!(
            CloudClient::new(fake).get_session("old").await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn lists_servers_and_fetches_tokens() {
        let fake = FakeTransport::new(|request| match request.path.as_str() {
            "/api/servers" => Ok(FakeTransport::json(serde_json::json!([{
                "id": "srv1", "name": "Home", "url": "", "member": true, "uid": "x", "token": "secret",
                "direct": {"label": "abc", "zone": "redseat.direct", "port": 8443,
                           "addresses": {"lan": ["192.168.1.10"], "ipv6": []}, "updatedAt": 1}
            }]))),
            "/servers/srv1/token" => Ok(FakeTransport::json(
                serde_json::json!({"status": "OK", "token": "jwt", "expires": 123}),
            )),
            other => panic!("unexpected {other}"),
        });
        let cloud = CloudClient::new(fake);
        let servers = cloud.list_servers("sess").await.unwrap();
        assert_eq!(servers[0].id, "srv1");
        assert!(servers[0].owned_by("x"));
        assert!(!servers[0].owned_by("someone"));
        let direct = servers[0].direct.as_ref().unwrap();
        assert_eq!(direct.addresses.lan, vec!["192.168.1.10"]);
        assert_eq!(direct.addresses.ipv4, None);

        let token = cloud.fetch_server_token("srv1", "sess").await.unwrap();
        assert_eq!(
            token,
            ServerToken {
                token: "jwt".into(),
                expires: 123
            }
        );
    }

    #[tokio::test]
    async fn leaves_and_deletes_servers() {
        let fake = FakeTransport::new(|_| {
            Ok(FakeTransport::json(
                serde_json::json!({"status": "OK", "id": "a b"}),
            ))
        });
        let cloud = CloudClient::new(fake.clone());
        cloud.remove_saved_server("a b", "sess").await.unwrap();
        cloud.delete_server("a b", "sess").await.unwrap();

        let requests = fake.requests();
        assert_eq!(requests[0].method, Method::Delete);
        assert_eq!(requests[0].path, "/servers/a%20b/saved");
        assert_eq!(requests[1].method, Method::Delete);
        assert_eq!(requests[1].path, "/api/servers/a%20b");
        assert!(
            requests[1]
                .headers
                .contains(&("Authorization".into(), "Bearer sess".into()))
        );
    }

    fn answer(status: u16, body: serde_json::Value) -> Response {
        Response {
            status,
            headers: Vec::new(),
            body: body.to_string().into_bytes(),
        }
    }

    #[test]
    fn signs_in_step_by_step_without_a_transport() {
        let exchange = calls::sign_in_with_google_id_token("gid");
        assert_eq!(exchange.request.method, Method::Post);
        assert_eq!(exchange.request.path, "/api/auth/sign-in/social");
        assert_eq!(
            exchange.request.body,
            Some(Body::Json(serde_json::json!({
                "provider": "google",
                "idToken": {"token": "gid"}
            })))
        );

        let read_back = exchange
            .parse(answer(200, serde_json::json!({"token": "sess1"})))
            .unwrap();
        assert_eq!(read_back.request.path, "/api/auth/get-session");
        assert!(
            read_back
                .request
                .headers
                .contains(&("Authorization".into(), "Bearer sess1".into()))
        );
        let session = read_back.parse(answer(200, session_json())).unwrap();
        assert_eq!(session.token, "sess1");
        assert_eq!(session.user.id, "uid1");

        // A refused exchange is a sign-in error, an unknown new session too.
        let refused = exchange
            .parse(answer(401, serde_json::json!({"message": "Invalid token"})))
            .unwrap_err();
        assert_eq!(refused.kind(), crate::ErrorKind::SignIn);
        assert_eq!(refused.to_string(), "Sign-in failed: Invalid token");
        let missing = read_back.parse(answer(401, serde_json::Value::Null));
        assert_eq!(missing.unwrap_err().kind(), crate::ErrorKind::SignIn);

        // The server token, then when to get a new one.
        let call = calls::fetch_server_token("srv 1", "sess1");
        assert_eq!(call.request.path, "/servers/srv%201/token");
        let token = call
            .parse(answer(
                200,
                serde_json::json!({"token": "jwt", "expires": 10_000}),
            ))
            .unwrap();
        let margin = Duration::from_secs(5);
        assert!(!token.expires_within(4_999, margin));
        assert!(token.expires_within(5_000, margin));
        assert_eq!(
            calls::get_session("old")
                .parse(answer(401, serde_json::Value::Null))
                .unwrap(),
            None
        );
    }
}
