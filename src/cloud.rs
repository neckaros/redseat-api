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

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::error::{Error, Result};
use crate::library::path_segment;
use crate::transport::{Request, Response, Transport};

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
}

/// A token for one server, signed by the cloud (TS `IToken`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerToken {
    pub token: String,
    /// Unix milliseconds.
    pub expires: i64,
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
        let request = Request::post("/api/auth/sign-in/social").json(serde_json::json!({
            "provider": "google",
            "idToken": { "token": id_token },
        }));
        let response = self
            .transport
            .request(request)
            .await
            .map_err(sign_in_error)?;

        #[derive(Deserialize)]
        struct SignInAnswer {
            token: Option<String>,
        }
        let answer: SignInAnswer = response.json()?;
        let token = answer
            .token
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::sign_in("Sign-in failed: no session token"))?;
        // The sign-in answer has no expiry: read the session back.
        self.get_session(&token)
            .await?
            .ok_or_else(|| Error::sign_in("Sign-in failed: the new session was not found"))
    }

    /// The session of `token`, extended by the cloud when it is more than a day old.
    /// `None` when the session expired or was revoked.
    pub async fn get_session(&self, token: &str) -> Result<Option<CloudSession>> {
        let request = Request::get("/api/auth/get-session").bearer(token);
        let response = match self.transport.request(request).await {
            Ok(response) => response,
            Err(Error::Unauthorized { .. }) => return Ok(None),
            Err(error) => return Err(error),
        };
        parse_session(token, &response)
    }

    /// Revokes the session on the cloud.
    pub async fn sign_out(&self, token: &str) -> Result<()> {
        let request = Request::post("/api/auth/sign-out")
            .bearer(token)
            .json(serde_json::json!({}));
        self.transport.request(request).await?;
        Ok(())
    }

    /// The servers of the user: owned, shared, and only saved.
    pub async fn list_servers(&self, session_token: &str) -> Result<Vec<CloudServer>> {
        self.get_json("/api/servers", session_token).await
    }

    /// One server.
    pub async fn get_server(&self, server_id: &str, session_token: &str) -> Result<CloudServer> {
        self.get_json(
            &format!("/api/servers/{}", path_segment(server_id)),
            session_token,
        )
        .await
    }

    /// A token for `server_id`, to send to that server as `Authorization: Bearer`.
    pub async fn fetch_server_token(
        &self,
        server_id: &str,
        session_token: &str,
    ) -> Result<ServerToken> {
        self.get_json(
            &format!("/servers/{}/token", path_segment(server_id)),
            session_token,
        )
        .await
    }

    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        session_token: &str,
    ) -> Result<T> {
        let response = self
            .transport
            .request(Request::get(path).bearer(session_token))
            .await?;
        response.json()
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
}
