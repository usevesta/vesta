//! End to end, in one process, on loopback: the real link (`LinkHost`), the
//! Hub serving the streams it hands over, and a phone (`vesta_link::client`)
//! that is added with the code on the panel and then uses the home: reads
//! the devices, switches a light over the WebSocket, and is cut off when it
//! is removed.

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::header::HOST;
use axum::http::{Request, StatusCode};
use futures_util::{SinkExt, StreamExt};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use vesta_core::{Dashboard, HubConfig, PairingGrant, PhoneLink, PhoneRole};
use vesta_hub::{Hub, HubOptions, Registry};
use vesta_link::client::{self, ClientOptions, ConnectError, HomeConnection};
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

fn temp_dir() -> PathBuf {
    // A fresh key's public half is as random as anything else here.
    let name: String = vesta_link::SecretKey::generate().public().as_bytes()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dir = std::env::temp_dir().join(format!("vesta-hub-phone-link-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// One stream to the home, as one plain byte pipe (what the phone's proxy
/// does with each HTTP connection of its app).
async fn stream(home: &HomeConnection) -> impl AsyncRead + AsyncWrite + Unpin + Send + 'static {
    let (send, recv) = home.open_stream().await.unwrap();
    tokio::io::join(recv, send)
}

/// The next message on the socket; `None` once it ends.
async fn next<S: AsyncRead + AsyncWrite + Unpin>(ws: &mut WebSocketStream<S>) -> Option<Value> {
    loop {
        match timeout(Duration::from_secs(5), ws.next()).await.unwrap() {
            Some(Ok(Message::Text(text))) => return Some(serde_json::from_str(&text).unwrap()),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            _ => return None,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paired_phone_uses_the_home_through_the_link_until_it_is_removed() {
    let dir = temp_dir();
    let mut options = LinkOptions::new(&dir, "Test Home");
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

    // "Add a phone" for someone who lives here; the phone scans the code.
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
    let home = client::connect(&joined.home, joined.key.clone(), &phone_options)
        .await
        .unwrap();

    // Plain HTTP on one stream: the devices, and no settings for a member.
    let (mut http, connection) = http1::handshake(TokioIo::new(stream(&home).await))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let get = |path: &str| {
        Request::get(path)
            .header(HOST, "home")
            .body(Body::empty())
            .unwrap()
    };
    let response = http.send_request(get("/api/v1/devices")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(Body::new(response.into_body()), 1 << 20)
        .await
        .unwrap();
    let devices: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(devices["devices"][0]["id"], "living_room_light");
    http.ready().await.unwrap();
    let response = http.send_request(get("/api/v1/phones")).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // The WebSocket on another stream: switch the light on.
    let (mut ws, _) = tokio_tungstenite::client_async("ws://home/api/v1/ws", stream(&home).await)
        .await
        .unwrap();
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
    let (mut result, mut lit) = (None, false);
    while result.is_none() || !lit {
        let message = next(&mut ws).await.expect("the socket ended");
        if message["type"] == "command_result" {
            result = Some(message);
        } else if message["type"] == "state"
            && message["target"] == "living_room_light/main"
            && message["capability"] == "on_off"
        {
            lit = message["state"]["on"] == true;
        }
    }
    let result = result.unwrap();
    assert_eq!(result["request_id"], "c-1");
    assert_eq!(result["ok"], true, "{result}");

    // Removed from the panel: the socket ends, the connection is closed
    // with "removed", and the phone cannot come back.
    link.remove_phone(&added.id).await.unwrap();
    let ended = timeout(Duration::from_secs(5), async {
        while let Some(Ok(_)) = ws.next().await {}
    })
    .await;
    assert!(ended.is_ok(), "the WebSocket must end");
    let why = timeout(Duration::from_secs(5), home.closed())
        .await
        .unwrap();
    assert_eq!(why, ConnectError::NotPaired);
    let again = client::connect(&joined.home, joined.key, &phone_options).await;
    assert_eq!(again.unwrap_err(), ConnectError::NotPaired);

    drop(hub);
    link.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}
