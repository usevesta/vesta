//! The phone's local proxy end to end: homes as iroh endpoints on loopback
//! answering HTTP on the link (a test double in place of the hub's
//! router), a phone joined to them, and plain HTTP and WebSocket clients
//! in the WebView's place. No relays, no internet.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1::SendRequest;
use hyper::header::HeaderValue;
use hyper::{HeaderMap, Request, StatusCode};
use hyper_util::rt::TokioIo;
use jiff::{SignedDuration, Timestamp};
use support::{HomeDouble, TestClock, temp_dir};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{self, Message};
use vesta_core::pairing::{PairingGrant, PhoneLink, PhoneRole};
use vesta_core::{CommandRequest, Confirmation};
use vesta_link::Clock;
use vesta_link::client::{self, ClientOptions, FileKeyStore, KeyStore};
use vesta_link::homes::{HomeEntry, Homes};
use vesta_link::proxy::{
    CommandSendError, LinkState, LinkStatus, PhoneProxy, ProxyOptions, Retry, SESSION_COOKIE,
    UiFiles,
};

const UI_INDEX: &str = "<!doctype html><title>the app's own UI</title>";
const API_CSP: &str = "default-src 'none'; frame-ancestors 'none'; sandbox";

fn ui() -> Arc<UiFiles> {
    let mut files = UiFiles::new();
    files.insert("index.html", UI_INDEX);
    files.insert("assets/app.js", "console.log('ui')");
    Arc::new(files)
}

fn client_options() -> ClientOptions {
    ClientOptions {
        bind: Some("127.0.0.1:0".parse().unwrap()),
    }
}

fn options() -> ProxyOptions {
    let mut options = ProxyOptions::new(ui());
    options.client = client_options();
    options.retry = Retry {
        first: Duration::from_millis(100),
        max: Duration::from_millis(400),
        min_gap: Duration::from_millis(50),
    };
    options.limits.wait_for_home = Duration::from_secs(3);
    options
}

struct Phone {
    dir: std::path::PathBuf,
    homes: Arc<Homes>,
    client: ClientOptions,
}

impl Phone {
    /// A phone on loopback, for homes on loopback.
    fn new() -> Self {
        Self::with(client_options())
    }

    /// A phone on every interface, for homes that pick their own address.
    fn anywhere() -> Self {
        Self::with(ClientOptions::default())
    }

    fn with(client: ClientOptions) -> Self {
        let dir = temp_dir("vesta-phone");
        let homes = Homes::open(&dir, FileKeyStore::new(dir.join("keys"))).unwrap();
        Self {
            dir,
            homes: Arc::new(homes),
            client,
        }
    }

    fn keys(&self) -> FileKeyStore {
        FileKeyStore::new(self.dir.join("keys"))
    }

    async fn join(&self, home: &HomeDouble, grant: PairingGrant) -> HomeEntry {
        let ticket = home.host.open_window(grant).await.unwrap();
        let joined = client::pair(&ticket.link, "Test phone", &self.client)
            .await
            .unwrap();
        home.host.close_window().await;
        self.homes.add(joined).unwrap()
    }

    async fn join_as_member(&self, home: &HomeDouble) -> HomeEntry {
        self.join(
            home,
            PairingGrant {
                role: PhoneRole::Member,
                guest_until: None,
            },
        )
        .await
    }

    async fn proxy(&self, mut options: ProxyOptions) -> PhoneProxy {
        options.client = self.client.clone();
        PhoneProxy::start(options, self.homes.clone())
            .await
            .unwrap()
    }
}

async fn wait_for(proxy: &PhoneProxy, want: impl Fn(&LinkStatus) -> bool) -> LinkStatus {
    let mut status = proxy.status();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            {
                let now = status.borrow_and_update();
                if want(&now) {
                    return now.clone();
                }
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("status now: {:?}", proxy.status().borrow().clone()))
}

async fn connected(proxy: &PhoneProxy) {
    wait_for(proxy, |s| s.state == LinkState::Connected).await;
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v.to_str().unwrap())
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

/// One TCP connection to the proxy, as a WebView keeps one.
struct Http {
    sender: SendRequest<Full<Bytes>>,
}

impl Http {
    async fn connect(addr: SocketAddr) -> Self {
        let tcp = TcpStream::connect(addr).await.unwrap();
        let (sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
            .await
            .unwrap();
        tokio::spawn(conn);
        Self { sender }
    }

    async fn send(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) -> Result<Reply, hyper::Error> {
        let mut request = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let request = request
            .body(Full::new(Bytes::copy_from_slice(body)))
            .unwrap();
        self.sender.ready().await?;
        let response = self.sender.send_request(request).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = response.into_body().collect().await?.to_bytes();
        Ok(Reply {
            status,
            headers,
            body,
        })
    }
}

/// What the WebView sends with every request: its own origin and the
/// cookie.
fn webview(proxy: &PhoneProxy, cookie: Option<&str>) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("host", proxy.addr().to_string()),
        ("origin", proxy.origin()),
    ];
    if let Some(cookie) = cookie {
        headers.push(("cookie", format!("theme=dark; {cookie}")));
    }
    headers
}

async fn get(proxy: &PhoneProxy, path: &str, headers: &[(&str, String)]) -> Reply {
    Http::connect(proxy.addr())
        .await
        .send("GET", path, headers, b"")
        .await
        .unwrap()
}

/// Signs in like the app's WebView: opens the one-time URL, keeps the
/// cookie (`vesta_session=…`).
async fn sign_in(proxy: &PhoneProxy) -> String {
    let url = proxy.login_url().unwrap();
    let path = url.as_str().strip_prefix(&proxy.origin()).unwrap();
    let reply = get(proxy, path, &[("host", proxy.addr().to_string())]).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    let cookie = reply.header("set-cookie").unwrap();
    cookie.split(';').next().unwrap().to_owned()
}

async fn websocket(
    proxy: &PhoneProxy,
    cookie: Option<&str>,
    origin: &str,
) -> Result<tokio_tungstenite::WebSocketStream<TcpStream>, tungstenite::Error> {
    let mut request = format!("ws://{}/api/v1/ws", proxy.addr())
        .into_client_request()
        .unwrap();
    let headers = request.headers_mut();
    headers.insert("origin", HeaderValue::from_str(origin).unwrap());
    if let Some(cookie) = cookie {
        headers.insert("cookie", HeaderValue::from_str(cookie).unwrap());
    }
    let tcp = TcpStream::connect(proxy.addr()).await.unwrap();
    tokio_tungstenite::client_async(request, tcp)
        .await
        .map(|(ws, _)| ws)
}

fn refused_status(err: tungstenite::Error) -> StatusCode {
    match err {
        tungstenite::Error::Http(response) => response.status(),
        other => panic!("not an HTTP refusal: {other}"),
    }
}

#[tokio::test]
async fn the_webview_reads_its_home_through_the_proxy() {
    let home = HomeDouble::start("Test home").await;
    let phone = Phone::new();
    let entry = phone.join_as_member(&home).await;
    let proxy = phone.proxy(options()).await;
    assert!(proxy.addr().ip().is_loopback());
    let status = wait_for(&proxy, |s| s.state == LinkState::Connected).await;
    assert_eq!(status.hub, Some(entry.home.hub));

    // Sign-in: the one-time URL, answered by the proxy itself.
    let url = proxy.login_url().unwrap();
    assert!(!format!("{url:?}").contains("code="));
    let path = url
        .as_str()
        .strip_prefix(&proxy.origin())
        .unwrap()
        .to_owned();
    let host = [("host", proxy.addr().to_string())];
    let reply = get(&proxy, &path, &host).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    assert_eq!(reply.header("location"), Some("/"));
    assert_eq!(reply.header("cache-control"), Some("no-store"));
    assert_eq!(reply.header("referrer-policy"), Some("no-referrer"));
    let set_cookie = reply.header("set-cookie").unwrap();
    assert!(set_cookie.starts_with(&format!("{SESSION_COOKIE}=")));
    assert!(set_cookie.contains("; HttpOnly"));
    assert!(set_cookie.contains("; SameSite=Strict"));
    assert!(set_cookie.contains("; Path=/"));
    let cookie = set_cookie.split(';').next().unwrap().to_owned();
    assert_eq!(
        get(&proxy, &path, &host).await.status,
        StatusCode::UNAUTHORIZED,
        "a code works once"
    );

    // A proxied GET and POST.
    let reply = get(&proxy, "/api/v1/echo?x=1", &webview(&proxy, Some(&cookie))).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.header("content-type"), Some("application/json"));
    assert_eq!(reply.header("content-security-policy"), Some(API_CSP));
    assert_eq!(reply.header("x-content-type-options"), Some("nosniff"));
    let echo = reply.json();
    assert_eq!(echo["home"], "Test home");
    assert_eq!(echo["target"], "/api/v1/echo?x=1");
    let phones = home.host.phones().await;
    assert_eq!(
        echo["phone"],
        phones[0].id.as_str(),
        "the home knows who asks"
    );
    let mut http = Http::connect(proxy.addr()).await;
    let reply = http
        .send(
            "POST",
            "/api/v1/echo",
            &webview(&proxy, Some(&cookie)),
            &[7u8; 1000],
        )
        .await
        .unwrap();
    assert_eq!(reply.json()["body_len"], 1000);
    assert_eq!(reply.json()["method"], "POST");

    // What the home saw: the WebView's origin, never the cookie, never the
    // sign-in.
    let seen = home.log.all();
    assert_eq!(seen.len(), 2);
    for request in &seen {
        assert!(request.target.starts_with("/api/v1/echo"));
        assert!(
            !request.headers.iter().any(|(name, _)| name == "cookie"),
            "the cookie stays on the phone"
        );
        assert!(
            request
                .headers
                .iter()
                .any(|(name, value)| name == "host" && *value == proxy.addr().to_string())
        );
    }
    // Besides, the proxy asked the home's name once, for its one
    // connection (in the background).
    let asked = tokio::time::timeout(Duration::from_secs(5), async {
        while home.log.names_asked() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(asked.is_ok(), "the proxy asks the home's name");
    assert_eq!(home.log.names_asked(), 1);
    home.stop().await;
}

/// Only the app's own code can tell the home that the phone's prompt
/// confirmed a command: its command reaches the home as
/// `POST /api/v1/commands` with the confirmation header, and the home's
/// result comes back. The same header sent by the page never reaches the
/// home, nor does any other `vesta-` header; and without the prompt nothing
/// is sent.
#[tokio::test]
async fn only_the_apps_own_code_says_the_phones_prompt_confirmed() {
    let home = HomeDouble::start("Test home").await;
    let phone = Phone::new();
    phone.join_as_member(&home).await;
    let proxy = phone.proxy(options()).await;
    connected(&proxy).await;
    let cookie = sign_in(&proxy).await;

    let mut headers = webview(&proxy, Some(&cookie));
    headers.push(("vesta-confirmed-by", "biometrics".to_owned()));
    headers.push(("Vesta-Anything", "x".to_owned()));
    let reply = get(&proxy, "/api/v1/echo", &headers).await;
    assert_eq!(reply.status, StatusCode::OK);

    let request: CommandRequest = serde_json::from_value(serde_json::json!({
        "request_id": "c-9",
        "target": "garage/main",
        "command": { "capability": "cover", "action": "open" },
    }))
    .unwrap();
    let home_on_screen = proxy.home_on_screen();
    for not_the_prompt in [Confirmation::None, Confirmation::OnScreen] {
        assert_eq!(
            proxy
                .send_confirmed_command(&request, not_the_prompt, home_on_screen)
                .await,
            Err(CommandSendError::NotConfirmed)
        );
    }
    let result = proxy
        .send_confirmed_command(&request, Confirmation::PhoneBiometrics, home_on_screen)
        .await
        .unwrap();
    assert!(result.ok);
    assert_eq!(result.request_id, "c-9");

    let seen = home.log.all();
    assert_eq!(
        seen.len(),
        2,
        "the page's request and one command: {seen:?}"
    );
    assert!(
        !seen[0]
            .headers
            .iter()
            .any(|(name, _)| name.starts_with("vesta-")),
        "the page's vesta- headers never reach the home: {:?}",
        seen[0].headers
    );
    assert_eq!(seen[1].method, "POST");
    assert_eq!(seen[1].target, "/api/v1/commands");
    assert!(
        seen[1]
            .headers
            .contains(&("vesta-confirmed-by".to_owned(), "biometrics".to_owned()))
    );
    home.stop().await;
}

/// A command confirmed for the home on screen goes to that home or
/// nowhere: switched to another home while the phone was asking, nothing
/// reaches either.
#[tokio::test]
async fn a_confirmed_command_never_reaches_a_home_switched_to_meanwhile() {
    let first = HomeDouble::start("Home A").await;
    let second = HomeDouble::start("Home B").await;
    let phone = Phone::new();
    phone.join_as_member(&first).await;
    let b = phone.join_as_member(&second).await;
    let proxy = phone.proxy(options()).await;
    connected(&proxy).await;

    let asked_on = proxy.home_on_screen();
    proxy.switch_home(Some(b.home.hub)).await.unwrap();
    wait_for(&proxy, |s| {
        s.state == LinkState::Connected && s.hub == Some(b.home.hub)
    })
    .await;
    let request: CommandRequest = serde_json::from_value(serde_json::json!({
        "request_id": "c-1",
        "target": "garage/main",
        "command": { "capability": "cover", "action": "open" },
    }))
    .unwrap();
    assert_eq!(
        proxy
            .send_confirmed_command(&request, Confirmation::PhoneBiometrics, asked_on)
            .await,
        Err(CommandSendError::NoHome)
    );
    for home in [&first, &second] {
        assert!(
            !home
                .log
                .all()
                .iter()
                .any(|seen| seen.target == "/api/v1/commands"),
            "nothing reached either home"
        );
    }
    first.stop().await;
    second.stop().await;
}

#[tokio::test]
async fn one_stream_per_connection_and_the_websocket_goes_through() {
    let home = HomeDouble::start("Test home").await;
    let phone = Phone::new();
    phone.join_as_member(&home).await;
    let proxy = phone.proxy(options()).await;
    connected(&proxy).await;
    let cookie = sign_in(&proxy).await;
    let headers = webview(&proxy, Some(&cookie));

    // Keep-alive: one TCP connection is one stream to the home.
    let mut first = Http::connect(proxy.addr()).await;
    let a = first
        .send("GET", "/api/v1/echo", &headers, b"")
        .await
        .unwrap();
    let b = first
        .send("GET", "/api/v1/echo", &headers, b"")
        .await
        .unwrap();
    assert_eq!(a.json()["stream"], b.json()["stream"]);
    let mut second = Http::connect(proxy.addr()).await;
    let c = second
        .send("GET", "/api/v1/echo", &headers, b"")
        .await
        .unwrap();
    assert_ne!(a.json()["stream"], c.json()["stream"]);

    // The WebSocket the frontend keeps open.
    let mut ws = websocket(&proxy, Some(&cookie), &proxy.origin())
        .await
        .unwrap();
    ws.send(Message::text("hello")).await.unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(reply.to_text().unwrap(), "Test home: hello");
    let upgrade = home
        .log
        .all()
        .into_iter()
        .find(|seen| seen.target == "/api/v1/ws")
        .unwrap();
    assert!(!upgrade.headers.iter().any(|(name, _)| name == "cookie"));

    // Upgrades are checked like everything else.
    let err = websocket(&proxy, None, &proxy.origin()).await.unwrap_err();
    assert_eq!(refused_status(err), StatusCode::UNAUTHORIZED);
    let other = format!("http://127.0.0.1:{}", proxy.addr().port() + 1);
    let err = websocket(&proxy, Some(&cookie), &other).await.unwrap_err();
    assert_eq!(refused_status(err), StatusCode::FORBIDDEN);
    assert_eq!(
        home.log
            .targets()
            .iter()
            .filter(|target| *target == "/api/v1/ws")
            .count(),
        1,
        "refused upgrades never reach the home"
    );
    home.stop().await;
}

#[tokio::test]
async fn without_the_cookie_or_from_another_origin_nothing_is_forwarded() {
    let home = HomeDouble::start("Test home").await;
    let phone = Phone::new();
    phone.join_as_member(&home).await;
    let proxy = phone.proxy(options()).await;
    connected(&proxy).await;
    let cookie = sign_in(&proxy).await;
    let port = proxy.addr().port();

    // Another app on the phone, without the WebView's cookie.
    let reply = get(&proxy, "/api/v1/echo", &webview(&proxy, None)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.header("connection"), Some("close"));
    assert!(reply.body.is_empty());
    let forged = format!("{SESSION_COOKIE}=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
    let reply = get(&proxy, "/api/v1/echo", &webview(&proxy, Some(&forged))).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);

    // A page served by another local server, or a rebinding domain: the
    // cookie would be sent (cookies ignore ports), the origin gives it away.
    let with_cookie = |host: String, origin: Option<String>| {
        let mut headers = vec![("host", host), ("cookie", cookie.clone())];
        if let Some(origin) = origin {
            headers.push(("origin", origin));
        }
        headers
    };
    let own_host = proxy.addr().to_string();
    for origin in [
        format!("http://127.0.0.1:{}", port + 1),
        format!("https://127.0.0.1:{port}"),
        "null".to_owned(),
        "http://attacker.example".to_owned(),
    ] {
        let reply = get(
            &proxy,
            "/api/v1/echo",
            &with_cookie(own_host.clone(), Some(origin.clone())),
        )
        .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{origin}");
    }
    for host in [
        format!("127.0.0.1:{}", port + 1),
        "attacker.example".to_owned(),
        format!("attacker.example:{port}"),
    ] {
        let reply = get(&proxy, "/api/v1/echo", &with_cookie(host.clone(), None)).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{host}");
    }
    // A page on another local port navigating the browser here: same site
    // for the cookie, no `Origin` on a GET navigation; the browser says
    // who started it.
    for started_by in ["same-site", "cross-site"] {
        let mut headers = with_cookie(own_host.clone(), None);
        headers.push(("sec-fetch-site", started_by.to_owned()));
        let reply = get(&proxy, "/api/v1/echo", &headers).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{started_by}");
    }
    let no_host = get(&proxy, "/api/v1/echo", &[("cookie", cookie.clone())]).await;
    assert_eq!(no_host.status, StatusCode::FORBIDDEN, "no Host at all");
    // The UI and the sign-in are guarded the same way.
    let reply = get(
        &proxy,
        "/",
        &with_cookie(own_host.clone(), Some("http://attacker.example".into())),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let url = proxy.login_url().unwrap();
    let path = url
        .as_str()
        .strip_prefix(&proxy.origin())
        .unwrap()
        .to_owned();
    let reply = get(
        &proxy,
        &path,
        &[("host", format!("localhost:{}", port + 1))],
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = get(&proxy, &path, &[("host", own_host.clone())]).await;
    assert_eq!(
        reply.status,
        StatusCode::SEE_OTHER,
        "the refused try did not spend it"
    );

    // `localhost` is the same origin, spelled the other way; the app's own
    // requests say so.
    let mut own = with_cookie(
        format!("localhost:{port}"),
        Some(format!("http://localhost:{port}")),
    );
    own.push(("sec-fetch-site", "same-origin".to_owned()));
    let reply = get(&proxy, "/api/v1/echo", &own).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        home.log.all().len(),
        1,
        "only the last request reached the home"
    );
    home.stop().await;
}

#[tokio::test]
async fn only_api_requests_reach_the_home_and_its_answers_cannot_run_code() {
    let home = HomeDouble::start("Test home").await;
    let phone = Phone::new();
    phone.join_as_member(&home).await;
    let proxy = phone.proxy(options()).await;
    connected(&proxy).await;
    let cookie = sign_in(&proxy).await;
    let headers = webview(&proxy, Some(&cookie));

    // The UI comes from the app, with the hub's UI headers.
    for path in ["/", "/index.html", "/rooms/kitchen"] {
        let reply = get(&proxy, path, &headers).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}");
        assert_eq!(reply.body, UI_INDEX, "{path}");
        let csp = reply.header("content-security-policy").unwrap();
        assert!(
            csp.starts_with("default-src 'self'; script-src 'self';"),
            "{path}"
        );
        assert_eq!(reply.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(reply.header("referrer-policy"), Some("no-referrer"));
    }
    let script = get(&proxy, "/assets/app.js", &headers).await;
    assert_eq!(
        script.header("content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(
        get(&proxy, "/missing.js", &headers).await.status,
        StatusCode::NOT_FOUND
    );
    let mut http = Http::connect(proxy.addr()).await;
    let post = http.send("POST", "/", &headers, b"x").await.unwrap();
    assert_eq!(post.status, StatusCode::METHOD_NOT_ALLOWED);
    // Paths that would climb out of /api are not forwarded.
    for path in [
        "/api/../index.html",
        "/api/v1/%2e%2e/%2e%2e/",
        "/api//v1/echo",
    ] {
        let reply = get(&proxy, path, &headers).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{path}");
    }

    // A hostile home: HTML with a script, a cookie for the app's origin, a
    // redirect and permissive policies. None of it gets through as such.
    let reply = get(&proxy, "/api/v1/html", &headers).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.header("content-type"),
        Some("application/octet-stream")
    );
    assert_eq!(reply.header("content-security-policy"), Some(API_CSP));
    for gone in ["set-cookie", "location", "access-control-allow-origin"] {
        assert_eq!(reply.header(gone), None, "{gone}");
    }
    assert_eq!(
        reply.header("etag"),
        Some("\"7\""),
        "what the API needs passes"
    );
    // The home's own pages, under /api, are bytes too.
    let reply = get(&proxy, "/api/v1/not-a-route", &headers).await;
    assert_eq!(
        reply.header("content-type"),
        Some("application/octet-stream")
    );

    let targets = home.log.targets();
    assert!(
        targets.iter().all(|target| target.starts_with("/api/v1/")),
        "{targets:?}"
    );
    assert!(
        !targets
            .iter()
            .any(|t| t.contains("..") || t.contains("%2e"))
    );
    home.stop().await;
}

#[tokio::test]
async fn switching_homes_retargets_and_ends_the_session() {
    let first = HomeDouble::start("Home A").await;
    let second = HomeDouble::start("Home B").await;
    let phone = Phone::new();
    let a = phone.join_as_member(&first).await;
    let b = phone.join_as_member(&second).await;
    assert_eq!(phone.homes.active().unwrap().home.hub, a.home.hub);

    let proxy = phone.proxy(options()).await;
    connected(&proxy).await;
    let cookie = sign_in(&proxy).await;
    let reply = get(&proxy, "/api/v1/echo", &webview(&proxy, Some(&cookie))).await;
    assert_eq!(reply.json()["home"], "Home A");
    let mut ws = websocket(&proxy, Some(&cookie), &proxy.origin())
        .await
        .unwrap();
    ws.send(Message::text("one")).await.unwrap();
    let reply = ws.next().await.unwrap().unwrap();
    assert_eq!(reply.to_text().unwrap(), "Home A: one");

    proxy.switch_home(Some(b.home.hub)).await.unwrap();
    assert_eq!(phone.homes.active().unwrap().home.hub, b.home.hub);
    let status = wait_for(&proxy, |s| s.state == LinkState::Connected).await;
    assert_eq!(status.hub, Some(b.home.hub));
    // The previous session is over, and so is the previous home's socket.
    let reply = get(&proxy, "/api/v1/echo", &webview(&proxy, Some(&cookie))).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        let _ = ws.send(Message::text("still there?")).await;
        loop {
            match ws.next().await {
                None | Some(Err(_)) => return true,
                Some(Ok(message)) if message.is_close() => return true,
                Some(Ok(message)) => {
                    assert!(
                        !message.to_text().unwrap_or("").starts_with("Home B"),
                        "an old socket must never reach the new home"
                    );
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(ended);

    let cookie = sign_in(&proxy).await;
    let reply = get(&proxy, "/api/v1/echo", &webview(&proxy, Some(&cookie))).await;
    assert_eq!(reply.json()["home"], "Home B");

    // No home: the UI still loads, the API says "not now".
    proxy.switch_home(None).await.unwrap();
    assert_eq!(proxy.status().borrow().state, LinkState::NoHome);
    let cookie = sign_in(&proxy).await;
    let reply = get(&proxy, "/api/v1/echo", &webview(&proxy, Some(&cookie))).await;
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        get(&proxy, "/", &webview(&proxy, Some(&cookie)))
            .await
            .status,
        StatusCode::OK
    );

    // "Remove this home": its key and its entry are gone.
    proxy.switch_home(Some(a.home.hub)).await.unwrap();
    proxy.remove_home(a.home.hub).await.unwrap();
    assert_eq!(proxy.status().borrow().state, LinkState::NoHome);
    assert!(phone.keys().load(&a.home.hub).unwrap().is_none());
    assert!(phone.homes.get(&a.home.hub).is_none());
    assert_eq!(phone.homes.list().len(), 1);
    first.stop().await;
    second.stop().await;
}

#[tokio::test]
async fn a_removed_phone_and_a_guest_whose_time_is_over_hear_it() {
    // Removed from the home.
    let home = HomeDouble::start("Test home").await;
    let phone = Phone::new();
    phone.join_as_member(&home).await;
    let proxy = phone.proxy(options()).await;
    connected(&proxy).await;
    let cookie = sign_in(&proxy).await;
    let id = home.host.phones().await[0].id.clone();
    home.host.remove_phone(&id).await.unwrap();
    wait_for(&proxy, |s| s.state == LinkState::Removed).await;
    let reply = get(&proxy, "/api/v1/echo", &webview(&proxy, Some(&cookie))).await;
    assert_eq!(reply.status, StatusCode::GONE);
    home.stop().await;

    // A guest, until the home's clock (and the phone's) reach the end.
    let home = HomeDouble::start("Beach house").await;
    let until = home
        .clock
        .now()
        .checked_add(SignedDuration::from_secs(60))
        .unwrap();
    let phone = Phone::new();
    phone
        .join(
            &home,
            PairingGrant {
                role: PhoneRole::Guest,
                guest_until: Some(until),
            },
        )
        .await;
    let phone_clock = Arc::new(Mutex::new(Timestamp::now()));
    let mut options = options();
    let clock = phone_clock.clone();
    options.now = Arc::new(move || *clock.lock().unwrap());
    let proxy = phone.proxy(options).await;
    connected(&proxy).await;
    // Both clocks pass the end (the phone's first: it only reads it once
    // the home hangs up).
    *phone_clock.lock().unwrap() = until.checked_add(SignedDuration::from_secs(60)).unwrap();
    home.clock.forward(120);
    wait_for(&proxy, |s| s.state == LinkState::GuestTimeOver).await;
    let cookie = sign_in(&proxy).await;
    let reply = get(&proxy, "/api/v1/echo", &webview(&proxy, Some(&cookie))).await;
    assert_eq!(reply.status, StatusCode::GONE);
    home.stop().await;
}

#[tokio::test]
async fn a_lost_key_means_adding_the_phone_again() {
    let home = HomeDouble::start("Test home").await;
    let phone = Phone::new();
    let entry = phone.join_as_member(&home).await;
    phone.keys().remove(&entry.home.hub).unwrap();
    let proxy = phone.proxy(options()).await;
    let status = proxy.status().borrow().clone();
    assert_eq!(status.state, LinkState::AddAgain);
    assert_eq!(status.hub, Some(entry.home.hub));
    let cookie = sign_in(&proxy).await;
    let reply = get(&proxy, "/api/v1/echo", &webview(&proxy, Some(&cookie))).await;
    assert_eq!(reply.status, StatusCode::GONE);
    assert!(home.log.all().is_empty());
    home.stop().await;
}

#[tokio::test]
async fn an_unreachable_home_is_tried_again_until_it_answers() {
    let home = HomeDouble::start("Test home").await;
    let phone = Phone::new();
    phone.join_as_member(&home).await;
    let bound = home.bound();
    let dir = home.dir.clone();
    let clock = home.clock.clone();
    home.stop().await;
    drop(home);

    let mut options = options();
    options.connect_timeout = Duration::from_millis(500);
    options.limits.wait_for_home = Duration::from_millis(300);
    let proxy = phone.proxy(options).await;
    wait_for(
        &proxy,
        |s| matches!(s.state, LinkState::Unreachable { attempts } if attempts >= 2),
    )
    .await;
    let cookie = sign_in(&proxy).await;
    let started = std::time::Instant::now();
    let reply = get(&proxy, "/api/v1/echo", &webview(&proxy, Some(&cookie))).await;
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply.header("retry-after"), Some("5"));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "answers promptly"
    );

    // The home is back (same key, same address): the proxy finds it.
    let home = HomeDouble::restart(dir, "Test home", bound, clock).await;
    connected(&proxy).await;
    let reply = get(&proxy, "/api/v1/echo", &webview(&proxy, Some(&cookie))).await;
    assert_eq!(reply.status, StatusCode::OK);
    home.stop().await;
}

/// The port the link listens on (remembered in its data directory).
fn link_port(home: &HomeDouble) -> u16 {
    let port = vesta_link::store::load_link_port(&home.dir)
        .unwrap()
        .expect("the port is remembered");
    let addrs = home.host.local_addrs();
    assert!(
        addrs
            .iter()
            .any(|addr| addr.is_ipv4() && addr.port() == port),
        "it listens there: {addrs:?}"
    );
    port
}

/// Stops a home and waits until the system has let go of its port.
async fn stop_for_good(home: HomeDouble) -> u16 {
    let port = link_port(&home);
    home.stop().await;
    drop(home);
    for _ in 0..200 {
        if std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, port)).is_ok() {
            return port;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("port {port} was not let go");
}

#[tokio::test]
async fn a_home_that_restarts_is_found_again_without_adding_the_phone_again() {
    // A real home picks its own address: every interface, any port the
    // first time.
    let dir = temp_dir("vesta-home");
    let clock = TestClock::new();
    let home = HomeDouble::start_anywhere_in(dir.clone(), "Test home", clock.clone()).await;
    let phone = Phone::anywhere();
    let entry = phone.join_as_member(&home).await;
    assert!(
        !entry.home.addrs.is_empty(),
        "the code's hints are the first cached addresses"
    );
    let mut options = options();
    options.connect_timeout = Duration::from_millis(500);
    let proxy = phone.proxy(options).await;
    connected(&proxy).await;
    let cookie = sign_in(&proxy).await;
    let reply = get(&proxy, "/api/v1/echo", &webview(&proxy, Some(&cookie))).await;
    assert_eq!(reply.status, StatusCode::OK);

    // A power cut: the home goes away and comes back on the same data.
    let port = stop_for_good(home).await;
    wait_for(&proxy, |s| s.state != LinkState::Connected).await;
    let home = HomeDouble::start_anywhere_in(dir, "Test home", clock).await;
    assert_eq!(link_port(&home), port, "the same port as before");

    // The phone finds it by itself, with its backoff, and is still paired.
    connected(&proxy).await;
    let reply = get(&proxy, "/api/v1/echo", &webview(&proxy, Some(&cookie))).await;
    assert_eq!(
        reply.status,
        StatusCode::OK,
        "the same session, nothing to add again"
    );
    assert_eq!(home.host.phones().await.len(), 1);
    assert_eq!(phone.homes.list().len(), 1);
    let cached = phone.homes.get(&entry.home.hub).unwrap().home.addrs;
    assert!(
        cached.iter().any(|addr| addr.port() == port),
        "where it answered is cached: {cached:?}"
    );
    home.stop().await;
}

#[tokio::test]
async fn a_taken_port_means_another_one_which_is_remembered() {
    let dir = temp_dir("vesta-home");
    let clock = TestClock::new();
    let home = HomeDouble::start_anywhere_in(dir.clone(), "Test home", clock.clone()).await;
    let phone = Phone::anywhere();
    phone.join_as_member(&home).await;
    let old = stop_for_good(home).await;

    // Something else took the port while the home was off.
    let squatter = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, old)).unwrap();
    let home = HomeDouble::start_anywhere_in(dir.clone(), "Test home", clock.clone()).await;
    let new = link_port(&home);
    assert_ne!(new, old);

    // Without a lookup the phone only knows the old address (with one it
    // finds the new port by name: `tests/lookup.rs`, `tests/mdns.rs`).
    let mut options = options();
    options.connect_timeout = Duration::from_millis(300);
    let proxy = phone.proxy(options).await;
    wait_for(&proxy, |s| matches!(s.state, LinkState::Unreachable { .. })).await;
    drop(proxy);

    // The new port is the one remembered now, even once the old is free.
    let again = stop_for_good(home).await;
    assert_eq!(again, new);
    drop(squatter);
    let home = HomeDouble::start_anywhere_in(dir, "Test home", clock).await;
    assert_eq!(link_port(&home), new);
    home.stop().await;
}

#[tokio::test]
async fn the_limits_hold() {
    let home = HomeDouble::start("Test home").await;
    let phone = Phone::new();
    phone.join_as_member(&home).await;
    let mut options = options();
    options.limits.max_request_body = 1024;
    options.limits.max_response_body = 64 * 1024;
    options.limits.max_header_bytes = 8192;
    options.limits.max_headers = 32;
    options.limits.response_timeout = Duration::from_millis(500);
    let proxy = phone.proxy(options).await;
    connected(&proxy).await;
    let cookie = sign_in(&proxy).await;
    let headers = webview(&proxy, Some(&cookie));

    // Bodies.
    let mut http = Http::connect(proxy.addr()).await;
    let reply = http
        .send("POST", "/api/v1/echo", &headers, &[0u8; 2000])
        .await
        .unwrap();
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    let reply = get(&proxy, "/api/v1/big?sized", &headers).await;
    assert_eq!(reply.status, StatusCode::BAD_GATEWAY, "declared too large");
    let mut http = Http::connect(proxy.addr()).await;
    let streamed = http.send("GET", "/api/v1/big", &headers, b"").await;
    assert!(streamed.is_err(), "cut off past the limit");

    // A home that does not answer in time.
    let started = std::time::Instant::now();
    let reply = get(&proxy, "/api/v1/slow", &headers).await;
    assert_eq!(reply.status, StatusCode::GATEWAY_TIMEOUT);
    assert!(started.elapsed() < Duration::from_secs(3));

    // Headers.
    let mut big = headers.clone();
    big.push(("x-padding", "p".repeat(10 * 1024)));
    let mut http = Http::connect(proxy.addr()).await;
    let reply = http.send("GET", "/api/v1/echo", &big, b"").await.unwrap();
    assert_eq!(reply.status, StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
    let mut many = headers.clone();
    for i in 0..40 {
        many.push(("x-many", i.to_string()));
    }
    let mut http = Http::connect(proxy.addr()).await;
    let reply = http.send("GET", "/api/v1/echo", &many, b"").await.unwrap();
    assert_eq!(reply.status, StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);

    let targets = home.log.targets();
    assert!(
        !targets.iter().any(|t| t == "/api/v1/echo"),
        "nothing over a limit reached the home: {targets:?}"
    );
    home.stop().await;
}

#[tokio::test]
async fn streams_to_the_home_are_bounded() {
    let home = HomeDouble::start("Test home").await;
    let phone = Phone::new();
    phone.join_as_member(&home).await;
    let mut options = options();
    options.limits.max_streams = 2;
    options.limits.wait_for_home = Duration::from_millis(300);
    let proxy = phone.proxy(options).await;
    connected(&proxy).await;
    let cookie = sign_in(&proxy).await;
    let headers = webview(&proxy, Some(&cookie));

    // Two connections that asked the home something keep their streams.
    let mut held = Vec::new();
    for _ in 0..2 {
        let mut http = Http::connect(proxy.addr()).await;
        let reply = http
            .send("GET", "/api/v1/echo", &headers, b"")
            .await
            .unwrap();
        assert_eq!(reply.status, StatusCode::OK);
        held.push(http);
    }
    // A third waits briefly, then hears "not now".
    let reply = get(&proxy, "/api/v1/echo", &headers).await;
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply.header("retry-after"), Some("1"));
    // The UI does not need a stream.
    assert_eq!(get(&proxy, "/", &headers).await.status, StatusCode::OK);
    assert_eq!(home.log.all().len(), 2);

    // A connection that closes gives its stream back.
    drop(held.pop());
    let back = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let reply = get(&proxy, "/api/v1/echo", &headers).await;
            if reply.status == StatusCode::OK {
                return reply.status;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(back, StatusCode::OK);
    home.stop().await;
}

#[tokio::test]
async fn connections_are_bounded() {
    // A proxy nobody has used yet (no home needed: the UI answers).
    let phone = Phone::new();
    let mut options = options();
    options.limits.max_connections = 4;
    let proxy = phone.proxy(options).await;
    let headers = webview(&proxy, None);

    // The first four are held open; a fifth is closed at once.
    let mut held = Vec::new();
    for _ in 0..4 {
        let mut http = Http::connect(proxy.addr()).await;
        assert_eq!(
            http.send("GET", "/", &headers, b"").await.unwrap().status,
            StatusCode::OK
        );
        held.push(http);
    }
    let mut fifth = Http::connect(proxy.addr()).await;
    assert!(fifth.send("GET", "/", &headers, b"").await.is_err());
    drop(held.pop());
    let back = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut http = Http::connect(proxy.addr()).await;
            if let Ok(reply) = http.send("GET", "/", &headers, b"").await {
                return reply.status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(back, StatusCode::OK, "a closed connection frees its place");
}
