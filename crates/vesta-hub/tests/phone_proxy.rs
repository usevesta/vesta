//! The phone's whole path, in one process, on loopback: the Hub serving the
//! streams of the real link (`LinkHost`), a phone added with the code on the
//! panel, and the phone's local proxy (`vesta_link::proxy::PhoneProxy`) in
//! front of it, used the way the app's WebView uses it: sign in with the
//! one-time URL, read the devices, keep the WebSocket open and switch a
//! light, and hear it when the phone is removed.

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
use futures_util::{SinkExt, StreamExt};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use vesta_core::{Dashboard, HubConfig, PairingGrant, PhoneLink, PhoneRole};
use vesta_hub::{Hub, HubOptions, Registry};
use vesta_link::client::{self, ClientOptions, FileKeyStore};
use vesta_link::homes::Homes;
use vesta_link::proxy::{LinkState, LinkStatus, PhoneProxy, ProxyOptions, UiFiles};
use vesta_link::{LinkHost, LinkOptions};

const HOME: &str = r#"{
  "schema_version": 1,
  "home_name": "Test Home",
  "devices": [
    { "id": "living_room_light", "name": "Living Room Light", "room": "living_room",
      "driver": "sim", "config": { "model": "light", "latency_ms": 10 } }
  ]
}"#;

const DASHBOARD: &str = r#"{
  "schema_version": 1,
  "theme": { "preset": "default", "auto_dark_mode": true, "touch_scale": "large" },
  "kiosk": { "screensaver_timeout_sec": 120, "wake_on": [] },
  "pages": [{ "id": "home", "title": "Home", "grid_columns": 4, "widgets": [] }]
}"#;

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

fn temp_dir(prefix: &str) -> PathBuf {
    let name: String = vesta_link::SecretKey::generate().public().as_bytes()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dir = std::env::temp_dir().join(format!("{prefix}-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn wait_for(proxy: &PhoneProxy, want: impl Fn(&LinkStatus) -> bool) {
    let mut status = proxy.status();
    timeout(Duration::from_secs(10), async {
        loop {
            if want(&status.borrow_and_update()) {
                return;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("status now: {:?}", proxy.status().borrow().clone()));
}

/// One request on a new connection to the proxy, as the WebView sends it.
async fn get(
    proxy: &PhoneProxy,
    path: &str,
    cookie: Option<&str>,
) -> (StatusCode, HeaderMap, Value) {
    let tcp = TcpStream::connect(proxy.addr()).await.unwrap();
    let (mut http, connection) = http1::handshake(TokioIo::new(tcp)).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut request = Request::get(path)
        .header("host", proxy.addr().to_string())
        .header("origin", proxy.origin());
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    let response = http
        .send_request(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(Body::new(response.into_body()), 1 << 20)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, json)
}

/// The next message on the socket; `None` once it ends.
async fn next(ws: &mut WebSocketStream<TcpStream>) -> Option<Value> {
    loop {
        match timeout(Duration::from_secs(5), ws.next()).await.unwrap() {
            Some(Ok(Message::Text(text))) => return Some(serde_json::from_str(&text).unwrap()),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            _ => return None,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_webview_uses_the_home_through_the_phones_proxy() {
    let home_dir = temp_dir("vesta-hub-phone-proxy-home");
    let mut options = LinkOptions::new(&home_dir, "Test Home");
    options.bind = Some(loopback());
    let link = Arc::new(LinkHost::start(options).await.unwrap());
    let hub = Hub::start(
        &HubConfig::from_json(HOME).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &Registry::builtin(),
        HubOptions {
            phone_link: Some(Arc::clone(&link) as Arc<dyn PhoneLink>),
            ..HubOptions::default()
        },
    )
    .await
    .unwrap();

    // "Add a phone" for someone who lives here; the phone keeps the home.
    let ticket = link
        .open_window(PairingGrant {
            role: PhoneRole::Member,
            guest_until: None,
        })
        .await
        .unwrap();
    let phone_options = ClientOptions {
        bind: Some(loopback()),
    };
    let joined = client::pair(&ticket.link, "Kitchen phone", &phone_options)
        .await
        .unwrap();
    link.close_window().await;
    let added = link.phones().await.remove(0);
    let phone_dir = temp_dir("vesta-hub-phone-proxy-phone");
    let homes = Homes::open(&phone_dir, FileKeyStore::new(phone_dir.join("keys"))).unwrap();
    homes.add(joined).unwrap();

    // The app starts its proxy with its own UI, and signs the WebView in.
    let mut ui = UiFiles::new();
    ui.insert("index.html", "<!doctype html><title>the app</title>");
    let mut proxy_options = ProxyOptions::new(Arc::new(ui));
    proxy_options.client = phone_options;
    let proxy = PhoneProxy::start(proxy_options, Arc::new(homes))
        .await
        .unwrap();
    wait_for(&proxy, |s| s.state == LinkState::Connected).await;
    let url = proxy.login_url().unwrap();
    let path = url
        .as_str()
        .strip_prefix(&proxy.origin())
        .unwrap()
        .to_owned();
    let (status, headers, _) = get(&proxy, &path, None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = headers["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // The Hub's own routes, through the link: the devices, and no settings
    // for a member. The cookie never leaves the phone; the Hub decides by
    // the phone's key and role.
    let (status, headers, devices) = get(&proxy, "/api/v1/devices", Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(devices["devices"][0]["id"], "living_room_light");
    assert_eq!(
        headers["content-security-policy"],
        "default-src 'none'; frame-ancestors 'none'; sandbox"
    );
    let (status, _, _) = get(&proxy, "/api/v1/phones", Some(&cookie)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the Hub's role check");
    let (status, _, _) = get(&proxy, "/api/v1/devices", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "the proxy's cookie check");

    // The WebSocket the frontend keeps open: switch the light on.
    let mut request = format!("ws://{}/api/v1/ws", proxy.addr())
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", HeaderValue::from_str(&proxy.origin()).unwrap());
    request
        .headers_mut()
        .insert("cookie", HeaderValue::from_str(&cookie).unwrap());
    let tcp = TcpStream::connect(proxy.addr()).await.unwrap();
    let (mut ws, _) = tokio_tungstenite::client_async(request, tcp).await.unwrap();
    let snapshot = next(&mut ws).await.unwrap();
    assert_eq!(snapshot["type"], "snapshot");
    if snapshot["devices"][0]["online"] != true {
        loop {
            let message = next(&mut ws).await.unwrap();
            if message["type"] == "availability" && message["online"] == true {
                break;
            }
        }
    }
    let command = json!({
        "type": "command",
        "request_id": "c-1",
        "target": "living_room_light/main",
        "command": { "capability": "on_off", "action": "on" },
    });
    ws.send(Message::text(command.to_string())).await.unwrap();
    let result = loop {
        let message = next(&mut ws).await.expect("the socket ended");
        if message["type"] == "command_result" {
            break message;
        }
    };
    assert_eq!(result["request_id"], "c-1");
    assert_eq!(result["ok"], true, "{result}");

    // Removed from the panel: the socket ends, the app hears "removed",
    // and the API says so.
    link.remove_phone(&added.id).await.unwrap();
    let ended = timeout(Duration::from_secs(5), async {
        while let Some(Ok(_)) = ws.next().await {}
    })
    .await;
    assert!(ended.is_ok(), "the WebSocket must end");
    wait_for(&proxy, |s| s.state == LinkState::Removed).await;
    let (status, _, _) = get(&proxy, "/api/v1/devices", Some(&cookie)).await;
    assert_eq!(status, StatusCode::GONE);

    proxy.shutdown().await;
    drop(hub);
    link.shutdown().await;
    let _ = std::fs::remove_dir_all(home_dir);
    let _ = std::fs::remove_dir_all(phone_dir);
}
