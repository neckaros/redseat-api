//! A fake transport for the unit tests.

pub mod vault;

use std::sync::{Arc, Mutex};

use crate::error::Result;
use crate::transport::{
    Body, EventRequest, RawEvent, RawEventStream, Request, Response, StreamBody, Transport,
};

type Handler = dyn Fn(&Request) -> Result<Response> + Send + Sync;

/// Answers requests with a closure and records them. Events come from `events`.
pub struct FakeTransport {
    handler: Box<Handler>,
    requests: Mutex<Vec<Request>>,
    subscriptions: Mutex<Vec<EventRequest>>,
    events: Mutex<Vec<Result<RawEvent>>>,
    base_url: Mutex<Option<String>>,
    public_url: Mutex<Option<String>>,
}

impl FakeTransport {
    pub fn new(
        handler: impl Fn(&Request) -> Result<Response> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(FakeTransport {
            handler: Box::new(handler),
            requests: Mutex::new(Vec::new()),
            subscriptions: Mutex::new(Vec::new()),
            events: Mutex::new(Vec::new()),
            base_url: Mutex::new(None),
            public_url: Mutex::new(None),
        })
    }

    pub fn json(value: serde_json::Value) -> Response {
        Response {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: value.to_string().into_bytes(),
        }
    }

    pub fn bytes(body: Vec<u8>) -> Response {
        Response {
            status: 200,
            headers: Vec::new(),
            body,
        }
    }

    /// What it answers to `request`, not recorded: for a transport over this one.
    pub fn answer(&self, request: &Request) -> Result<Response> {
        (self.handler)(request)
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().map(|r| r.clone()).unwrap_or_default()
    }

    pub fn subscriptions(&self) -> Vec<EventRequest> {
        self.subscriptions
            .lock()
            .map(|r| r.clone())
            .unwrap_or_default()
    }

    /// Makes the transport an HTTP one at `base_url` (see `Transport::http_base_url`).
    pub fn set_base_url(&self, base_url: &str) {
        if let Ok(mut current) = self.base_url.lock() {
            *current = Some(base_url.to_owned());
        }
    }

    /// The server's public address (see `Transport::public_base_url`).
    pub fn set_public_url(&self, public_url: &str) {
        if let Ok(mut current) = self.public_url.lock() {
            *current = Some(public_url.to_owned());
        }
    }

    pub fn set_events(&self, events: Vec<Result<RawEvent>>) {
        if let Ok(mut current) = self.events.lock() {
            *current = events;
        }
    }
}

/// A local HTTP server: answers every connection with `response` and sends each
/// request it received (head and body).
#[cfg(feature = "http")]
pub async fn serve_http(
    response: impl AsRef<[u8]> + Send + Sync + 'static,
) -> (
    std::net::SocketAddr,
    tokio::sync::mpsc::UnboundedReceiver<String>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let response = std::sync::Arc::new(response);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let sender = sender.clone();
            let response = response.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0u8; 8192];
                let mut request = Vec::new();
                loop {
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&request[..end]).to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buffer[..n]),
                    }
                }
                let _ = sender.send(String::from_utf8_lossy(&request).into_owned());
                let _ = socket.write_all((*response).as_ref()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (address, receiver)
}

#[async_trait::async_trait]
impl Transport for FakeTransport {
    async fn request(&self, request: Request) -> Result<Response> {
        let response = (self.handler)(&request);
        if let Ok(mut requests) = self.requests.lock() {
            requests.push(request);
        }
        response
    }

    /// A streamed body (a file sent) is read whole, then answered as a request with it as
    /// its bytes.
    async fn send_stream(&self, mut request: Request, body: StreamBody) -> Result<Response> {
        use futures_util::StreamExt as _;
        let mut data = Vec::new();
        let mut chunks = body.chunks;
        while let Some(chunk) = chunks.next().await {
            data.extend(chunk?);
        }
        assert_eq!(data.len() as u64, body.length, "the length sent");
        request.body = Some(Body::Bytes {
            content_type: body.content_type,
            data,
        });
        self.request(request).await
    }

    async fn subscribe(&self, request: EventRequest) -> Result<RawEventStream> {
        if let Ok(mut subscriptions) = self.subscriptions.lock() {
            subscriptions.push(request);
        }
        let events = self
            .events
            .lock()
            .map(|mut e| std::mem::take(&mut *e))
            .unwrap_or_default();
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    fn http_base_url(&self) -> Option<String> {
        self.base_url.lock().ok().and_then(|url| url.clone())
    }

    fn public_base_url(&self) -> Option<String> {
        self.public_url.lock().ok().and_then(|url| url.clone())
    }
}
