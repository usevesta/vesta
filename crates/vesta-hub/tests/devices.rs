//! "Things" end to end: a real Hub with simulated devices and a real config
//! file, changed over HTTP like the panel does, watched over WebSocket like
//! every other screen, and started again from the saved file.

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tower::ServiceExt;
use vesta_core::{
    Dashboard, DeviceConfig, DeviceId, HubConfig, RoomConfig, RoomId, ServerMessage, Snapshot,
};
use vesta_hub::{ApiAuth, ConfigStore, Hub, HubOptions, JsonConfigStore, Registry, bind_loopback};

/// Laid out the usual way, with things this build does not know about.
const HOME: &str = r#"{
  "schema_version": 1,
  "home_name": "Test Home",
  "future_setting": { "kept": true },
  "devices": [
    {
      "id": "living_room_light",
      "name": "Living Room Light",
      "room": "living_room",
      "driver": "sim",
      "config": { "model": "light", "latency_ms": 10 }
    },
    {
      "id": "living_room_fan",
      "name": "Living Room Fan",
      "room": "living_room",
      "driver": "sim",
      "config": { "model": "ceiling_fan", "latency_ms": 10 },
      "endpoints": {
        "fan": { "name": "Ceiling Fan" },
        "light": { "name": "Fan Light" }
      }
    },
    {
      "id": "hall_plug",
      "name": "Hall Plug",
      "room": "entrance",
      "driver": "sim",
      "config": { "model": "smart_plug", "latency_ms": 10 }
    }
  ]
}
"#;

const DASHBOARD: &str = r#"{
  "schema_version": 1,
  "theme": { "preset": "glass-dark", "auto_dark_mode": true, "touch_scale": "large" },
  "kiosk": { "screensaver_timeout_sec": 120 },
  "pages": [{ "id": "home", "title": "Home", "grid_columns": 4, "widgets": [
    { "type": "light-control", "target": "living_room_light/main", "col_span": 2, "row_span": 1 },
    { "type": "outlet-control", "target": "hall_plug/main", "col_span": 2, "row_span": 1 }
  ] }]
}"#;

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vesta-hub-devices-test-{}-{}",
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

/// A Hub started from `config` (the file's text), sign-in off.
async fn hub_from(config: &str) -> Hub {
    Hub::start(
        &HubConfig::from_json(config).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &Registry::builtin(),
        HubOptions {
            auth: ApiAuth::Disabled,
            ..HubOptions::default()
        },
    )
    .await
    .unwrap()
}

async fn serve(hub: Hub) -> SocketAddr {
    let listener = bind_loopback("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(hub.serve(listener, std::future::pending()));
    addr
}

async fn connect(addr: SocketAddr) -> Ws {
    let (ws, _) = connect_async(format!("ws://{addr}/api/v1/ws"))
        .await
        .unwrap();
    ws
}

/// The next `snapshot` and the text it came as, skipping updates.
async fn next_snapshot(ws: &mut Ws) -> (Snapshot, String) {
    loop {
        let message = timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("no message within 5 s")
            .expect("connection closed")
            .unwrap();
        if let Message::Text(text) = message
            && let ServerMessage::Snapshot(snapshot) = serde_json::from_str(text.as_str()).unwrap()
        {
            return (snapshot, text.to_string());
        }
    }
}

struct Answer {
    status: StatusCode,
    text: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap()
    }
}

async fn call(router: &Router, method: Method, path: &str, body: Option<Value>) -> Answer {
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
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    Answer {
        status,
        text: String::from_utf8(bytes.to_vec()).unwrap(),
    }
}

async fn snapshot(router: &Router) -> Snapshot {
    serde_json::from_value(
        call(router, Method::GET, "/api/v1/devices", None)
            .await
            .json(),
    )
    .unwrap()
}

fn names(snapshot: &Snapshot) -> Vec<(String, String, Option<String>)> {
    snapshot
        .devices
        .iter()
        .map(|device| {
            (
                device.id.to_string(),
                device.name.clone(),
                device.room.as_ref().map(ToString::to_string),
            )
        })
        .collect()
}

fn room_names(snapshot: &Snapshot) -> BTreeMap<String, String> {
    snapshot
        .rooms
        .iter()
        .map(|room| (room.id.to_string(), room.name.clone()))
        .collect()
}

/// `HOME`'s entry for one device, as written.
fn entry(text: &str, id: &str) -> String {
    let start = text
        .find(&format!("    {{\n      \"id\": \"{id}\""))
        .unwrap();
    let end = start + text[start..].find("\n    }").unwrap() + "\n    }".len();
    text[start..end].to_owned()
}

fn assert_nothing_secret(text: &str) {
    for hidden in [
        "\"config\"",
        "\"driver\"",
        "\"model\"",
        "latency_ms",
        "smart_plug",
    ] {
        assert!(!text.contains(hidden), "{hidden} reached a client: {text}");
    }
}

#[tokio::test]
async fn renaming_and_moving_reaches_every_screen_and_the_file() {
    let dir = TempDir::new();
    let path = dir.0.join("config.json");
    fs::write(&path, HOME).unwrap();
    let hub = hub_from(HOME)
        .await
        .with_config_store(JsonConfigStore::new(&path));
    let router = hub.router();
    let addr = serve(hub).await;
    let mut wall = connect(addr).await;
    let mut phone = connect(addr).await;
    for ws in [&mut wall, &mut phone] {
        let (first, _) = next_snapshot(ws).await;
        assert_eq!(room_names(&first)["living_room"], "Living room");
    }

    // The light gets a new name, and a room typed in plain words.
    let changed = call(
        &router,
        Method::PATCH,
        "/api/v1/devices/living_room_light",
        Some(json!({
            "name": "Luz del sofá",
            "room": { "kind": "new", "name": "Habitación de invitados" }
        })),
    )
    .await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.text);
    assert_nothing_secret(&changed.text);
    let device = changed.json();
    assert_eq!(device["name"], "Luz del sofá");
    assert_eq!(device["endpoints"][0]["name"], "Luz del sofá");
    let room = device["room"].as_str().unwrap().to_owned();

    // Every screen is sent the home as it is now.
    for ws in [&mut wall, &mut phone] {
        let (now, text) = next_snapshot(ws).await;
        assert_nothing_secret(&text);
        let light = &now.devices[0];
        assert_eq!(light.name, "Luz del sofá");
        assert_eq!(
            light.endpoints[0].name, "Luz del sofá",
            "what its tile shows"
        );
        assert_eq!(light.room.as_ref().unwrap().as_str(), room);
        assert_eq!(room_names(&now)[&room], "Habitación de invitados");
        assert!(now.devices[0].endpoints[0].capabilities.on_off.is_some());
    }

    // The fan's light, one part of it, is renamed on its own; the fan
    // moves to that room by its name, in other letters.
    let fan = call(
        &router,
        Method::PATCH,
        "/api/v1/devices/living_room_fan",
        Some(json!({
            "room": { "kind": "new", "name": "HABITACIÓN DE INVITADOS" },
            "endpoints": { "light": { "name": "Luz del ventilador" } }
        })),
    )
    .await;
    assert_eq!(fan.status, StatusCode::OK, "{}", fan.text);
    let now = snapshot(&router).await;
    assert_eq!(
        names(&now),
        [
            (
                "living_room_light".to_owned(),
                "Luz del sofá".to_owned(),
                Some(room.clone())
            ),
            (
                "living_room_fan".to_owned(),
                "Living Room Fan".to_owned(),
                Some(room.clone())
            ),
            (
                "hall_plug".to_owned(),
                "Hall Plug".to_owned(),
                Some("entrance".to_owned())
            ),
        ]
    );
    let parts: Vec<&str> = now.devices[1]
        .endpoints
        .iter()
        .map(|endpoint| endpoint.name.as_str())
        .collect();
    assert_eq!(parts, ["Ceiling Fan", "Luz del ventilador"]);
    // The living room has nothing in it any more: it is not offered.
    assert!(!room_names(&now).contains_key("living_room"));

    // The file: those two entries changed, every other byte as it was.
    let on_disk = fs::read_to_string(&path).unwrap();
    assert_eq!(entry(&on_disk, "hall_plug"), entry(HOME, "hall_plug"));
    let head = &HOME[..HOME.find("  \"devices\"").unwrap()];
    assert!(on_disk.starts_with(head), "{on_disk}");
    assert!(on_disk.ends_with("\n  ]\n}\n"));
    let saved = HubConfig::from_json(&on_disk).unwrap();
    let saved_room = RoomId::new(room.as_str()).unwrap();
    assert_eq!(saved.room_name(&saved_room), "Habitación de invitados");
    assert_eq!(saved.devices[0].name, "Luz del sofá");
    assert_eq!(
        saved.devices[0].config,
        json!({ "model": "light", "latency_ms": 10 })
    );
    assert_eq!(saved.devices[0].driver, "sim");
    let saved_doc: Value = serde_json::from_str(&on_disk).unwrap();
    assert_eq!(saved_doc["future_setting"], json!({ "kept": true }));
    assert_eq!(
        saved_doc["devices"][1]["endpoints"],
        json!({ "fan": { "name": "Ceiling Fan" }, "light": { "name": "Luz del ventilador" } })
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the file holds device keys");
    }

    // A restart finds the home as it was left.
    let again = hub_from(&on_disk).await;
    let restarted = snapshot(&again.router()).await;
    assert_eq!(names(&restarted), names(&now));
    assert_eq!(room_names(&restarted), room_names(&now));
}

#[tokio::test]
async fn a_removed_thing_is_gone_and_stays_gone() {
    let dir = TempDir::new();
    let path = dir.0.join("config.json");
    fs::write(&path, HOME).unwrap();
    let hub = hub_from(HOME)
        .await
        .with_config_store(JsonConfigStore::new(&path));
    let router = hub.router();
    let addr = serve(hub).await;
    let mut wall = connect(addr).await;
    next_snapshot(&mut wall).await;
    let dashboard = call(&router, Method::GET, "/api/v1/dashboard", None)
        .await
        .text;

    let removed = call(&router, Method::DELETE, "/api/v1/devices/hall_plug", None).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
    assert!(removed.text.is_empty());

    let (now, _) = next_snapshot(&mut wall).await;
    let ids: Vec<&str> = now
        .devices
        .iter()
        .map(|device| device.id.as_str())
        .collect();
    assert_eq!(ids, ["living_room_light", "living_room_fan"]);
    assert!(!room_names(&now).contains_key("entrance"));
    // Commands to it are not routed any more.
    let gone = call(&router, Method::DELETE, "/api/v1/devices/hall_plug", None).await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    assert_eq!(gone.json(), json!({ "error": "unknown_device" }));
    // Screens are not rewritten: the tile is still there, its thing gone.
    assert_eq!(
        call(&router, Method::GET, "/api/v1/dashboard", None)
            .await
            .text,
        dashboard
    );

    // The file: that entry and its comma are gone, nothing else.
    let on_disk = fs::read_to_string(&path).unwrap();
    let plug = format!(",\n{}", entry(HOME, "hall_plug"));
    assert_eq!(on_disk, HOME.replace(&plug, ""));

    // And a restart does not bring it back.
    let again = hub_from(&on_disk).await;
    let restarted = snapshot(&again.router()).await;
    let ids: Vec<&str> = restarted
        .devices
        .iter()
        .map(|device| device.id.as_str())
        .collect();
    assert_eq!(ids, ["living_room_light", "living_room_fan"]);
}

/// A store that cannot save.
struct BrokenStore;

impl ConfigStore for BrokenStore {
    fn add_devices(&self, _devices: &[DeviceConfig]) -> anyhow::Result<()> {
        anyhow::bail!("the disk is full")
    }

    fn update_device(
        &self,
        _device: &DeviceConfig,
        _rooms: &BTreeMap<RoomId, RoomConfig>,
    ) -> anyhow::Result<()> {
        anyhow::bail!("the disk is full")
    }

    fn remove_device(&self, _id: &DeviceId) -> anyhow::Result<()> {
        anyhow::bail!("the disk is full")
    }
}

#[tokio::test]
async fn a_failed_save_changes_nothing() {
    let hub = hub_from(HOME).await.with_config_store(BrokenStore);
    let router = hub.router();
    let addr = serve(hub).await;
    let mut wall = connect(addr).await;
    let (before, _) = next_snapshot(&mut wall).await;

    let renamed = call(
        &router,
        Method::PATCH,
        "/api/v1/devices/living_room_light",
        Some(json!({ "name": "Luz", "room": { "kind": "new", "name": "Desván" } })),
    )
    .await;
    let removed = call(&router, Method::DELETE, "/api/v1/devices/hall_plug", None).await;
    for answer in [renamed, removed] {
        assert_eq!(answer.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(answer.json(), json!({ "error": "save_failed" }));
        assert!(
            !answer.text.contains("disk"),
            "details stay in the Hub's log"
        );
    }
    let now = snapshot(&router).await;
    assert_eq!(names(&now), names(&before));
    assert_eq!(room_names(&now), room_names(&before));
    // No screen was told about a new home.
    let quiet = timeout(Duration::from_millis(300), next_snapshot(&mut wall)).await;
    assert!(quiet.is_err(), "unexpected snapshot");
}
