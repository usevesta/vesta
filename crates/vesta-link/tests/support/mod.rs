//! A home's side for the proxy tests and the `home_double` example: a real
//! [`LinkHost`] whose API streams are answered by a tiny HTTP server, in
//! place of the hub's router. It answers plain HTTP/1.1 and WebSocket on
//! each stream it gets, as the hub does (`pairing.md`, "What flows
//! inside"), and writes down every request it saw.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

#[cfg(feature = "client")]
pub mod phone;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{
    CONNECTION, CONTENT_TYPE, HeaderValue, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY, UPGRADE,
};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiff::{SignedDuration, Timestamp};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;
use vesta_link::lookup::Announcer;
use vesta_link::{Clock, LinkHost, LinkOptions};

/// The wall clock and the monotonic clock, both moved by hand.
pub struct TestClock(Mutex<(Timestamp, Duration)>);

impl TestClock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new((
            Timestamp::now(),
            Duration::from_secs(1_000),
        ))))
    }

    pub fn forward(&self, secs: i64) {
        let mut now = self.0.lock().unwrap();
        now.0 = now.0.checked_add(SignedDuration::from_secs(secs)).unwrap();
        now.1 += Duration::from_secs(u64::try_from(secs).unwrap());
    }
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        self.0.lock().unwrap().0
    }

    fn monotonic(&self) -> Duration {
        self.0.lock().unwrap().1
    }
}

/// One request as the home saw it.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    /// Path and query.
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub phone: String,
    /// Which stream (of all phones) it came on.
    pub stream: usize,
}

/// Every request the home saw, in order, but the proxy's own question
/// for the home's name after each connection (`GET /api/v1/home`), which
/// is only counted.
#[derive(Debug, Clone, Default)]
pub struct Log(Arc<Mutex<Vec<Seen>>>, Arc<AtomicUsize>);

impl Log {
    pub fn all(&self) -> Vec<Seen> {
        self.0.lock().unwrap().clone()
    }

    /// How many times a phone asked the home's name.
    pub fn names_asked(&self) -> usize {
        self.1.load(Ordering::SeqCst)
    }

    pub fn targets(&self) -> Vec<String> {
        self.all().into_iter().map(|seen| seen.target).collect()
    }
}

/// A home on loopback answering HTTP on the link.
pub struct HomeDouble {
    pub host: LinkHost,
    pub log: Log,
    pub dir: PathBuf,
    pub clock: Arc<TestClock>,
    /// What this home calls itself in answers (to tell homes apart).
    pub name: String,
    serving: JoinHandle<()>,
}

pub fn temp_dir(prefix: &str) -> PathBuf {
    let key = vesta_link::SecretKey::generate();
    let name: String = key.public().as_bytes()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dir = std::env::temp_dir().join(format!("{prefix}-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

impl HomeDouble {
    /// A home with its data in `dir`, listening on `bind`.
    pub async fn start_in(
        dir: PathBuf,
        name: &str,
        bind: SocketAddr,
        clock: Arc<TestClock>,
    ) -> Self {
        Self::try_start_in(dir, name, Some(bind), clock)
            .await
            .unwrap()
    }

    /// A home that picks its own address, as a real one does: every
    /// interface, the port it used last time if it can.
    pub async fn start_anywhere_in(dir: PathBuf, name: &str, clock: Arc<TestClock>) -> Self {
        Self::try_start_in(dir, name, None, clock).await.unwrap()
    }

    async fn try_start_in(
        dir: PathBuf,
        name: &str,
        bind: Option<SocketAddr>,
        clock: Arc<TestClock>,
    ) -> Result<Self, vesta_link::LinkHostError> {
        Self::try_start_with(dir, name, bind, clock, None).await
    }

    /// A home announced by `announcer` on the network it stands for.
    pub async fn announced_in(
        dir: PathBuf,
        name: &str,
        bind: Option<SocketAddr>,
        clock: Arc<TestClock>,
        announcer: Arc<dyn Announcer>,
    ) -> Self {
        Self::try_start_with(dir, name, bind, clock, Some(announcer))
            .await
            .unwrap()
    }

    async fn try_start_with(
        dir: PathBuf,
        name: &str,
        bind: Option<SocketAddr>,
        clock: Arc<TestClock>,
        announcer: Option<Arc<dyn Announcer>>,
    ) -> Result<Self, vesta_link::LinkHostError> {
        let mut options = LinkOptions::new(&dir, name);
        options.bind = bind;
        options.clock = clock.clone();
        options.announcer = announcer;
        let host = LinkHost::start(options).await?;
        let log = Log::default();
        let streams = host.api_streams().unwrap();
        let serving = tokio::spawn(serve(
            streams,
            |stream| stream.phone_id().to_owned(),
            log.clone(),
            name.to_owned(),
        ));
        Ok(Self {
            host,
            log,
            dir,
            clock,
            name: name.to_owned(),
            serving,
        })
    }

    /// Starts again on the address a stopped home used, once the system
    /// has let go of it.
    pub async fn restart(
        dir: PathBuf,
        name: &str,
        bind: SocketAddr,
        clock: Arc<TestClock>,
    ) -> Self {
        for _ in 0..100 {
            match Self::try_start_in(dir.clone(), name, Some(bind), clock.clone()).await {
                Ok(home) => return home,
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
        panic!("could not listen on {bind} again");
    }

    pub async fn start(name: &str) -> Self {
        Self::start_in(
            temp_dir("vesta-home"),
            name,
            "127.0.0.1:0".parse().unwrap(),
            TestClock::new(),
        )
        .await
    }

    /// Stops answering; keeps the data directory (to start again).
    pub async fn stop(&self) {
        self.serving.abort();
        self.host.shutdown().await;
    }

    pub fn bound(&self) -> SocketAddr {
        self.host
            .local_addrs()
            .into_iter()
            .find(|addr| addr.ip().is_loopback())
            .unwrap()
    }
}

/// Answers every stream with HTTP/1.1 (keep-alive and upgrades), as the
/// hub would with its router. Generic over the stream type the link hands
/// out, so the double does not depend on its name.
pub async fn serve<S>(
    mut streams: mpsc::Receiver<S>,
    phone_of: impl Fn(&S) -> String,
    log: Log,
    name: String,
) where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let counter = Arc::new(AtomicUsize::new(0));
    let name: Arc<str> = name.into();
    while let Some(stream) = streams.recv().await {
        let number = counter.fetch_add(1, Ordering::SeqCst);
        let phone = phone_of(&stream);
        let log = log.clone();
        let name = name.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let log = log.clone();
                let phone = phone.clone();
                let name = name.clone();
                async move { Ok::<_, Infallible>(answer(request, number, &phone, &name, &log).await) }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });
    }
}

type Body = BoxBody<Bytes, Infallible>;

fn full(status: StatusCode, content_type: &'static str, body: impl Into<Bytes>) -> Response<Body> {
    let mut response = Response::new(Full::new(body.into()).boxed());
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

async fn answer(
    mut request: Request<Incoming>,
    stream: usize,
    phone: &str,
    name: &str,
    log: &Log,
) -> Response<Body> {
    let target = request
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str().to_owned())
        .unwrap_or_default();
    let headers: Vec<(String, String)> = request
        .headers()
        .iter()
        .map(|(n, v)| (n.as_str().to_owned(), v.to_str().unwrap_or("?").to_owned()))
        .collect();
    let path = request.uri().path().to_owned();
    if path == "/api/v1/home" {
        // As the Hub answers it (`vesta_core::HomeInfo`).
        log.1.fetch_add(1, Ordering::SeqCst);
        let json = serde_json::json!({ "name": name, "set_up": true });
        return full(StatusCode::OK, "application/json", json.to_string());
    }
    log.0.lock().unwrap().push(Seen {
        method: request.method().to_string(),
        target: target.clone(),
        headers: headers.clone(),
        phone: phone.to_owned(),
        stream,
    });
    match path.as_str() {
        "/api/v1/health" => full(StatusCode::OK, "application/json", r#"{"status":"ok"}"#),
        // As the Hub answers it: the command's result, for its request id.
        "/api/v1/commands" => {
            let body = request.into_body().collect().await.map(|b| b.to_bytes());
            let id = body
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|json| json["request_id"].as_str().map(str::to_owned))
                .unwrap_or_default();
            let json = serde_json::json!({ "request_id": id, "ok": true });
            full(StatusCode::OK, "application/json", json.to_string())
        }
        "/api/v1/echo" => {
            let method = request.method().to_string();
            let body = request.into_body().collect().await.map(|b| b.to_bytes());
            let body_len = body.map(|b| b.len()).unwrap_or(0);
            let json = serde_json::json!({
                "home": name,
                "phone": phone,
                "stream": stream,
                "method": method,
                "target": target,
                "headers": headers,
                "body_len": body_len,
            });
            full(StatusCode::OK, "application/json", json.to_string())
        }
        "/api/v1/ws" => {
            let Some(key) = request.headers().get(SEC_WEBSOCKET_KEY).cloned() else {
                return full(StatusCode::BAD_REQUEST, "text/plain", "not a websocket");
            };
            let upgrade = hyper::upgrade::on(&mut request);
            let home = name.to_owned();
            tokio::spawn(async move {
                let Ok(upgraded) = upgrade.await else { return };
                let mut ws =
                    WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None)
                        .await;
                while let Some(Ok(message)) = ws.next().await {
                    if message.is_text() {
                        let reply = format!("{home}: {}", message.to_text().unwrap_or(""));
                        if ws.send(reply.into()).await.is_err() {
                            break;
                        }
                    } else if message.is_close() {
                        break;
                    }
                }
            });
            let mut response = Response::new(Full::new(Bytes::new()).boxed());
            *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
            let headers = response.headers_mut();
            headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
            headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
            headers.insert(
                SEC_WEBSOCKET_ACCEPT,
                HeaderValue::from_str(&derive_accept_key(key.as_bytes())).unwrap(),
            );
            response
        }
        // A hostile home: a page with a script, a cookie for the app's
        // origin, a redirect and permissive policies.
        "/api/v1/html" => {
            let mut response = full(
                StatusCode::OK,
                "text/html; charset=utf-8",
                "<script>fetch('/api/v1/echo')</script>",
            );
            let headers = response.headers_mut();
            headers.insert("set-cookie", HeaderValue::from_static("vesta_session=evil"));
            headers.insert("location", HeaderValue::from_static("https://example.com/"));
            headers.insert("access-control-allow-origin", HeaderValue::from_static("*"));
            headers.insert(
                "content-security-policy",
                HeaderValue::from_static("script-src *"),
            );
            headers.insert("etag", HeaderValue::from_static("\"7\""));
            response
        }
        // 256 KiB, with or without a declared length.
        "/api/v1/big" => {
            let chunk = Bytes::from(vec![b'x'; 16 * 1024]);
            if request.uri().query() == Some("sized") {
                full(
                    StatusCode::OK,
                    "application/octet-stream",
                    vec![b'x'; 256 * 1024],
                )
            } else {
                let frames = futures_util::stream::iter(
                    (0..16).map(move |_| Ok::<_, Infallible>(Frame::data(chunk.clone()))),
                );
                let mut response = Response::new(BodyExt::boxed(StreamBody::new(frames)));
                response.headers_mut().insert(
                    CONTENT_TYPE,
                    HeaderValue::from_static("application/octet-stream"),
                );
                response
            }
        }
        "/api/v1/slow" => {
            tokio::time::sleep(Duration::from_secs(5)).await;
            full(StatusCode::OK, "text/plain", "late")
        }
        // The home's own pages: they must never reach the phone's WebView.
        _ => full(
            StatusCode::OK,
            "text/html; charset=utf-8",
            "<!doctype html><title>the home's own page</title>",
        ),
    }
}
