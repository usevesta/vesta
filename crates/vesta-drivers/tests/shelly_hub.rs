//! A Shelly device brought into a real Hub from the panel and switched,
//! end to end: found on the "home network" (a fixed list of pretend devices
//! on loopback), added through the Hub's session API, then controlled over
//! the WebSocket like the panel does. Nothing here talks to real hardware.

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
    AccountProviders, AccountSession, AccountStep, ClientMessage, Command, CommandRequest,
    Dashboard, EndpointType, FoundStatus, HubConfig, OnOffCommand, ServerMessage, Snapshot,
    async_trait,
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

fn heard(mock: &MockShelly) -> Heard {
    Heard {
        ip: Ipv4Addr::LOCALHOST,
        port: mock.addr().port(),
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vesta-shelly-hub-test-{}-{}",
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

#[tokio::test(flavor = "multi_thread")]
async fn a_shelly_plug_is_found_added_and_switched() {
    let plug = MockShelly::start(MockDevice::plug().with_name("Desk lamp"))
        .await
        .unwrap();
    let sensor = MockShelly::start(MockDevice::sensor()).await.unwrap();
    let dir = TempDir::new();
    let path = dir.0.join("config.json");
    fs::write(&path, HOME).unwrap();
    let shelly = ShellyDevices::with_finder(Arc::new(Fixed(vec![heard(&plug), heard(&sensor)])))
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
    let ServerMessage::Snapshot(first) = recv(&mut ws).await else {
        panic!("expected a snapshot first");
    };
    assert!(first.devices.is_empty());

    // Offered, with its own words.
    let (_, offered) = panel.call(Method::GET, "/api/v1/accounts", None).await;
    let offered: AccountProviders = serde_json::from_value(offered).unwrap();
    assert_eq!(offered.providers.len(), 1);
    assert_eq!(offered.providers[0].id, "shelly_devices");
    assert_eq!(offered.providers[0].name, "Shelly");

    // Looking, then the list.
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
    let listed: Vec<(&str, EndpointType, FoundStatus)> = found
        .iter()
        .map(|thing| (thing.name.as_str(), thing.kind, thing.status))
        .collect();
    assert_eq!(
        listed,
        [
            ("Desk lamp", EndpointType::Outlet, FoundStatus::Ready),
            (
                "Shelly PlusHT",
                EndpointType::Sensor,
                FoundStatus::Unsupported
            ),
        ]
    );

    // Added.
    let done = panel
        .session(
            Method::POST,
            &format!("/api/v1/account-sessions/{id}/add"),
            Some(json!({ "things": [found[0].id] })),
        )
        .await;
    assert_eq!(done.step, AccountStep::Done { added: 1 });
    let ServerMessage::Snapshot(snapshot) =
        until(&mut ws, |m| matches!(m, ServerMessage::Snapshot(_))).await
    else {
        unreachable!();
    };
    assert_eq!(snapshot.devices.len(), 1);
    let lamp = &snapshot.devices[0];
    assert_eq!(lamp.id, "desk_lamp");
    assert_eq!(lamp.name, "Desk lamp");
    let main = &lamp.endpoints[0];
    assert_eq!(main.id, "main");
    assert_eq!(main.endpoint_type, EndpointType::Outlet);
    assert!(main.capabilities.on_off.is_some());
    assert!(main.capabilities.power_meter.is_some());

    // It answers, and its power shows.
    until(&mut ws, |m| {
        matches!(m, ServerMessage::Availability(change) if change.device_id == "desk_lamp" && change.online)
    })
    .await;
    until(&mut ws, |m| {
        matches!(m, ServerMessage::State(change)
            if matches!(&change.state, vesta_core::CapabilityState::PowerMeter(p) if p.power_w == 0.0))
    })
    .await;

    // Switched on from the panel: confirmed, on, and drawing power.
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
    let (mut switched_on, mut drawing) = (false, false);
    loop {
        match recv(&mut ws).await {
            ServerMessage::State(change) => match &change.state {
                vesta_core::CapabilityState::OnOff(state) if state.on => switched_on = true,
                vesta_core::CapabilityState::PowerMeter(meter) if meter.power_w == 42.5 => {
                    drawing = true;
                }
                _ => {}
            },
            ServerMessage::CommandResult(result) => {
                assert!(result.ok, "{result:?}");
                assert!(switched_on && drawing, "confirmed before the state showed");
                break;
            }
            _ => {}
        }
    }
    assert!(plug.methods().contains(&"Switch.Set".to_owned()));
    let (_, devices) = panel.call(Method::GET, "/api/v1/devices", None).await;
    let devices: Snapshot = serde_json::from_value(devices).unwrap();
    let power = devices.devices[0].endpoints[0]
        .capabilities
        .power_meter
        .as_ref()
        .and_then(|meter| meter.state)
        .map(|state| state.power_w);
    assert_eq!(power, Some(42.5), "its power shows");

    // Saved for the next start, with what the device reported.
    let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let entry = &saved["devices"][0];
    assert_eq!(entry["driver"], "shelly");
    assert_eq!(entry["config"]["host"], plug.host());
    assert_eq!(entry["config"]["device_id"], plug.id());
    assert_eq!(
        entry["config"]["components"],
        json!([{ "type": "switch", "id": 0, "power": true }])
    );
    assert_eq!(entry["endpoints"]["main"]["type"], "outlet");

    // A scene keeps it "as it is now" (on), and runs it again later.
    let (status, captured) = panel
        .call(
            Method::POST,
            "/api/v1/scenes/capture",
            Some(json!({ "name": "Evening", "targets": ["desk_lamp/main"] })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{captured}");
    assert_eq!(captured["skipped"], json!([]), "{captured}");
    let scene = captured["scene"]["id"].as_str().unwrap().to_owned();

    // Renamed and given a room from the screen: the same device, still
    // switched by the same driver.
    let (status, renamed) = panel
        .call(
            Method::PATCH,
            "/api/v1/devices/desk_lamp",
            Some(json!({ "name": "Reading lamp", "room": { "kind": "new", "name": "Study" } })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    let ServerMessage::Snapshot(snapshot) =
        until(&mut ws, |m| matches!(m, ServerMessage::Snapshot(_))).await
    else {
        unreachable!();
    };
    assert_eq!(snapshot.devices[0].name, "Reading lamp");
    assert_eq!(snapshot.devices[0].endpoints[0].name, "Reading lamp");
    switch(&mut ws, "c-2", OnOffCommand::Off).await;
    let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["devices"][0]["name"], "Reading lamp");
    assert_eq!(saved["devices"][0]["room"], "study");
    assert_eq!(
        saved["devices"][0]["config"], entry["config"],
        "its settings are kept"
    );

    // The scene switches it back on.
    let (status, ran) = panel
        .call(
            Method::POST,
            &format!("/api/v1/scenes/{scene}/activate"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ran}");
    assert_eq!(ran["failed"], json!([]), "{ran}");
    assert_eq!(ran["missing"], json!([]), "{ran}");
    assert_eq!(plug.part("switch:0")["output"], true);
    let sets: Vec<Value> = plug
        .calls()
        .into_iter()
        .filter(|call| call.method == "Switch.Set")
        .map(|call| call.params)
        .collect();
    assert_eq!(
        sets,
        [
            json!({ "id": 0, "on": true }),
            json!({ "id": 0, "on": false }),
            json!({ "id": 0, "on": true })
        ]
    );

    // Nothing a client received says how the device is reached.
    {
        let seen = panel.seen.lock().unwrap();
        for hidden in [
            plug.host(),
            plug.id(),
            "\"driver\"".to_owned(),
            "\"config\"".to_owned(),
        ] {
            assert!(!seen.contains(&hidden), "{hidden} reached a client");
        }
    }

    // Removed from the screen: its loop stops and its push connection
    // closes; nothing is sent to the device any more.
    assert_eq!(plug.open_channels(), 1, "it listens to the device");
    let (status, _) = panel
        .call(Method::DELETE, "/api/v1/devices/desk_lamp", None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while plug.open_channels() > 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the push connection stayed open"
        );
        sleep(Duration::from_millis(20)).await;
    }
    let after = plug.calls().len();
    sleep(Duration::from_millis(1_500)).await;
    assert_eq!(plug.calls().len(), after, "the device is still asked");
    let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["devices"], json!([]));
    // The scene keeps its step; the thing is reported missing.
    let (_, ran) = panel
        .call(
            Method::POST,
            &format!("/api/v1/scenes/{scene}/activate"),
            None,
        )
        .await;
    assert_eq!(ran["missing"], json!(["desk_lamp/main"]), "{ran}");
    assert_eq!(plug.calls().len(), after);
}

/// Sends one on/off command over the WebSocket and waits for its result.
async fn switch(ws: &mut Ws, request_id: &str, action: OnOffCommand) {
    let command = ClientMessage::Command(CommandRequest {
        request_id: request_id.to_owned(),
        target: "desk_lamp/main".parse().unwrap(),
        command: Command::OnOff(action),
        confirmed: false,
    });
    ws.send(Message::text(serde_json::to_string(&command).unwrap()))
        .await
        .unwrap();
    let ServerMessage::CommandResult(result) =
        until(ws, |m| matches!(m, ServerMessage::CommandResult(_))).await
    else {
        unreachable!();
    };
    assert!(result.ok, "{result:?}");
}
