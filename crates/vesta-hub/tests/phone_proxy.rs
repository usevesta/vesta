//! The phone's whole path, in one process, on loopback: the Hub serving the
//! streams of the real link (`LinkHost`), a phone added with the code on the
//! panel, and the phone's local proxy (`vesta_link::proxy::PhoneProxy`) in
//! front of it, used the way the app's WebView uses it: sign in with the
//! one-time URL, read the devices, keep the WebSocket open and switch a
//! light, and hear it when the phone is removed. And the home's name as it
//! is now, wherever a phone hears it.

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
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
use vesta_link::client::{self, ClientOptions, FileKeyStore, Joined};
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

/// A new home (`vesta-hubd --home` on an empty folder): no name yet.
const NEW_HOME: &str =
    r#"{ "schema_version": 1, "home_name": "", "setup": "pending", "devices": [] }"#;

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
async fn send(
    proxy: &PhoneProxy,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    json: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let tcp = TcpStream::connect(proxy.addr()).await.unwrap();
    let (mut http, connection) = http1::handshake(TokioIo::new(tcp)).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", proxy.addr().to_string())
        .header("origin", proxy.origin());
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    let body = match json {
        Some(json) => {
            request = request.header("content-type", "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let response = http
        .send_request(request.body(body).unwrap())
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

async fn get(
    proxy: &PhoneProxy,
    path: &str,
    cookie: Option<&str>,
) -> (StatusCode, HeaderMap, Value) {
    send(proxy, Method::GET, path, cookie, None).await
}

/// "Add a phone" for `role`, and a phone that scans the code.
async fn join(link: &LinkHost, role: PhoneRole, name: &str) -> Joined {
    let ticket = link
        .open_window(PairingGrant {
            role,
            guest_until: None,
        })
        .await
        .unwrap();
    let joined = client::pair(&ticket.link, name, &phone_options())
        .await
        .unwrap();
    link.close_window().await;
    joined
}

fn phone_options() -> ClientOptions {
    ClientOptions {
        bind: Some(loopback()),
    }
}

/// The app's proxy for the active home in `homes`, connected, and the
/// WebView signed in: the cookie.
async fn start_proxy(homes: Arc<Homes>) -> (PhoneProxy, String) {
    let mut ui = UiFiles::new();
    ui.insert("index.html", "<!doctype html><title>the app</title>");
    let mut proxy_options = ProxyOptions::new(Arc::new(ui));
    proxy_options.client = phone_options();
    let proxy = PhoneProxy::start(proxy_options, homes).await.unwrap();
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
    (proxy, cookie)
}

/// What `homes.json` calls the home, once it says `want`.
async fn wait_for_name(homes: &Homes, hub: &vesta_link::EndpointId, want: &str) {
    let named = timeout(Duration::from_secs(10), async {
        loop {
            if homes.get(hub).unwrap().home.home_name == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        named.is_ok(),
        "the phone calls the home {:?}, not {want:?}",
        homes.get(hub).unwrap().home.home_name
    );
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
    // The link starts with a name of its own (`vesta-hubd --home-name`'s
    // default); the Hub tells it the home's.
    let mut options = LinkOptions::new(&home_dir, "Home");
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
    assert_eq!(joined.home.home_name, "Test Home", "the home's own name");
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phones_hear_the_name_the_home_has_now() {
    // A new home: the link starts before the home has a name, as
    // `vesta-hubd --home` does on an empty folder.
    let home_dir = temp_dir("vesta-hub-home-name-home");
    let mut options = LinkOptions::new(&home_dir, "Home");
    options.bind = Some(loopback());
    let link = Arc::new(LinkHost::start(options).await.unwrap());
    let hub = Hub::start(
        &HubConfig::from_json(NEW_HOME).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &Registry::builtin(),
        HubOptions {
            phone_link: Some(Arc::clone(&link) as Arc<dyn PhoneLink>),
            ..HubOptions::default()
        },
    )
    .await
    .unwrap();

    // An admin's phone joins before the first run names the home.
    let joined = join(&link, PhoneRole::Admin, "Admin phone").await;
    assert_eq!(joined.home.home_name, "Home");
    let hub_id = joined.home.hub;
    let phone_dir = temp_dir("vesta-hub-home-name-phone");
    let homes =
        Arc::new(Homes::open(&phone_dir, FileKeyStore::new(phone_dir.join("keys"))).unwrap());
    homes.add(joined).unwrap();
    let (proxy, cookie) = start_proxy(Arc::clone(&homes)).await;

    // The first run names it, from that phone.
    let (status, _, home) = send(
        &proxy,
        Method::PATCH,
        "/api/v1/home",
        Some(&cookie),
        Some(json!({ "name": "Casa de prueba" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{home}");
    assert_eq!(home["name"], "Casa de prueba");

    // A phone that joins now is told that name.
    let member = join(&link, PhoneRole::Member, "Kitchen phone").await;
    assert_eq!(member.home.home_name, "Casa de prueba");

    // The phone that joined before learns it the next time it connects.
    proxy.shutdown().await;
    let (proxy, cookie) = start_proxy(Arc::clone(&homes)).await;
    wait_for_name(&homes, &hub_id, "Casa de prueba").await;

    // Renamed while that phone is connected, which has a name for the
    // home of its own: phones that join hear the new name at once, this
    // one on its next connection, and its own name still wins on screen.
    homes.rename(&hub_id, "Mi casa").unwrap();
    let (status, _, _) = send(
        &proxy,
        Method::PATCH,
        "/api/v1/home",
        Some(&cookie),
        Some(json!({ "name": "Casa de la playa" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let another = join(&link, PhoneRole::Member, "Hall tablet").await;
    assert_eq!(another.home.home_name, "Casa de la playa");
    assert_eq!(
        homes.get(&hub_id).unwrap().home.home_name,
        "Casa de prueba",
        "learnt when it connects, not while connected"
    );
    proxy.shutdown().await;
    let (proxy, _) = start_proxy(Arc::clone(&homes)).await;
    wait_for_name(&homes, &hub_id, "Casa de la playa").await;
    assert_eq!(homes.get(&hub_id).unwrap().display_name(), "Mi casa");

    proxy.shutdown().await;
    drop(hub);
    link.shutdown().await;
    let _ = std::fs::remove_dir_all(home_dir);
    let _ = std::fs::remove_dir_all(phone_dir);
}
