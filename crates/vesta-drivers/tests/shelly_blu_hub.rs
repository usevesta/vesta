//! A Shelly BLU door sensor brought into a real Hub from the panel, end to
//! end: a pretend Shelly device on loopback that hears it is found, the
//! door is added through the Hub's session API (the device that hears it
//! comes along), and the door opening shows over the WebSocket like the
//! panel sees it. Nothing here talks to real hardware.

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
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tower::ServiceExt;
use vesta_core::{
    AccountSession, AccountStep, CapabilityState, ContactState, Dashboard, EndpointType,
    FoundStatus, HubConfig, ServerMessage, async_trait,
};
use vesta_driver_shelly::ShellyDevices;
use vesta_driver_shelly::discovery::{Finder, Heard};
use vesta_driver_shelly::mock::{DOOR, LOCKED_DOOR, MockDevice, MockShelly, NEW_HT};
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
            "vesta-shelly-blu-hub-test-{}-{}",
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

fn door_is(message: &ServerMessage, open: bool) -> bool {
    matches!(message, ServerMessage::State(change)
        if change.target.to_string() == "front_door/main"
            && change.state == CapabilityState::Contact(ContactState { open }))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_door_sensor_is_found_added_and_seen_opening() {
    let gateway = MockShelly::start(MockDevice::gateway()).await.unwrap();
    let dir = TempDir::new();
    let path = dir.0.join("config.json");
    fs::write(&path, HOME).unwrap();
    let shelly = ShellyDevices::with_finder(Arc::new(Fixed(vec![Heard {
        ip: Ipv4Addr::LOCALHOST,
        port: gateway.addr().port(),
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
    let ServerMessage::Snapshot(first) = recv(&mut ws).await else {
        panic!("expected a snapshot first");
    };
    assert!(first.devices.is_empty());

    // Looking, then the list: the device and the two sensors it hears.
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
            ("Front door", EndpointType::Sensor, FoundStatus::Ready),
            ("Hallway motion", EndpointType::Sensor, FoundStatus::Ready),
            ("Shelly Mini1PMG3", EndpointType::Switch, FoundStatus::Ready),
        ]
    );

    // Only the door is chosen: the device that hears it comes along.
    let done = panel
        .session(
            Method::POST,
            &format!("/api/v1/account-sessions/{id}/add"),
            Some(json!({ "things": [found[0].id] })),
        )
        .await;
    assert_eq!(done.step, AccountStep::Done { added: 2 });
    let ServerMessage::Snapshot(snapshot) =
        until(&mut ws, |m| matches!(m, ServerMessage::Snapshot(_))).await
    else {
        unreachable!();
    };
    let ids: Vec<&str> = snapshot.devices.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    let door = snapshot
        .devices
        .iter()
        .find(|device| device.id == "front_door")
        .expect("the door is in the home");
    assert_eq!(door.name, "Front door");
    assert_eq!(door.endpoints.len(), 1);
    assert_eq!(door.endpoints[0].endpoint_type, EndpointType::Sensor);
    assert!(door.endpoints[0].capabilities.contact.is_some());
    assert!(door.endpoints[0].capabilities.battery.is_some());

    // Heard, closed; then it opens.
    let ServerMessage::Availability(heard) = until(&mut ws, |m| {
        matches!(m, ServerMessage::Availability(change) if change.device_id == "front_door" && change.online)
    })
    .await
    else {
        unreachable!();
    };
    // Last heard a minute ago (the pretend device heard it then), not when
    // the Hub started.
    let last_heard = heard.last_seen.expect("when it was last heard");
    let ago = vesta_core::Timestamp::now().as_second() - last_heard.as_second();
    assert!((55..=70).contains(&ago), "last heard {ago} s ago");
    until(&mut ws, |m| door_is(m, false)).await;
    let (_, devices) = panel.call(Method::GET, "/api/v1/devices", None).await;
    let devices: vesta_core::Snapshot = serde_json::from_value(devices).unwrap();
    let door = devices
        .devices
        .iter()
        .find(|device| device.id == "front_door")
        .unwrap();
    assert_eq!(
        door.last_seen,
        Some(last_heard),
        "the same in the list of things"
    );
    gateway.hear(DOOR, &[(45, json!(true))]);
    until(&mut ws, |m| door_is(m, true)).await;

    // (A device that stops answering takes its sensors with it: the
    // driver's own tests show it with short waits.)

    // Saved for the next start: its address and what it reports, no key.
    let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let entry = saved["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|device| device["id"] == "front_door")
        .unwrap();
    assert_eq!(entry["driver"], "shelly");
    assert_eq!(
        entry["config"],
        json!({ "blu": { "addr": DOOR, "model": 2, "parts": ["contact", "battery"] } })
    );

    // Nothing a client received says how the sensor is reached.
    let seen = panel.seen.lock().unwrap();
    for hidden in [DOOR, "\"blu\"", "\"driver\"", "\"config\""] {
        assert!(!seen.contains(hidden), "{hidden} reached a client");
    }
}

/// A new sensor paired from the panel through a Shelly device already in
/// the home ("Connect an app" → "Shelly BLU"), then heard like any other.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_sensor_is_paired_from_the_panel_and_heard() {
    let gateway = MockShelly::start(MockDevice::gateway_with_new_sensors())
        .await
        .unwrap();
    let home = json!({
        "schema_version": 1, "home_name": "Test Home",
        "devices": [{
            "id": "hall_switch", "name": "Hall switch", "driver": "shelly",
            "config": { "host": gateway.host(), "device_id": gateway.id(),
                        "components": [{ "type": "switch", "id": 0, "power": true }] }
        }]
    })
    .to_string();
    let dir = TempDir::new();
    let path = dir.0.join("config.json");
    fs::write(&path, &home).unwrap();
    let pairing = vesta_driver_shelly::blu::BluPairing::new().with_waits(
        Duration::from_secs(1),
        1,
        Duration::from_millis(500),
    );
    let hub = Hub::start(
        &HubConfig::from_json(&home).unwrap(),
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
    .with_accounts(vec![Arc::new(pairing)]);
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
    // Online already in the first snapshot, or a moment later.
    let ServerMessage::Snapshot(first) = recv(&mut ws).await else {
        panic!("expected a snapshot first");
    };
    if !first
        .devices
        .iter()
        .any(|d| d.id == "hall_switch" && d.online)
    {
        until(&mut ws, |m| {
            matches!(m, ServerMessage::Availability(change) if change.device_id == "hall_switch" && change.online)
        })
        .await;
    }

    let session = panel
        .session(
            Method::POST,
            "/api/v1/accounts/shelly_blu_sensors/sessions",
            None,
        )
        .await;
    let id = session.id;
    let mut step = session.step;
    let found = loop {
        match step {
            AccountStep::Working { .. } => {
                sleep(Duration::from_millis(50)).await;
                step = panel
                    .session(Method::GET, &format!("/api/v1/account-sessions/{id}"), None)
                    .await
                    .step;
            }
            AccountStep::Review { found } => break found,
            other => panic!("unexpected {other:?}"),
        }
    };
    let listed: Vec<(&str, FoundStatus, bool)> = found
        .iter()
        .map(|thing| (thing.name.as_str(), thing.status, thing.note.is_some()))
        .collect();
    assert_eq!(
        listed,
        [
            ("Shelly BLU HT", FoundStatus::Ready, false),
            ("Shelly BLU DoorWindow", FoundStatus::Unsupported, true),
        ]
    );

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
    assert!(snapshot.devices.iter().any(|d| d.id == "shelly_blu_ht"));

    // It speaks: the device that hears it passes it on, as for any other
    // (as soon as the device has read which sensor is which again).
    let mut tries = 0;
    loop {
        gateway.hear(NEW_HT, &[(0x45, json!(21.5)), (0x2E, json!(40))]);
        let heard = timeout(
            Duration::from_millis(700),
            until(&mut ws, |m| {
                matches!(m, ServerMessage::State(change)
                    if change.target.to_string() == "shelly_blu_ht/main"
                        && change.state == CapabilityState::Temperature(vesta_core::TemperatureState { celsius: 21.5 }))
            }),
        )
        .await;
        if heard.is_ok() {
            break;
        }
        tries += 1;
        assert!(tries < 20, "the new sensor was never heard");
    }
    assert!(gateway.has_blu(NEW_HT));
    assert!(!gateway.has_blu(LOCKED_DOOR));
}
