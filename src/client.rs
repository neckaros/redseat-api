//! `RedseatClient`: authenticated requests to one server, with the server token
//! refreshed before it expires. Port of `@redseat/api` `client.ts`.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::StreamExt;
use serde::de::DeserializeOwned;

use crate::call::Call;
use crate::cloud::{CloudClient, ServerToken};
use crate::error::{Error, Result};
use crate::events::ServerEvent;
use crate::transport::{
    BoxStream, EventRequest, MaybeSend, RawEventStream, Request, Response, StreamBody, Transport,
};

/// Default margin before expiry at which the server token is refreshed (5 minutes).
pub const DEFAULT_REFRESH_THRESHOLD: Duration = Duration::from_secs(5 * 60);

/// Gives fresh tokens for a server. [`CloudTokenSource`] asks the cloud.
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
pub trait ServerTokenSource: MaybeSend {
    async fn server_token(&self, server_id: &str) -> Result<ServerToken>;
}

/// Server tokens from the cloud, for a signed-in user.
pub struct CloudTokenSource {
    cloud: CloudClient,
    session_token: Mutex<String>,
}

impl CloudTokenSource {
    pub fn new(cloud: CloudClient, session_token: impl Into<String>) -> Self {
        CloudTokenSource {
            cloud,
            session_token: Mutex::new(session_token.into()),
        }
    }

    /// Replaces the cloud session token, after the user signed in again.
    pub fn set_session_token(&self, session_token: impl Into<String>) {
        *self
            .session_token
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = session_token.into();
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl ServerTokenSource for CloudTokenSource {
    async fn server_token(&self, server_id: &str) -> Result<ServerToken> {
        let session_token = self
            .session_token
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        self.cloud
            .fetch_server_token(server_id, &session_token)
            .await
    }
}

/// How to build a [`RedseatClient`].
pub struct ClientOptions {
    /// How to reach the server.
    pub transport: Arc<dyn Transport>,
    /// The server, for token refresh. Without it (or without `token_source`), the
    /// client uses the token given with [`RedseatClient::set_token`] until it is refused.
    pub server_id: Option<String>,
    pub token_source: Option<Arc<dyn ServerTokenSource>>,
    /// How long before expiry the token is refreshed.
    pub refresh_threshold: Duration,
}

impl ClientOptions {
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        ClientOptions {
            transport,
            server_id: None,
            token_source: None,
            refresh_threshold: DEFAULT_REFRESH_THRESHOLD,
        }
    }

    /// Refresh tokens of `server_id` with `source`.
    pub fn with_token_source(
        mut self,
        server_id: impl Into<String>,
        source: Arc<dyn ServerTokenSource>,
    ) -> Self {
        self.server_id = Some(server_id.into());
        self.token_source = Some(source);
        self
    }
}

/// Options of [`RedseatClient::subscribe_events`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventOptions {
    /// Only events of these libraries (the server filters). Empty: all.
    pub libraries: Vec<String>,
}

/// Typed server events. Each item is an event, or an error for an event that could not
/// be read (the stream goes on) or for a broken connection (the stream ends).
pub type ServerEventStream = BoxStream<Result<ServerEvent>>;

/// A server URL with the token that opens it, for code that fetches the file itself
/// (a video player, a browser). Send the token in a header with
/// [`Self::authorization`], or in the URL with [`Self::with_token_query`] when the
/// fetcher cannot set headers. The token expires at [`Self::expires`]: ask for a new
/// URL before then.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthorizedUrl {
    /// The URL, without the token.
    pub url: String,
    /// The server token.
    pub token: String,
    /// When the token expires, in Unix milliseconds.
    pub expires: i64,
}

impl AuthorizedUrl {
    /// The `Authorization` header value: `Bearer <token>`.
    pub fn authorization(&self) -> String {
        format!("Bearer {}", self.token)
    }

    /// The URL with the token in its `token` query parameter, which the server also
    /// reads.
    pub fn with_token_query(&self) -> String {
        match url::Url::parse(&self.url) {
            Ok(mut url) => {
                url.query_pairs_mut().append_pair("token", &self.token);
                url.into()
            }
            // Built by `authorized_url` from a parsed URL: cannot happen.
            Err(_) => self.url.clone(),
        }
    }
}

impl std::fmt::Debug for AuthorizedUrl {
    // Never print the token.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorizedUrl")
            .field("url", &self.url)
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

/// Client of one Redseat server. Cheap to clone; clones share the token.
#[derive(Clone)]
pub struct RedseatClient {
    inner: Arc<Inner>,
}

struct Inner {
    transport: Arc<dyn Transport>,
    server_id: Option<String>,
    token_source: Option<Arc<dyn ServerTokenSource>>,
    refresh_threshold: Duration,
    token: Mutex<Option<ServerToken>>,
    refreshing: futures_util::lock::Mutex<()>,
}

impl std::fmt::Debug for RedseatClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedseatClient")
            .field("server_id", &self.inner.server_id)
            .finish_non_exhaustive()
    }
}

static CLOCK: std::sync::OnceLock<fn() -> i64> = std::sync::OnceLock::new();

/// Gives the crate its clock, in Unix milliseconds. Only the first call counts.
///
/// Needed on `wasm32` without the `js` feature, where the crate has no clock of its
/// own (Expo's Exact gives its own). Without it, the time is 0 there: a server token
/// is refreshed only after a 401, and the mirror's repair sync removes no stale items
/// and reports `Synced(0)`. On other builds the clock replaces the system one.
pub fn set_clock(now_ms: fn() -> i64) {
    let _ = CLOCK.set(now_ms);
}

/// Now, in Unix milliseconds: the clock of [`set_clock`], else the system's.
pub(crate) fn now_ms() -> i64 {
    match CLOCK.get() {
        Some(clock) => clock(),
        None => system_ms(),
    }
}

#[cfg(any(not(target_arch = "wasm32"), feature = "js"))]
fn system_ms() -> i64 {
    #[cfg(not(target_arch = "wasm32"))]
    use std::time::{SystemTime, UNIX_EPOCH};
    #[cfg(target_arch = "wasm32")]
    use web_time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// No clock on wasm without `js`: see [`set_clock`].
#[cfg(all(target_arch = "wasm32", not(feature = "js")))]
fn system_ms() -> i64 {
    0
}

impl RedseatClient {
    pub fn new(options: ClientOptions) -> Self {
        RedseatClient {
            inner: Arc::new(Inner {
                transport: options.transport,
                server_id: options.server_id,
                token_source: options.token_source,
                refresh_threshold: options.refresh_threshold,
                token: Mutex::new(None),
                refreshing: futures_util::lock::Mutex::new(()),
            }),
        }
    }

    /// Connects to `server` over HTTP: picks its best address (see
    /// [`crate::http::HttpTransport::connect`]) and gets server tokens from the cloud
    /// with the user's session.
    #[cfg(feature = "http")]
    pub async fn connect_http(
        server: &crate::cloud::CloudServer,
        cloud: CloudClient,
        session_token: impl Into<String>,
        connect: crate::http::ConnectOptions,
    ) -> Result<Self> {
        let source = Arc::new(CloudTokenSource::new(cloud, session_token));
        Self::connect_http_with(server, source, connect).await
    }

    /// [`Self::connect_http`] with server tokens from `source`: one shared by every
    /// server, such as the account's (`app::account::Account::token_source`),
    /// so a new sign-in reaches the connections already open.
    #[cfg(feature = "http")]
    pub async fn connect_http_with(
        server: &crate::cloud::CloudServer,
        source: Arc<dyn ServerTokenSource>,
        connect: crate::http::ConnectOptions,
    ) -> Result<Self> {
        let transport = crate::http::HttpTransport::connect(server, connect).await?;
        Ok(Self::new(
            ClientOptions::new(Arc::new(transport)).with_token_source(server.id.clone(), source),
        ))
    }

    /// The server this client refreshes tokens for.
    pub fn server_id(&self) -> Option<&str> {
        self.inner.server_id.as_deref()
    }

    /// The transport.
    pub fn transport(&self) -> &Arc<dyn Transport> {
        &self.inner.transport
    }

    /// Sets the server token, for example one the app kept from a previous run.
    pub fn set_token(&self, token: ServerToken) {
        *self.lock_token() = Some(token);
    }

    /// The current server token, refreshed first when it expires soon.
    pub async fn valid_token(&self) -> Result<ServerToken> {
        self.ensure_valid_token().await?;
        self.current_token().ok_or_else(|| Error::Unauthorized {
            message: "not authenticated: no server token".to_owned(),
            status: None,
            path: None,
        })
    }

    /// Gets a new server token at once: the server refused the current one on a request
    /// made outside this client (a file download with [`Self::authorized_url`]'s token).
    /// Concurrent callers share one refresh.
    pub async fn renew_token(&self) -> Result<ServerToken> {
        self.refresh_token(self.current_token().map(|t| t.token))
            .await
    }

    /// Like [`Self::renew_token`] for a request made with the token `refused`, unless
    /// the current token is another one already: several refused together get one new
    /// token.
    #[cfg(all(feature = "app", feature = "mirror", not(target_arch = "wasm32")))]
    pub(crate) async fn renew_refused(&self, refused: String) -> Result<ServerToken> {
        self.refresh_token(Some(refused)).await
    }

    /// The absolute URL of `path` with `query`, and a valid token to open it. Fails
    /// when the transport is not HTTP (see [`Transport::http_base_url`]).
    pub async fn authorized_url(
        &self,
        path: &str,
        query: &[(String, String)],
    ) -> Result<AuthorizedUrl> {
        let base = self.inner.transport.http_base_url().ok_or_else(|| {
            Error::transport("this transport cannot give URLs: the server is not reached over HTTP")
        })?;
        let url = url_at(&base, path, query)?;
        let token = self.valid_token().await?;
        Ok(AuthorizedUrl {
            url,
            token: token.token,
            expires: token.expires,
        })
    }

    /// Closes the transport.
    pub fn close(&self) {
        self.inner.transport.close();
    }

    /// An authenticated request whose body is read as it goes (a file upload, see
    /// [`Transport::send_stream`]). The token is renewed before it when it expires soon;
    /// a refused one is not retried: the body is gone.
    pub async fn send_stream(&self, request: Request, body: StreamBody) -> Result<Response> {
        self.ensure_valid_token().await?;
        let request = match self.current_token() {
            Some(token) => request.bearer(&token.token),
            None => request,
        };
        self.inner.transport.send_stream(request, body).await
    }

    /// An authenticated request. A refused token (401) is refreshed and the request
    /// sent once more.
    pub async fn request(&self, request: Request) -> Result<Response> {
        self.ensure_valid_token().await?;
        let token = self.current_token();
        let first = match &token {
            Some(token) => request.clone().bearer(&token.token),
            None => request.clone(),
        };
        match self.inner.transport.request(first).await {
            Err(Error::Unauthorized { .. }) if self.can_refresh() => {
                let fresh = self.refresh_token(token.map(|t| t.token)).await?;
                self.inner
                    .transport
                    .request(request.bearer(&fresh.token))
                    .await
            }
            other => other,
        }
    }

    /// Runs `call`: sends its request, authenticated as with [`Self::request`], and reads
    /// the answer.
    pub async fn run<T>(&self, call: Call<T>) -> Result<T> {
        let (request, read) = call.into_parts();
        read(self.request(request).await)
    }

    /// `GET path` read as JSON.
    pub async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.get_json_with(Request::get(path)).await
    }

    /// A request whose answer is read as JSON.
    pub async fn get_json_with<T: DeserializeOwned>(&self, request: Request) -> Result<T> {
        let path = request.path.clone();
        let response = self.request(request).await?;
        serde_json::from_slice(&response.body)
            .map_err(|e| Error::malformed(format!("unexpected answer: {e}"), Some(&path)))
    }

    /// `GET path`, the body as bytes.
    pub async fn get_bytes(&self, path: &str) -> Result<Vec<u8>> {
        Ok(self.request(Request::get(path)).await?.body)
    }

    /// Opens an authenticated event stream, as the transport received it.
    pub async fn subscribe_raw(&self, request: EventRequest) -> Result<RawEventStream> {
        self.ensure_valid_token().await?;
        let token = self.current_token();
        let with_token = |mut request: EventRequest, token: &str| {
            request
                .headers
                .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
            request
                .headers
                .push(("Authorization".to_owned(), format!("Bearer {token}")));
            request
        };
        let first = match &token {
            Some(token) => with_token(request.clone(), &token.token),
            None => request.clone(),
        };
        match self.inner.transport.subscribe(first).await {
            Err(Error::Unauthorized { .. }) if self.can_refresh() => {
                let fresh = self.refresh_token(token.map(|t| t.token)).await?;
                self.inner
                    .transport
                    .subscribe(with_token(request, &fresh.token))
                    .await
            }
            other => other,
        }
    }

    /// Server events (`GET /sse`), typed. Heartbeats are left out. The stream ends when
    /// the connection does: reconnecting is up to the caller.
    pub async fn subscribe_events(&self, options: EventOptions) -> Result<ServerEventStream> {
        let mut request = EventRequest {
            path: "/sse".to_owned(),
            ..Default::default()
        };
        if !options.libraries.is_empty() {
            request
                .query
                .push(("libraries".to_owned(), options.libraries.join(",")));
        }
        let raw = self.subscribe_raw(request).await?;
        Ok(Box::pin(raw.filter_map(|item| async move {
            match item {
                Ok(raw) => ServerEvent::from_raw(&raw).transpose(),
                Err(error) => Some(Err(error)),
            }
        })))
    }

    fn lock_token(&self) -> std::sync::MutexGuard<'_, Option<ServerToken>> {
        self.inner
            .token
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn current_token(&self) -> Option<ServerToken> {
        self.lock_token().clone()
    }

    fn can_refresh(&self) -> bool {
        self.inner.server_id.is_some() && self.inner.token_source.is_some()
    }

    fn expires_soon(&self, token: &ServerToken) -> bool {
        token.expires_within(now_ms(), self.inner.refresh_threshold)
    }

    async fn ensure_valid_token(&self) -> Result<()> {
        let current = self.current_token();
        if current.as_ref().is_some_and(|t| !self.expires_soon(t)) {
            return Ok(());
        }
        if !self.can_refresh() {
            // Without a token source, keep using a caller-provided token until the
            // server refuses it (TS `ensureValidToken`).
            if current.is_some() {
                return Ok(());
            }
            return Err(Error::Unauthorized {
                message: "no server token and no token source to get one".to_owned(),
                status: None,
                path: None,
            });
        }
        self.refresh_token(current.map(|t| t.token)).await?;
        Ok(())
    }

    /// Gets a new token, once for concurrent callers: a caller that waited for another
    /// refresh uses its result instead of starting its own. `stale` is the token the
    /// caller found wanting.
    async fn refresh_token(&self, stale: Option<String>) -> Result<ServerToken> {
        let (Some(server_id), Some(source)) = (&self.inner.server_id, &self.inner.token_source)
        else {
            return Err(Error::transport(
                "a server and a token source are required to refresh the server token",
            ));
        };
        let _refreshing = self.inner.refreshing.lock().await;
        if let Some(current) = self.current_token()
            && Some(&current.token) != stale.as_ref()
            && !self.expires_soon(&current)
        {
            return Ok(current);
        }
        let token = source.server_token(server_id).await?;
        *self.lock_token() = Some(token.clone());
        Ok(token)
    }
}

/// The absolute URL of `path` with `query` on the server at `base`.
pub(crate) fn url_at(base: &str, path: &str, query: &[(String, String)]) -> Result<String> {
    let slash = if path.starts_with('/') { "" } else { "/" };
    let absolute = format!("{}{slash}{path}", base.trim_end_matches('/'));
    let mut url = url::Url::parse(&absolute).map_err(|e| Error::Transport {
        message: format!("invalid URL {absolute}: {e}"),
        status: None,
        path: Some(path.to_owned()),
    })?;
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    Ok(url.into())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::test_support::FakeTransport;
    use crate::transport::RawEvent;

    struct CountingSource {
        calls: AtomicUsize,
        lifetime_ms: i64,
    }

    #[async_trait::async_trait]
    impl ServerTokenSource for CountingSource {
        async fn server_token(&self, server_id: &str) -> Result<ServerToken> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(ServerToken {
                token: format!("{server_id}-t{n}"),
                expires: now_ms() + self.lifetime_ms,
            })
        }
    }

    fn client(fake: Arc<FakeTransport>, lifetime_ms: i64) -> (RedseatClient, Arc<CountingSource>) {
        let source = Arc::new(CountingSource {
            calls: AtomicUsize::new(0),
            lifetime_ms,
        });
        let client =
            RedseatClient::new(ClientOptions::new(fake).with_token_source("srv", source.clone()));
        (client, source)
    }

    fn bearer(request: &Request) -> Option<String> {
        request
            .headers
            .iter()
            .find(|(n, _)| n == "Authorization")
            .map(|(_, v)| v.clone())
    }

    #[tokio::test]
    async fn fetches_a_token_then_reuses_it() {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::json(serde_json::json!([]))));
        let (client, source) = client(fake.clone(), 60 * 60 * 1000);
        let _: Vec<serde_json::Value> = client.get_json("/libraries").await.unwrap();
        let _: Vec<serde_json::Value> = client.get_json("/libraries").await.unwrap();
        assert_eq!(source.calls.load(Ordering::SeqCst), 1);
        let requests = fake.requests();
        assert_eq!(bearer(&requests[1]).as_deref(), Some("Bearer srv-t1"));
    }

    #[tokio::test]
    async fn refreshes_a_token_that_expires_soon() {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::json(serde_json::json!([]))));
        // Expires in 1 minute: inside the 5 minute threshold.
        let (client, source) = client(fake.clone(), 60 * 1000);
        client.set_token(ServerToken {
            token: "old".into(),
            expires: now_ms() + 60_000,
        });
        let _: serde_json::Value = client.get_json("/libraries").await.unwrap();
        assert_eq!(source.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            bearer(&fake.requests()[0]).as_deref(),
            Some("Bearer srv-t1")
        );
    }

    #[tokio::test]
    async fn a_refused_token_is_renewed_before_its_end() {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::json(serde_json::json!([]))));
        let (client, source) = client(fake, 60 * 60 * 1000);
        client.set_token(ServerToken {
            token: "refused".into(),
            expires: now_ms() + 60 * 60 * 1000,
        });
        assert_eq!(client.renew_token().await.unwrap().token, "srv-t1");
        let token = client.valid_token().await.unwrap();
        assert_eq!(
            (token.token.as_str(), source.calls.load(Ordering::SeqCst)),
            ("srv-t1", 1)
        );
    }

    #[tokio::test]
    async fn concurrent_requests_share_one_refresh() {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::json(serde_json::json!([]))));
        let (client, source) = client(fake, 60 * 60 * 1000);
        let calls = (0..8).map(|_| {
            let client = client.clone();
            async move { client.get_json::<serde_json::Value>("/x").await }
        });
        for result in futures_util::future::join_all(calls).await {
            result.unwrap();
        }
        assert_eq!(source.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn retries_once_with_a_new_token_after_a_401() {
        let fake = FakeTransport::new(|request| {
            if bearer(request).as_deref() == Some("Bearer revoked") {
                Err(Error::from_status(401, Some(&request.path), b""))
            } else {
                Ok(FakeTransport::json(serde_json::json!({"ok": true})))
            }
        });
        let (client, source) = client(fake.clone(), 60 * 60 * 1000);
        client.set_token(ServerToken {
            token: "revoked".into(),
            expires: now_ms() + 60 * 60 * 1000,
        });
        let answer: serde_json::Value = client.get_json("/x").await.unwrap();
        assert_eq!(answer["ok"], true);
        assert_eq!(source.calls.load(Ordering::SeqCst), 1);
        let requests = fake.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(bearer(&requests[1]).as_deref(), Some("Bearer srv-t1"));
    }

    #[tokio::test]
    async fn without_a_source_uses_the_given_token_or_fails() {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::json(serde_json::json!(1))));
        let client = RedseatClient::new(ClientOptions::new(fake.clone()));
        let error = client.get_bytes("/x").await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::Unauthorized);

        client.set_token(ServerToken {
            token: "given".into(),
            expires: 0,
        });
        client.get_bytes("/x").await.unwrap();
        assert_eq!(bearer(&fake.requests()[0]).as_deref(), Some("Bearer given"));
    }

    #[tokio::test]
    async fn subscribes_to_typed_events() {
        let fake = FakeTransport::new(|_| Ok(FakeTransport::json(serde_json::json!(1))));
        fake.set_events(vec![
            Ok(RawEvent {
                event: "heartbeat".into(),
                data: "{}".into(),
                ..Default::default()
            }),
            Ok(RawEvent {
                event: "tags".into(),
                data: r#"{"tags":{"library":"lib1","tags":[]}}"#.into(),
                ..Default::default()
            }),
            Ok(RawEvent {
                event: "tags".into(),
                data: "nope".into(),
                ..Default::default()
            }),
        ]);
        let (client, _) = client(fake.clone(), 60 * 60 * 1000);
        let events: Vec<_> = client
            .subscribe_events(EventOptions {
                libraries: vec!["lib1".into(), "lib2".into()],
            })
            .await
            .unwrap()
            .collect()
            .await;
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], Ok(ServerEvent::Tags(ref m)) if m.library == "lib1"));
        assert!(events[1].is_err());

        let subscription = &fake.subscriptions()[0];
        assert_eq!(subscription.path, "/sse");
        assert_eq!(
            subscription.query,
            vec![("libraries".to_owned(), "lib1,lib2".to_owned())]
        );
        assert!(
            subscription
                .headers
                .contains(&("Authorization".into(), "Bearer srv-t1".into()))
        );
    }
}
