//! HTTP + SSE transport, with reqwest and rustls. Port of `@redseat/api-http`
//! `http-transport.ts` and `client.ts`, with the address choice of `direct.ts`.

use std::sync::PoisonError;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::StreamExt;

use crate::cloud::CloudServer;
use crate::direct::{
    ProbeOptions, domain_candidate, probe_candidates_with, public_server_url, server_candidates,
};
use crate::error::{Error, Result};
use crate::sse::decode_event_stream;
#[cfg(not(target_arch = "wasm32"))]
use crate::transport::StreamBody;
use crate::transport::{Body, EventRequest, Method, RawEventStream, Request, Response, Transport};

/// Default request timeout (TS: 30 s).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// How [`HttpTransport::connect`] picks a server address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectOptions {
    /// The URL that worked last time, cached by the app: tried first.
    pub preferred_url: Option<String>,
    pub probe: ProbeOptions,
    /// Request timeout.
    pub timeout: Duration,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        ConnectOptions {
            preferred_url: None,
            probe: ProbeOptions::default(),
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

/// [`Transport`] over HTTP(S).
pub struct HttpTransport {
    client: reqwest::Client,
    base_url: RwLock<String>,
    /// See [`Transport::public_base_url`].
    public_url: RwLock<Option<String>>,
    timeout: Duration,
    closed: AtomicBool,
}

impl std::fmt::Debug for HttpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpTransport")
            .field("base_url", &self.base_url())
            .finish_non_exhaustive()
    }
}

fn http_client() -> Result<reqwest::Client> {
    client_of(reqwest::Client::builder())
}

fn client_of(builder: reqwest::ClientBuilder) -> Result<reqwest::Client> {
    (builder.build()).map_err(|e| Error::transport(format!("HTTP client: {e}")))
}

fn map_reqwest_error(error: reqwest::Error, path: &str) -> Error {
    let path = Some(path.to_owned());
    let message = with_causes(&error);
    if error.is_timeout() {
        Error::Timeout { message, path }
    } else if error.is_decode() {
        Error::MalformedResponse { message, path }
    } else if error.is_builder() {
        Error::Transport {
            message,
            status: None,
            path,
        }
    } else {
        Error::Network { message, path }
    }
}

/// An error's text followed by its causes' (`: `-separated): reqwest's own says only
/// "error sending request", the cause (a refused connection, a certificate rejected,
/// a name not found) is in its sources.
fn with_causes(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !message.ends_with(&text) {
            message.push_str(": ");
            message.push_str(&text);
        }
        source = cause.source();
    }
    message
}

fn reqwest_method(method: Method) -> reqwest::Method {
    match method {
        Method::Get => reqwest::Method::GET,
        Method::Head => reqwest::Method::HEAD,
        Method::Post => reqwest::Method::POST,
        Method::Put => reqwest::Method::PUT,
        Method::Patch => reqwest::Method::PATCH,
        Method::Delete => reqwest::Method::DELETE,
    }
}

/// `GET <url>/ping`: true when it answers with a success.
async fn ping(client: &reqwest::Client, url: &str, timeout: Duration) -> bool {
    client
        .get(format!("{url}/ping"))
        .timeout(timeout)
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

/// The base URL to reach `server` at: the first of its direct addresses and custom
/// domain to answer `/ping` (see [`crate::direct`]), else its `url`.
pub async fn resolve_server_url(server: &CloudServer, options: &ConnectOptions) -> Result<String> {
    let candidates = server_candidates(server, options.preferred_url.as_deref());
    if !candidates.is_empty() {
        let client = http_client()?;
        let timeout = options.probe.timeout;
        let winner = probe_candidates_with(&candidates, options.probe, |candidate| {
            let client = client.clone();
            let url = candidate.url.clone();
            async move { ping(&client, &url, timeout).await }
        })
        .await;
        if let Some(winner) = winner {
            return Ok(winner.url);
        }
    }
    if !server.url.is_empty() {
        return Ok(domain_candidate(&server.url, server.port).url);
    }
    Err(Error::Network {
        message: format!(
            "server {} is unreachable: none of its addresses answered",
            server.name.as_deref().unwrap_or(&server.id)
        ),
        path: None,
    })
}

impl HttpTransport {
    /// A transport to `base_url` (`https://host:port`).
    pub fn new(base_url: &str) -> Result<Self> {
        Self::with_timeout(base_url, DEFAULT_TIMEOUT)
    }

    pub fn with_timeout(base_url: &str, timeout: Duration) -> Result<Self> {
        Ok(HttpTransport {
            client: http_client()?,
            base_url: RwLock::new(normalize_base(base_url)?),
            public_url: RwLock::default(),
            timeout,
            closed: AtomicBool::new(false),
        })
    }

    /// A transport to `server`, at the address [`resolve_server_url`] picks. Its links
    /// to share use the server's public address ([`public_server_url`]), if any.
    pub async fn connect(server: &CloudServer, options: ConnectOptions) -> Result<Self> {
        let base_url = resolve_server_url(server, &options).await?;
        let transport = Self::with_timeout(&base_url, options.timeout)?;
        // One that does not read is none: the server is reached without it.
        let public_url = public_server_url(server).filter(|url| normalize_base(url).is_ok());
        transport.set_public_url(public_url.as_deref())?;
        Ok(transport)
    }

    /// Sets the server's address for links to share, for a transport made without
    /// [`Self::connect`]: none is guessed from the base URL, which may be the home
    /// network's.
    pub fn set_public_url(&self, public_url: Option<&str>) -> Result<()> {
        let public_url = public_url.map(normalize_base).transpose()?;
        *self
            .public_url
            .write()
            .unwrap_or_else(PoisonError::into_inner) = public_url;
        Ok(())
    }

    pub fn base_url(&self) -> String {
        self.base_url
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Switches to another address, for example after the network changed.
    pub fn set_base_url(&self, base_url: &str) -> Result<()> {
        let base_url = normalize_base(base_url)?;
        *self
            .base_url
            .write()
            .unwrap_or_else(PoisonError::into_inner) = base_url;
        Ok(())
    }

    fn url(&self, path: &str, query: &[(String, String)]) -> Result<url::Url> {
        let absolute = if path.starts_with("http://") || path.starts_with("https://") {
            path.to_owned()
        } else {
            let slash = if path.starts_with('/') { "" } else { "/" };
            format!("{}{slash}{path}", self.base_url())
        };
        let mut url = url::Url::parse(&absolute).map_err(|e| Error::Transport {
            message: format!("invalid URL {absolute}: {e}"),
            status: None,
            path: Some(path.to_owned()),
        })?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    fn check_open(&self, path: &str) -> Result<()> {
        if self.closed.load(Ordering::Relaxed) {
            return Err(Error::Transport {
                message: "HTTP transport is closed".to_owned(),
                status: None,
                path: Some(path.to_owned()),
            });
        }
        Ok(())
    }
}

fn normalize_base(base_url: &str) -> Result<String> {
    let trimmed = base_url.trim_end_matches('/');
    url::Url::parse(trimmed)
        .map_err(|e| Error::transport(format!("invalid URL {base_url}: {e}")))?;
    Ok(trimmed.to_owned())
}

async fn error_of(response: reqwest::Response, path: &str) -> Error {
    let status = response.status().as_u16();
    let body = response
        .bytes()
        .await
        .map(|b| b.to_vec())
        .unwrap_or_default();
    Error::from_status(status, Some(path), &body)
}

/// Sends `builder` and reads its answer: a 2xx response, else the error of its status.
async fn read_response(builder: reqwest::RequestBuilder, path: &str) -> Result<Response> {
    let response = builder
        .send()
        .await
        .map_err(|e| map_reqwest_error(e, path))?;
    if !response.status().is_success() {
        return Err(error_of(response, path).await);
    }
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect();
    let body = response
        .bytes()
        .await
        .map_err(|e| map_reqwest_error(e, path))?
        .to_vec();
    Ok(Response {
        status,
        headers,
        body,
    })
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl Transport for HttpTransport {
    async fn request(&self, request: Request) -> Result<Response> {
        self.check_open(&request.path)?;
        let path = request.path.clone();
        let url = self.url(&request.path, &request.query)?;
        let mut builder = self
            .client
            .request(reqwest_method(request.method), url)
            .timeout(request.timeout.unwrap_or(self.timeout));
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        builder = match request.body {
            None => builder,
            Some(Body::Json(value)) => builder
                .header("Content-Type", "application/json")
                .body(value.to_string()),
            Some(Body::Form(fields)) => builder
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(
                    url::form_urlencoded::Serializer::new(String::new())
                        .extend_pairs(fields)
                        .finish(),
                ),
            Some(Body::Bytes { content_type, data }) => {
                builder.header("Content-Type", content_type).body(data)
            }
        };

        read_response(builder, &path).await
    }

    #[cfg(not(target_arch = "wasm32"))]
    async fn send_stream(&self, request: Request, body: StreamBody) -> Result<Response> {
        self.check_open(&request.path)?;
        let path = request.path.clone();
        let url = self.url(&request.path, &request.query)?;
        let mut builder = self.client.request(reqwest_method(request.method), url);
        if let Some(timeout) = request.timeout {
            builder = builder.timeout(timeout);
        }
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        let chunks = body
            .chunks
            .map(|chunk| chunk.map_err(std::io::Error::other));
        let builder = builder
            .header("Content-Type", body.content_type)
            .header("Content-Length", body.length.to_string())
            .body(reqwest::Body::wrap_stream(chunks));
        read_response(builder, &path).await
    }

    async fn subscribe(&self, request: EventRequest) -> Result<RawEventStream> {
        self.check_open(&request.path)?;
        let path = request.path.clone();
        let url = self.url(&request.path, &request.query)?;
        // No timeout: the stream stays open.
        let mut builder = self
            .client
            .get(url)
            .header("Accept", "text/event-stream")
            .header("Cache-Control", "no-cache");
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        let response = builder
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, &path))?;
        if !response.status().is_success() {
            return Err(error_of(response, &path).await);
        }
        let chunks = response
            .bytes_stream()
            .map(move |chunk| chunk.map_err(|e| map_reqwest_error(e, &path)));
        Ok(Box::pin(decode_event_stream(Box::pin(chunks))))
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }

    fn http_base_url(&self) -> Option<String> {
        Some(self.base_url())
    }

    fn public_base_url(&self) -> Option<String> {
        self.public_url
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::serve_http as serve;

    /// The data of the extension `kind` of a TLS ClientHello record.
    fn extension(hello: &[u8], kind: u16) -> Option<&[u8]> {
        let number = |at: usize| usize::from(u16::from_be_bytes([hello[at], hello[at + 1]]));
        // The record and handshake headers, the version and the random bytes.
        let session = 5 + 4 + 2 + 32;
        let ciphers = session + 1 + usize::from(hello[session]);
        let compressions = ciphers + 2 + number(ciphers);
        let extensions = compressions + 1 + usize::from(hello[compressions]);
        let (mut at, end) = (extensions + 2, extensions + 2 + number(extensions));
        while at < end {
            let (found, length) = (number(at), number(at + 2));
            if found == usize::from(kind) {
                return Some(&hello[at + 4..at + 4 + length]);
            }
            at += 4 + length;
        }
        None
    }

    /// A server that follows the client's order (rustls before 0.23.49) takes the first
    /// group: the post-quantum hybrid, its key sent at once.
    #[tokio::test]
    async fn the_post_quantum_key_exchange_is_offered_first() {
        use tokio::io::AsyncReadExt;
        const X25519MLKEM768: [u8; 2] = [0x11, 0xEC];
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}/", listener.local_addr().unwrap());
        // As [`http_client`], but never through this machine's proxy.
        let client = client_of(reqwest::Client::builder().no_proxy()).unwrap();
        let request = tokio::spawn(client.get(url).send());
        let read = async {
            let (mut connection, _) = listener.accept().await.unwrap();
            let mut hello = vec![0; 5];
            connection.read_exact(&mut hello).await.unwrap();
            let length = usize::from(u16::from_be_bytes([hello[3], hello[4]]));
            hello.resize(5 + length, 0);
            connection.read_exact(&mut hello[5..]).await.unwrap();
            hello
        };
        let hello = tokio::time::timeout(Duration::from_secs(10), read).await;
        let hello = hello.expect("no ClientHello came");
        request.abort();
        // A handshake record holding a whole ClientHello.
        assert_eq!((hello[0], hello[5]), (22, 1));
        let length = u32::from_be_bytes([0, hello[6], hello[7], hello[8]]);
        assert_eq!(length as usize, hello.len() - 9);

        // Each is a list: its length, then its entries, a group first in both.
        let (supported_groups, key_share) = (10, 51);
        for kind in [supported_groups, key_share] {
            let list = extension(&hello, kind).expect("the extension");
            assert_eq!(list[2..4], X25519MLKEM768, "extension {kind}");
        }
    }

    /// At home (the LAN address answers), links to share use the public address.
    #[tokio::test]
    async fn a_connection_keeps_the_servers_public_address() {
        let server = |domain: Option<&str>| CloudServer {
            id: "srv".into(),
            name: None,
            url: String::new(),
            port: None,
            local: None,
            direct: None,
            domain: domain.map(str::to_owned),
            member: None,
            uid: None,
        };
        let (address, _requests) = serve(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n").await;
        let home = format!("http://{address}");
        let transport = HttpTransport::new(&home).unwrap();
        // Never guessed from the address used.
        assert_eq!(transport.public_base_url(), None);
        transport
            .set_public_url(Some("https://media.example.org/"))
            .unwrap();
        assert_eq!(transport.http_base_url(), Some(home));
        let public = transport.public_base_url();
        assert_eq!(public.as_deref(), Some("https://media.example.org"));

        // No candidate answers here: a short wait.
        let options = || ConnectOptions {
            probe: ProbeOptions {
                timeout: Duration::from_millis(1),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut own = server(Some("media.example.org"));
        own.url = "media.example.org".into();
        let transport = HttpTransport::connect(&own, options()).await.unwrap();
        let public = transport.public_base_url();
        assert_eq!(public.as_deref(), Some("https://media.example.org"));
        // An address as typed never keeps the server from being reached.
        for (domain, url) in [
            ("2a01:e0a::1", "https://[2a01:e0a::1]"),
            ("media.example.org:9000", "https://media.example.org:9000"),
        ] {
            let mut typed = server(Some(domain));
            typed.url = domain.into();
            let transport = HttpTransport::connect(&typed, options()).await.unwrap();
            assert_eq!(transport.base_url(), url);
            assert_eq!(transport.public_base_url().as_deref(), Some(url));
        }
        let mut nas = server(Some("nas.local"));
        nas.url = "nas.local".into();
        let transport = HttpTransport::connect(&nas, options()).await.unwrap();
        assert_eq!(transport.base_url(), "https://nas.local");
        assert_eq!(transport.public_base_url(), None);
    }

    #[tokio::test]
    async fn a_network_error_says_its_cause() {
        // A port nothing listens on: the connection is refused.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let transport = HttpTransport::new(&format!("http://{address}/")).unwrap();
        let error = (transport.request(Request::get("/libraries")).await).unwrap_err();
        let Error::Network { message, .. } = error else {
            panic!("not a network error: {error:?}");
        };
        assert!(message.starts_with("error sending request"), "{message}");
        assert!(message.contains(": "), "no cause in {message}");
    }

    #[tokio::test]
    async fn sends_a_streamed_body_with_its_length() {
        let (address, mut requests) = serve(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
        )
        .await;
        let transport = HttpTransport::new(&format!("http://{address}/")).unwrap();
        let chunks: Vec<Result<Vec<u8>>> = vec![Ok(b"first ".to_vec()), Ok(b"second".to_vec())];
        let body = StreamBody {
            content_type: "multipart/form-data; boundary=b".into(),
            length: 12,
            chunks: Box::pin(futures_util::stream::iter(chunks)),
        };
        let response = transport
            .send_stream(Request::post("/libraries/x/medias").bearer("tok"), body)
            .await
            .unwrap();
        assert_eq!(response.body, b"{}");
        let request = requests.recv().await.unwrap();
        let lower = request.to_lowercase();
        assert!(request.starts_with("POST /libraries/x/medias HTTP/1.1"));
        assert!(lower.contains("content-length: 12\r\n"), "{request}");
        assert!(lower.contains("content-type: multipart/form-data; boundary=b"));
        assert!(lower.contains("authorization: bearer tok"));
        assert!(request.ends_with("\r\n\r\nfirst second"), "{request}");
    }

    #[tokio::test]
    async fn sends_requests_and_maps_statuses() {
        let (address, mut heads) = serve(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 7\r\nconnection: close\r\n\r\n[1,2,3]",
        )
        .await;
        let transport = HttpTransport::new(&format!("http://{address}/")).unwrap();
        let response = transport
            .request(
                Request::get("/libraries/x/medias")
                    .query("filter", "{\"a\":1}")
                    .bearer("tok"),
            )
            .await
            .unwrap();
        assert_eq!(response.json::<Vec<u8>>().unwrap(), vec![1, 2, 3]);
        assert_eq!(response.header("Content-Type"), Some("application/json"));
        let head = heads.recv().await.unwrap();
        assert!(head.starts_with("GET /libraries/x/medias?filter=%7B%22a%22%3A1%7D HTTP/1.1"));
        assert!(head.to_lowercase().contains("authorization: bearer tok"));

        let (address, _) =
            serve("HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                .await;
        let transport = HttpTransport::new(&format!("http://{address}")).unwrap();
        let error = transport.request(Request::get("/x")).await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::Unauthorized);
        assert_eq!(error.path(), Some("/x"));
    }

    #[tokio::test]
    async fn reads_compressed_json_answers() {
        use std::io::Write;

        let json = format!("[{}]", vec!["{\"id\":\"media\"}"; 100].join(","));
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(json.as_bytes()).unwrap();
        let gzip = gzip.finish().unwrap();
        let zstd = zstd::encode_all(json.as_bytes(), 0).unwrap();
        for (encoding, body) in [("gzip", gzip), ("zstd", zstd)] {
            let mut answer = format!(
                "HTTP/1.1 200 OK
content-type: application/json
content-encoding: {encoding}
content-length: {}
connection: close

",
                body.len()
            )
            .into_bytes();
            answer.extend_from_slice(&body);
            let (address, mut heads) = serve(answer).await;
            let transport = HttpTransport::new(&format!("http://{address}")).unwrap();
            let response = transport
                .request(Request::get("/libraries/x/medias"))
                .await
                .unwrap();
            let medias: Vec<serde_json::Value> = response.json().unwrap();
            assert_eq!(medias.len(), 100, "{encoding}");
            assert_eq!(medias[0]["id"], "media");
            let head = heads.recv().await.unwrap().to_lowercase();
            let accepted = head
                .lines()
                .find_map(|l| l.strip_prefix("accept-encoding:"))
                .unwrap();
            assert!(
                accepted.contains("gzip") && accepted.contains("zstd"),
                "{accepted}"
            );
        }
    }

    #[tokio::test]
    async fn streams_server_events() {
        let (address, mut heads) = serve(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\nevent: heartbeat\ndata: {}\n\nevent: medias\ndata: {\"medias\":{\"library\":\"l\",\"medias\":[]}}\n\nevent: tags\ndata: {}",
        )
        .await;
        let transport = HttpTransport::new(&format!("http://{address}")).unwrap();
        let events: Vec<_> = transport
            .subscribe(EventRequest {
                path: "/sse".into(),
                query: vec![("libraries".into(), "l".into())],
                ..Default::default()
            })
            .await
            .unwrap()
            .collect()
            .await;
        let names: Vec<_> = events
            .iter()
            .map(|e| e.as_ref().unwrap().event.as_str())
            .collect();
        assert_eq!(names, vec!["heartbeat", "medias", "tags"]);
        let head = heads.recv().await.unwrap();
        assert!(head.starts_with("GET /sse?libraries=l HTTP/1.1"));
        assert!(head.to_lowercase().contains("accept: text/event-stream"));
    }

    #[tokio::test]
    async fn a_closed_transport_refuses_requests() {
        let transport = HttpTransport::new("http://127.0.0.1:9").unwrap();
        transport.close();
        let error = transport.request(Request::get("/x")).await.unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::Transport);
    }

    #[tokio::test]
    async fn falls_back_to_the_server_url_when_no_candidate_answers() {
        let server = CloudServer {
            id: "srv".into(),
            name: None,
            url: "media.example.org".into(),
            port: Some(8443),
            local: None,
            direct: None,
            domain: None,
            member: None,
            uid: None,
        };
        let fast_probe = ConnectOptions {
            probe: ProbeOptions {
                timeout: Duration::from_millis(50),
                ..Default::default()
            },
            ..Default::default()
        };
        let url = resolve_server_url(&server, &fast_probe).await.unwrap();
        assert_eq!(url, "https://media.example.org:8443");

        let unreachable = CloudServer {
            url: String::new(),
            ..server
        };
        let error = resolve_server_url(&unreachable, &fast_probe)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::Network);
    }
}
