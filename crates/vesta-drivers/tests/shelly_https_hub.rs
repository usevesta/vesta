//! A Shelly that left the factory with firmware 2.0.0 or later (HTTPS
//! only, plain HTTP redirected) brought into a real Hub from the panel,
//! end to end: found, added through the Hub's session API with its key
//! pinned in its saved entry, switched over the WebSocket over HTTPS only,
//! and nothing a client received carries its key. Nothing here talks to
//! real hardware.

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tower::ServiceExt;
use vesta_core::{
    AccountSession, AccountStep, CapabilityState, ClientMessage, Command, CommandRequest,
    Dashboard, FoundStatus, HubConfig, OnOffCommand, OnOffState, ServerMessage, async_trait,
};
use vesta_driver_shelly::ShellyDevices;
use vesta_driver_shelly::discovery::{Finder, Heard};
use vesta_driver_shelly::mock::{MockDevice, MockShelly};
use vesta_drivers::Registry;
use vesta_hub::{ApiAuth, Hub, HubOptions, JsonConfigStore, bind_loopback};

const HOME: &str = r#"{ "schema_version": 1, "home_name": "Test Home", "devices": [] }"#;

const DASHBOARD: &str = r#"{
  "schema_version": 1,
  "theme": { "preset": "glass-dark", "auto_dark_mode": true, "touch_scale": "large" },
  "kiosk": { "screensaver_timeout_sec": 120 },
  "pages": [{ "id": "home", "title": "Home", "grid_columns": 4, "widgets": [] }]
}"#;

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Hears exactly these devices.
struct Fixed(Vec<Heard>);

#[async_trait]
impl Finder for Fixed {
    async fn find(&self, _within: Duration) -> Vec<Heard> {
        self.0.clone()
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vesta-shelly-https-hub-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The panel's HTTP calls, remembering every body it was sent.
struct Panel {
    router: Router,
    seen: std::sync::Mutex<String>,
}

impl Panel {
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1");
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        self.seen.lock().unwrap().push_str(&text);
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn session(&self, method: Method, path: &str, body: Option<Value>) -> AccountSession {
        let (status, body) = self.call(method, path, body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_value(body).unwrap()
    }
}

async fn recv(ws: &mut Ws) -> ServerMessage {
    loop {
        let message = timeout(Duration::from_secs(10), ws.next())
            .await
            .expect("no message within 10 s")
            .expect("connection closed")
            .unwrap();
        if let Message::Text(text) = message {
            return serde_json::from_str(text.as_str()).unwrap();
        }
    }
}

async fn until(ws: &mut Ws, wanted: impl Fn(&ServerMessage) -> bool) -> ServerMessage {
    loop {
        let message = recv(ws).await;
        if wanted(&message) {
            return message;
        }
    }
}

fn lamp_is(message: &ServerMessage, on: bool) -> bool {
    matches!(message, ServerMessage::State(change)
        if change.target.to_string() == "desk_lamp/main"
            && change.state == CapabilityState::OnOff(OnOffState { on }))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_asks_for_https_is_added_pinned_and_switched() {
    let plug = MockShelly::start(MockDevice::plug().with_name("Desk lamp").factory_2())
        .await
        .unwrap();
    let pin = plug.key_pin().unwrap().to_base64();
    let dir = TempDir::new();
    let path = dir.0.join("config.json");
    fs::write(&path, HOME).unwrap();
    let shelly = ShellyDevices::with_finder(Arc::new(Fixed(vec![Heard {
        ip: Ipv4Addr::LOCALHOST,
        port: plug.addr().port(),
    }])))
    .with_waits(Duration::from_millis(20), Duration::from_secs(1));
    let hub = Hub::start(
        &HubConfig::from_json(HOME).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &Registry::builtin(),
        HubOptions {
            auth: ApiAuth::Disabled,
            ..HubOptions::default()
        },
    )
    .await
    .unwrap()
    .with_config_store(JsonConfigStore::new(&path))
    .with_accounts(vec![Arc::new(shelly)]);
    let panel = Panel {
        router: hub.router(),
        seen: std::sync::Mutex::new(String::new()),
    };
    let listener = bind_loopback(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(hub.serve(listener, std::future::pending()));
    let (mut ws, _) = connect_async(format!("ws://{addr}/api/v1/ws"))
        .await
        .unwrap();
    let ServerMessage::Snapshot(_) = recv(&mut ws).await else {
        panic!("expected a snapshot first");
    };

    let session = panel
        .session(
            Method::POST,
            "/api/v1/accounts/shelly_devices/sessions",
            None,
        )
        .await;
    let id = session.id;
    let mut step = session.step;
    let found = loop {
        match step {
            AccountStep::Working { .. } => {
                sleep(Duration::from_millis(30)).await;
                step = panel
                    .session(Method::GET, &format!("/api/v1/account-sessions/{id}"), None)
                    .await
                    .step;
            }
            AccountStep::Review { found } => break found,
            other => panic!("unexpected {other:?}"),
        }
    };
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "Desk lamp");
    assert_eq!(found[0].status, FoundStatus::Ready);
    let done = panel
        .session(
            Method::POST,
            &format!("/api/v1/account-sessions/{id}/add"),
            Some(json!({ "things": [found[0].id] })),
        )
        .await;
    assert_eq!(done.step, AccountStep::Done { added: 1 });

    // Saved with its key and its port, for the next start.
    let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let entry = &saved["devices"][0];
    assert_eq!(entry["id"], "desk_lamp");
    assert_eq!(entry["config"]["https"]["public_key_sha256"], pin);
    assert_eq!(
        entry["config"]["https"]["port"],
        u64::from(plug.https_port().unwrap())
    );

    // Running: it answers, and it is switched over HTTPS only.
    until(&mut ws, |m| {
        matches!(m, ServerMessage::Availability(change) if change.device_id == "desk_lamp" && change.online)
    })
    .await;
    let command = ClientMessage::Command(CommandRequest {
        request_id: "c-1".to_owned(),
        target: "desk_lamp/main".parse().unwrap(),
        command: Command::OnOff(OnOffCommand::On),
        confirmed: false,
    });
    ws.send(Message::text(serde_json::to_string(&command).unwrap()))
        .await
        .unwrap();
    // The new state shows before the command is confirmed.
    let mut switched_on = false;
    loop {
        let message = recv(&mut ws).await;
        switched_on |= lamp_is(&message, true);
        if let ServerMessage::CommandResult(result) = message {
            assert!(result.ok, "{result:?}");
            assert!(switched_on, "confirmed before the state showed");
            break;
        }
    }
    let calls = plug.calls();
    assert!(
        calls
            .iter()
            .any(|c| c.channel == "https" && c.method == "Switch.Set"),
        "{calls:?}"
    );
    assert!(
        calls
            .iter()
            .all(|c| c.channel == "https" || c.channel == "wss"),
        "only the search's first question went plain, and was redirected: {calls:?}"
    );

    // Nothing a client received carries its key or how it is reached.
    let (_, devices) = panel.call(Method::GET, "/api/v1/devices", None).await;
    assert!(devices.is_object());
    let seen = panel.seen.lock().unwrap();
    for hidden in [pin.as_str(), "public_key_sha256", "\"https\"", "\"config\""] {
        assert!(!seen.contains(hidden), "{hidden} reached a client");
    }
}
