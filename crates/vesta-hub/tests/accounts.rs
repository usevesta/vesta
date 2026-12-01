//! "Connect an app" end to end: a real Hub with the made-up app from the
//! simulator, driven over HTTP and WebSocket like the panel does.

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::net::SocketAddr;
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
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tower::ServiceExt;
use vesta_core::account::FlowStep;
use vesta_core::{
    ACCOUNT_SESSION_IDLE_SECS, AccountFailure, AccountFlow, AccountProvider, AccountProviderInfo,
    AccountProviders, AccountSession, AccountStep, Dashboard, DeviceConfig, EndpointType,
    FoundStatus, FoundThing, HubConfig, LocalizedText, ServerMessage, Snapshot, async_trait,
};
use vesta_drivers::DemoApp;
use vesta_hub::{ApiAuth, ConfigStore, Hub, HubOptions, JsonConfigStore, Registry, bind_loopback};

const HOME: &str = r#"{
  "schema_version": 1,
  "home_name": "Test Home",
  "hub": { "port": 8123 },
  "future_setting": { "kept": true },
  "devices": [
    { "id": "living_room_light", "name": "Living Room Light", "room": "living_room",
      "driver": "sim", "config": { "model": "light", "latency_ms": 10 } },
    { "id": "demo_hall_plug", "name": "Hall plug", "driver": "sim",
      "config": { "model": "smart_plug", "latency_ms": 10 } }
  ]
}"#;

const DASHBOARD: &str = r#"{
  "schema_version": 1,
  "theme": { "preset": "glass-dark", "auto_dark_mode": true, "touch_scale": "large" },
  "kiosk": { "screensaver_timeout_sec": 120 },
  "pages": [{ "id": "home", "title": "Home", "grid_columns": 4, "widgets": [] }]
}"#;

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The made-up app without its waits.
fn instant_app() -> Vec<Arc<dyn AccountProvider>> {
    vec![Arc::new(DemoApp::with_waits(
        Duration::ZERO,
        Duration::ZERO,
    ))]
}

async fn hub_with(providers: Vec<Arc<dyn AccountProvider>>) -> Hub {
    Hub::start(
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
    .with_demo_accounts(providers)
}

/// A Hub without any app, to choose how they are offered.
async fn bare_hub() -> Hub {
    hub_with(Vec::new()).await
}

async fn hub() -> Hub {
    hub_with(instant_app()).await
}

/// Serves a Hub on an ephemeral port until the test ends.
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

async fn recv(ws: &mut Ws) -> ServerMessage {
    loop {
        let message = timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("no message within 5 s")
            .expect("connection closed")
            .unwrap();
        match message {
            Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("unexpected frame {other:?}"),
        }
    }
}

/// The next `snapshot`, skipping updates.
async fn next_snapshot(ws: &mut Ws) -> Snapshot {
    loop {
        if let ServerMessage::Snapshot(snapshot) = recv(ws).await {
            return snapshot;
        }
    }
}

/// A response: its status and its body, both as text (to look for things
/// that must never be in it) and as JSON.
struct Answer {
    status: StatusCode,
    text: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap()
    }

    fn session(&self) -> AccountSession {
        assert_eq!(self.status, StatusCode::OK, "{}", self.text);
        serde_json::from_str(&self.text).unwrap()
    }

    fn error(&self) -> String {
        self.json()["error"].as_str().unwrap().to_owned()
    }
}

/// Every response body the test saw, to check what never leaves the Hub.
#[derive(Default)]
struct Seen(std::sync::Mutex<String>);

struct Panel {
    router: Router,
    seen: Seen,
}

impl Panel {
    fn new(hub: &Hub) -> Self {
        Self {
            router: hub.router(),
            seen: Seen::default(),
        }
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Answer {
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
        self.seen.0.lock().unwrap().push_str(&text);
        Answer { status, text }
    }

    async fn get(&self, path: &str) -> Answer {
        self.call(Method::GET, path, None).await
    }

    async fn post(&self, path: &str, body: Value) -> Answer {
        self.call(Method::POST, path, Some(body)).await
    }

    async fn begin(&self) -> AccountSession {
        self.call(Method::POST, "/api/v1/accounts/demo_app/sessions", None)
            .await
            .session()
    }

    async fn show(&self, id: &str) -> Answer {
        self.get(&format!("/api/v1/account-sessions/{id}")).await
    }

    async fn answer(&self, id: &str, value: &str) -> Answer {
        self.post(
            &format!("/api/v1/account-sessions/{id}/answer"),
            json!({ "value": value }),
        )
        .await
    }

    async fn add(&self, id: &str, things: &[&str]) -> Answer {
        self.post(
            &format!("/api/v1/account-sessions/{id}/add"),
            json!({ "things": things }),
        )
        .await
    }

    /// A sign-in taken as far as the list of things.
    async fn review(&self) -> (String, Vec<FoundThing>) {
        let id = self.begin().await.id;
        let mut step = self.answer(&id, "abc123").await.session().step;
        loop {
            match step {
                AccountStep::Review { found } => return (id, found),
                AccountStep::Scan { .. } | AccountStep::Working { .. } => {
                    sleep(Duration::from_millis(40)).await;
                    step = self.show(&id).await.session().step;
                }
                other => panic!("expected the list, got {other:?}"),
            }
        }
    }

    async fn device_ids(&self) -> Vec<String> {
        let snapshot: Snapshot =
            serde_json::from_value(self.get("/api/v1/devices").await.json()).unwrap();
        snapshot
            .devices
            .iter()
            .map(|device| device.id.to_string())
            .collect()
    }
}

fn ready(found: &[FoundThing]) -> Vec<&str> {
    found
        .iter()
        .filter(|thing| thing.status == FoundStatus::Ready)
        .map(|thing| thing.id.as_str())
        .collect()
}

#[tokio::test]
async fn a_sign_in_ends_with_new_devices_in_the_home() {
    // Short waits instead of none, so the code to scan and "working" show.
    let hub = hub_with(vec![Arc::new(DemoApp::with_waits(
        Duration::from_millis(150),
        Duration::from_millis(150),
    ))])
    .await;
    let panel = Panel::new(&hub);
    let addr = serve(hub).await;
    let mut ws = connect(addr).await;
    let mut late_ws = connect(addr).await;
    assert_eq!(next_snapshot(&mut ws).await.devices.len(), 2);
    assert_eq!(next_snapshot(&mut late_ws).await.devices.len(), 2);

    let offered: AccountProviders =
        serde_json::from_value(panel.get("/api/v1/accounts").await.json()).unwrap();
    assert_eq!(offered.providers.len(), 1);
    assert_eq!(offered.providers[0].id, "demo_app");
    assert_eq!(offered.providers[0].name, "Demo app");

    let session = panel.begin().await;
    assert_eq!(session.provider, offered.providers[0]);
    assert!(matches!(session.step, AccountStep::Ask { error: None, .. }));
    let id = session.id;

    // Typing the code leads to a code to scan, drawn by the Hub.
    let AccountStep::Scan { qr, .. } = panel.answer(&id, "abc123").await.session().step else {
        panic!("expected a code to scan");
    };
    assert!(qr.size >= 21);
    assert_eq!(
        qr.modules.len(),
        usize::from(qr.size) * usize::from(qr.size)
    );
    assert!(
        qr.modules
            .bytes()
            .all(|module| matches!(module, b'0' | b'1'))
    );

    // The panel keeps asking until the list arrives.
    let mut shown = vec!["scan"];
    let found = loop {
        match panel.show(&id).await.session().step {
            AccountStep::Scan { .. } => {}
            AccountStep::Working { .. } => {
                if shown.last() != Some(&"working") {
                    shown.push("working");
                }
            }
            AccountStep::Review { found } => break found,
            other => panic!("unexpected {other:?}"),
        }
        sleep(Duration::from_millis(40)).await;
    };
    assert_eq!(shown, ["scan", "working"]);
    let statuses: Vec<FoundStatus> = found.iter().map(|thing| thing.status).collect();
    assert_eq!(
        statuses,
        [
            FoundStatus::Ready,
            // Its id is already in this home.
            FoundStatus::AlreadyAdded,
            FoundStatus::Ready,
            FoundStatus::AlreadyAdded,
            FoundStatus::Unsupported,
            FoundStatus::NotFound,
        ]
    );

    let chosen = ready(&found);
    assert_eq!(chosen.len(), 2);
    let done = panel.add(&id, &chosen).await.session();
    assert_eq!(done.step, AccountStep::Done { added: 2 });
    // The sign-in itself is gone; how it ended can still be read.
    assert_eq!(panel.show(&id).await.session().step, done.step);
    assert_eq!(panel.answer(&id, "abc123").await.session().step, done.step);
    assert_eq!(panel.add(&id, &chosen).await.session().step, done.step);

    let expected = [
        "living_room_light",
        "demo_hall_plug",
        "demo_desk_lamp",
        "demo_study_blind",
    ];
    assert_eq!(panel.device_ids().await, expected);

    // Every open session is sent the new home, then the new devices'
    // updates like any other.
    for ws in [&mut ws, &mut late_ws] {
        let snapshot = next_snapshot(ws).await;
        let ids: Vec<&str> = snapshot
            .devices
            .iter()
            .map(|device| device.id.as_str())
            .collect();
        assert_eq!(ids, expected);
        let lamp = &snapshot.devices[2];
        assert_eq!(lamp.name, "Desk lamp");
        assert_eq!(lamp.endpoints[0].name, "Desk lamp");
    }
    loop {
        if let ServerMessage::Availability(change) = recv(&mut ws).await
            && change.device_id.as_str() == "demo_desk_lamp"
        {
            assert!(change.online, "the new device's loop is running");
            break;
        }
    }
    // A session opened afterwards starts with them.
    let mut new_ws = connect(addr).await;
    assert_eq!(next_snapshot(&mut new_ws).await.devices.len(), 4);

    // Signing in again: what was added is recognised.
    let (_, found) = panel.review().await;
    assert!(ready(&found).is_empty(), "{found:?}");

    // Nothing a client received says how a device is reached.
    let seen = panel.seen.0.lock().unwrap();
    for hidden in [
        "\"config\"",
        "\"driver\"",
        "\"model\"",
        "smart_plug",
        "latency_ms",
    ] {
        assert!(!seen.contains(hidden), "{hidden} reached a client");
    }
}

#[tokio::test]
async fn a_wrong_answer_can_be_corrected() {
    let hub = hub().await;
    let panel = Panel::new(&hub);
    let id = panel.begin().await.id;

    let long = "x".repeat(vesta_core::MAX_ACCOUNT_ANSWER_CHARS + 1);
    for wrong in [DemoApp::REFUSED_CODE, "123", long.as_str()] {
        let step = panel.answer(&id, wrong).await.session().step;
        let AccountStep::Ask { error, .. } = step else {
            panic!("expected to be asked again, got {step:?}");
        };
        assert_eq!(error, Some(vesta_core::AccountFailure::WrongAnswer));
    }
    // Asking again still shows that it was refused.
    assert_eq!(
        panel.show(&id).await.json()["step"]["error"],
        "wrong_answer"
    );
    let malformed = panel
        .post(
            &format!("/api/v1/account-sessions/{id}/answer"),
            json!({ "code": "abc123" }),
        )
        .await;
    assert_eq!(malformed.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(malformed.error(), "invalid_request");

    let step = panel.answer(&id, "abc123").await.session().step;
    assert!(matches!(step, AccountStep::Review { .. }), "{step:?}");
}

#[tokio::test(start_paused = true)]
async fn an_idle_sign_in_is_gone() {
    let hub = hub().await;
    let panel = Panel::new(&hub);
    let (id, found) = panel.review().await;

    // Touching it keeps it.
    tokio::time::advance(Duration::from_secs(ACCOUNT_SESSION_IDLE_SECS - 5)).await;
    assert_eq!(panel.show(&id).await.status, StatusCode::OK);
    tokio::time::advance(Duration::from_secs(ACCOUNT_SESSION_IDLE_SECS - 5)).await;
    assert_eq!(panel.show(&id).await.status, StatusCode::OK);

    tokio::time::advance(Duration::from_secs(ACCOUNT_SESSION_IDLE_SECS + 1)).await;
    for gone in [
        panel.show(&id).await,
        panel.answer(&id, "abc123").await,
        panel.add(&id, &ready(&found)).await,
    ] {
        assert_eq!(gone.status, StatusCode::NOT_FOUND);
        assert_eq!(gone.error(), "gone");
    }
    assert_eq!(panel.device_ids().await.len(), 2, "nothing was added");
}

#[tokio::test]
async fn cancelling_drops_the_sign_in() {
    let hub = hub().await;
    let panel = Panel::new(&hub);
    let (id, found) = panel.review().await;
    let path = format!("/api/v1/account-sessions/{id}");

    let cancelled = panel.call(Method::DELETE, &path, None).await;
    assert_eq!(cancelled.status, StatusCode::NO_CONTENT);
    assert!(cancelled.text.is_empty());
    assert_eq!(panel.show(&id).await.error(), "gone");
    assert_eq!(panel.add(&id, &ready(&found)).await.error(), "gone");
    assert_eq!(panel.device_ids().await.len(), 2);
    // Leaving twice is fine.
    assert_eq!(
        panel.call(Method::DELETE, &path, None).await.status,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn unknown_ids_change_nothing() {
    let hub = hub().await;
    let panel = Panel::new(&hub);

    let unknown = panel
        .call(Method::POST, "/api/v1/accounts/some_app/sessions", None)
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.error(), "unknown_provider");
    for answer in [
        panel.show("nope").await,
        panel.answer("nope", "abc123").await,
        panel.add("nope", &["demo_desk_lamp"]).await,
    ] {
        assert_eq!(answer.status, StatusCode::NOT_FOUND);
        assert_eq!(answer.error(), "gone");
    }

    // Before the list is shown nothing can be added.
    let early = panel.begin().await.id;
    let refused = panel.add(&early, &["demo_desk_lamp"]).await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(refused.error(), "unknown_thing");

    // Only what the list offered as ready can be chosen; a refused choice
    // leaves the sign-in open.
    let (id, found) = panel.review().await;
    for (things, error) in [
        (vec!["demo_desk_lamp", "made_up"], "unknown_thing"),
        (vec!["demo_hall_plug"], "unknown_thing"),
        (vec!["demo_pet_feeder"], "unknown_thing"),
        (vec!["demo_garden_lights"], "unknown_thing"),
        (vec![], "nothing_chosen"),
    ] {
        let refused = panel.add(&id, &things).await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{things:?}"
        );
        assert_eq!(refused.error(), error, "{things:?}");
    }
    assert_eq!(panel.device_ids().await.len(), 2);

    let done = panel.add(&id, &ready(&found)).await.session();
    assert_eq!(done.step, AccountStep::Done { added: 2 });
}

#[tokio::test]
async fn without_providers_there_is_nothing_to_offer() {
    let hub = hub_with(Vec::new()).await;
    let panel = Panel::new(&hub);
    let offered = panel.get("/api/v1/accounts").await;
    assert_eq!(offered.status, StatusCode::OK);
    assert_eq!(offered.json(), json!({ "providers": [] }));
    let unknown = panel
        .call(Method::POST, "/api/v1/accounts/demo_app/sessions", None)
        .await;
    assert_eq!(unknown.error(), "unknown_provider");
}

/// A store that cannot save.
struct BrokenStore;

impl ConfigStore for BrokenStore {
    fn add_devices(&self, _devices: &[DeviceConfig]) -> anyhow::Result<()> {
        anyhow::bail!("the disk is full")
    }
}

#[tokio::test]
async fn a_failed_save_adds_nothing() {
    let hub = hub().await.with_config_store(BrokenStore);
    let panel = Panel::new(&hub);
    let addr = serve(hub).await;
    let mut ws = connect(addr).await;
    assert_eq!(next_snapshot(&mut ws).await.devices.len(), 2);

    let (id, found) = panel.review().await;
    let failed = panel.add(&id, &ready(&found)).await;
    assert_eq!(
        failed.json()["step"],
        json!({ "step": "failed", "reason": "save_failed" })
    );
    assert!(
        !failed.text.contains("disk"),
        "details stay in the Hub's log"
    );
    assert_eq!(panel.show(&id).await.session().step, failed.session().step);

    assert_eq!(
        panel.device_ids().await,
        ["living_room_light", "demo_hall_plug"]
    );
    // No session was told about a new home.
    let quiet = timeout(Duration::from_millis(300), next_snapshot(&mut ws)).await;
    assert!(quiet.is_err(), "unexpected snapshot");
    // And the ids are still free for the next try.
    let (_, found) = panel.review().await;
    assert_eq!(ready(&found).len(), 2);
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vesta-hub-accounts-test-{}-{}",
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

#[tokio::test]
async fn new_devices_are_saved_to_the_config_file() {
    let dir = TempDir::new();
    let path = dir.0.join("config.json");
    fs::write(&path, HOME).unwrap();
    let hub = hub().await.with_config_store(JsonConfigStore::new(&path));
    let panel = Panel::new(&hub);

    let (id, found) = panel.review().await;
    let done = panel.add(&id, &ready(&found)).await.session();
    assert_eq!(done.step, AccountStep::Done { added: 2 });

    // A restart finds them: the file is a valid config with the new
    // devices after the old ones, and the rest of it untouched.
    let on_disk = fs::read_to_string(&path).unwrap();
    let config = HubConfig::from_json(&on_disk).unwrap();
    let ids: Vec<&str> = config
        .devices
        .iter()
        .map(|device| device.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "living_room_light",
            "demo_hall_plug",
            "demo_desk_lamp",
            "demo_study_blind"
        ]
    );
    assert_eq!(config.hub.port, 8123);
    let before: Value = serde_json::from_str(HOME).unwrap();
    let mut after: Value = serde_json::from_str(&on_disk).unwrap();
    assert_eq!(after["future_setting"], json!({ "kept": true }));
    assert_eq!(after["devices"][2]["config"]["model"], "light");
    after["devices"].as_array_mut().unwrap().truncate(2);
    assert_eq!(after, before);
    // Not a byte of what was there changed: the new entries sit after the
    // last device, indented like it.
    let (head, tail) = HOME.split_at(HOME.rfind("\n  ]").unwrap());
    assert!(on_disk.starts_with(head), "{on_disk}");
    assert!(on_disk.ends_with(tail), "{on_disk}");
    assert!(
        on_disk.contains(",\n    {\n      \"id\": \"demo_desk_lamp\",\n"),
        "{on_disk}"
    );
    let registry = Registry::builtin();
    for device in &config.devices {
        registry
            .build(device, &vesta_core::DriverContext::in_memory())
            .unwrap();
    }

    let names: Vec<String> = fs::read_dir(&dir.0)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["config.json"], "no temporary files left");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the file holds device keys");
    }
}

#[tokio::test]
async fn a_config_file_that_cannot_be_written_adds_nothing() {
    let dir = TempDir::new();
    // The file does not exist: there is nothing to add to.
    let path = dir.0.join("gone").join("config.json");
    let hub = hub().await.with_config_store(JsonConfigStore::new(&path));
    let panel = Panel::new(&hub);

    let (id, found) = panel.review().await;
    let failed = panel.add(&id, &ready(&found)).await;
    assert_eq!(failed.json()["step"]["reason"], "save_failed");
    assert_eq!(panel.device_ids().await.len(), 2);
    assert!(!path.exists());
}

#[tokio::test]
async fn two_sign_ins_add_the_same_device_once() {
    let dir = TempDir::new();
    let path = dir.0.join("config.json");
    fs::write(&path, HOME).unwrap();
    let hub = hub().await.with_config_store(JsonConfigStore::new(&path));
    let panel = Panel::new(&hub);

    // Both saw the lamp as ready before either added it.
    let (first, found) = panel.review().await;
    let (second, also_found) = panel.review().await;
    assert_eq!(found, also_found);
    let (one, other) = tokio::join!(
        panel.add(&first, &["demo_desk_lamp", "demo_study_blind"]),
        panel.add(&second, &["demo_desk_lamp"]),
    );
    let added = |answer: &Answer| match answer.session().step {
        AccountStep::Done { added } => added,
        other => panic!("expected done, got {other:?}"),
    };
    assert_eq!(added(&one) + added(&other), 2, "the lamp counts once");
    assert!(added(&one) >= 1);

    let expected = [
        "living_room_light",
        "demo_hall_plug",
        "demo_desk_lamp",
        "demo_study_blind",
    ];
    let mut live = panel.device_ids().await;
    live.sort();
    let mut sorted = expected.to_vec();
    sorted.sort_unstable();
    assert_eq!(live, sorted, "no second lamp under another id");
    let saved = HubConfig::from_json(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved.devices.len(), 4, "and none in the file");

    // A sign-in left open at its list adds nothing that is here by now.
    let (third, _) = panel.review().await;
    let (fourth, _) = panel.review().await;
    assert!(ready(&panel.review().await.1).is_empty());
    drop((third, fourth));
}

#[tokio::test]
async fn real_apps_are_offered_only_where_devices_are_saved() {
    // Added devices would live in memory: a real app is not offered, and
    // cannot be started by guessing its id.
    let hub = bare_hub().await.with_accounts(instant_app());
    let panel = Panel::new(&hub);
    assert_eq!(
        panel.get("/api/v1/accounts").await.json(),
        json!({ "providers": [] })
    );
    let hidden = panel
        .call(Method::POST, "/api/v1/accounts/demo_app/sessions", None)
        .await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    assert_eq!(hidden.error(), "unknown_provider");

    // With somewhere to save them it is, whichever was set first.
    let dir = TempDir::new();
    let path = dir.0.join("config.json");
    fs::write(&path, HOME).unwrap();
    for hub in [
        bare_hub()
            .await
            .with_accounts(instant_app())
            .with_config_store(JsonConfigStore::new(&path)),
        bare_hub()
            .await
            .with_config_store(JsonConfigStore::new(&path))
            .with_accounts(instant_app()),
    ] {
        let panel = Panel::new(&hub);
        let offered: AccountProviders =
            serde_json::from_value(panel.get("/api/v1/accounts").await.json()).unwrap();
        assert_eq!(offered.providers.len(), 1);
        panel.begin().await;
    }
}

#[tokio::test]
async fn too_many_refused_answers_end_the_sign_in() {
    let hub = hub().await;
    let panel = Panel::new(&hub);
    let id = panel.begin().await.id;
    for _ in 0..4 {
        let step = panel
            .answer(&id, DemoApp::REFUSED_CODE)
            .await
            .session()
            .step;
        assert!(
            matches!(step, AccountStep::Ask { error: Some(_), .. }),
            "{step:?}"
        );
    }
    let ended = AccountStep::Failed {
        reason: AccountFailure::WrongAnswer,
    };
    assert_eq!(
        panel
            .answer(&id, DemoApp::REFUSED_CODE)
            .await
            .session()
            .step,
        ended
    );
    // The right code comes too late.
    assert_eq!(panel.answer(&id, "abc123").await.session().step, ended);
    assert_eq!(panel.show(&id).await.session().step, ended);
}

/// An app whose service takes its time handing the devices over: `finish`
/// says that it started, then waits to be let go.
struct SlowApp {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

struct SlowFlow {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl AccountProvider for SlowApp {
    fn info(&self) -> AccountProviderInfo {
        AccountProviderInfo {
            id: "slow_app".to_owned(),
            name: "Slow app".to_owned(),
            summary: LocalizedText::new("Test", "Prueba"),
            way: None,
        }
    }

    async fn begin(&self, _: Vec<DeviceConfig>) -> Result<Box<dyn AccountFlow>, AccountFailure> {
        Ok(Box::new(SlowFlow {
            started: Arc::clone(&self.started),
            release: Arc::clone(&self.release),
        }))
    }
}

#[async_trait]
impl AccountFlow for SlowFlow {
    async fn step(&mut self) -> FlowStep {
        FlowStep::Review {
            found: vec![FoundThing {
                id: "lamp".to_owned(),
                name: "Slow lamp".to_owned(),
                kind: EndpointType::Light,
                status: FoundStatus::Ready,
                note: None,
            }],
        }
    }

    async fn answer(&mut self, _: &str) -> Result<(), AccountFailure> {
        Ok(())
    }

    async fn finish(&mut self, _: &[String]) -> Result<Vec<DeviceConfig>, AccountFailure> {
        self.started.notify_one();
        self.release.notified().await;
        let lamp = json!({
            "id": "slow_lamp", "name": "Slow lamp", "driver": "sim",
            "config": { "model": "light", "seed": 99 }
        });
        Ok(vec![serde_json::from_value(lamp).unwrap()])
    }
}

/// A Hub offering the slow app, a sign-in at its list, and an `add` that
/// is waiting for the app's service.
async fn slow_add() -> (
    Arc<Panel>,
    String,
    Arc<Notify>,
    tokio::task::JoinHandle<Answer>,
) {
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let hub = hub_with(vec![Arc::new(SlowApp {
        started: Arc::clone(&started),
        release: Arc::clone(&release),
    })])
    .await;
    let panel = Arc::new(Panel::new(&hub));
    let id = panel
        .call(Method::POST, "/api/v1/accounts/slow_app/sessions", None)
        .await
        .session()
        .id;
    let adding = tokio::spawn({
        let (panel, id) = (Arc::clone(&panel), id.clone());
        async move { panel.add(&id, &["lamp"]).await }
    });
    started.notified().await;
    (panel, id, release, adding)
}

#[tokio::test]
async fn cancelling_during_an_add_adds_nothing() {
    let (panel, id, release, adding) = slow_add().await;

    let cancelled = panel
        .call(
            Method::DELETE,
            &format!("/api/v1/account-sessions/{id}"),
            None,
        )
        .await;
    assert_eq!(cancelled.status, StatusCode::NO_CONTENT);
    // The app's service answers after all: too late.
    release.notify_one();
    let late = adding.await.unwrap();
    assert_eq!(late.status, StatusCode::NOT_FOUND);
    assert_eq!(late.error(), "gone");
    assert_eq!(
        panel.device_ids().await,
        ["living_room_light", "demo_hall_plug"]
    );
    assert_eq!(panel.show(&id).await.error(), "gone");
}

#[tokio::test]
async fn an_add_that_is_not_cancelled_goes_through() {
    let (panel, id, release, adding) = slow_add().await;
    release.notify_one();
    assert_eq!(
        adding.await.unwrap().session().step,
        AccountStep::Done { added: 1 }
    );
    assert_eq!(panel.device_ids().await.len(), 3);
    assert_eq!(
        panel.show(&id).await.session().step,
        AccountStep::Done { added: 1 }
    );
}

#[tokio::test]
async fn only_one_request_waits_for_a_busy_sign_in() {
    let (panel, id, release, adding) = slow_add().await;

    // One request may wait behind the one that is running; more are
    // refused instead of piling up.
    let waiting = tokio::spawn({
        let (panel, id) = (Arc::clone(&panel), id.clone());
        async move { panel.show(&id).await }
    });
    sleep(Duration::from_millis(100)).await;
    for _ in 0..3 {
        let refused = panel.show(&id).await;
        assert_eq!(refused.status, StatusCode::CONFLICT);
        assert_eq!(refused.error(), "busy");
    }
    let refused = panel.answer(&id, "abc123").await;
    assert_eq!(refused.error(), "busy");

    release.notify_one();
    let done = AccountStep::Done { added: 1 };
    assert_eq!(adding.await.unwrap().session().step, done);
    assert_eq!(waiting.await.unwrap().session().step, done);
    // Afterwards requests are served again, one waiting at most as before.
    assert_eq!(panel.show(&id).await.session().step, done);
}

/// An app that, once a lamp is chosen, asks for something optional about
/// it (as a key would be): typed, it goes into the lamp's entry; skipped,
/// the lamp is added without it.
struct AskingApp;

struct AskingFlow {
    asking: bool,
    asked: bool,
    answer: Option<String>,
}

#[async_trait]
impl AccountProvider for AskingApp {
    fn info(&self) -> AccountProviderInfo {
        AccountProviderInfo {
            id: "asking_app".to_owned(),
            name: "Asking app".to_owned(),
            summary: LocalizedText::new("Test", "Prueba"),
            way: None,
        }
    }

    async fn begin(&self, _: Vec<DeviceConfig>) -> Result<Box<dyn AccountFlow>, AccountFailure> {
        Ok(Box::new(AskingFlow {
            asking: false,
            asked: false,
            answer: None,
        }))
    }
}

#[async_trait]
impl AccountFlow for AskingFlow {
    async fn step(&mut self) -> FlowStep {
        if self.asking {
            return FlowStep::Ask {
                title: LocalizedText::new("Something more", "Algo más"),
                help: Vec::new(),
                input: vesta_core::AccountInput {
                    kind: vesta_core::AccountInputKind::Secret,
                    label: LocalizedText::new("Key", "Clave"),
                    max_chars: 512,
                    skip: Some(LocalizedText::new("Go on without it", "Seguir sin ella")),
                },
                error: None,
            };
        }
        FlowStep::Review {
            found: vec![FoundThing {
                id: "lamp".to_owned(),
                name: "Asked lamp".to_owned(),
                kind: EndpointType::Light,
                status: FoundStatus::Ready,
                note: None,
            }],
        }
    }

    async fn answer(&mut self, value: &str) -> Result<(), AccountFailure> {
        if !self.asking || value != "right" {
            return Err(AccountFailure::WrongAnswer);
        }
        self.answer = Some(value.to_owned());
        self.asking = false;
        Ok(())
    }

    async fn skip(&mut self) -> Result<(), AccountFailure> {
        if !self.asking {
            return Err(AccountFailure::Other);
        }
        self.asking = false;
        Ok(())
    }

    async fn more_to_ask(&mut self, chosen: &[String]) -> Result<bool, AccountFailure> {
        assert_eq!(chosen, ["lamp"]);
        if self.asked {
            return Ok(false);
        }
        self.asked = true;
        self.asking = true;
        Ok(true)
    }

    async fn finish(&mut self, _: &[String]) -> Result<Vec<DeviceConfig>, AccountFailure> {
        assert!(!self.asking, "handed over while still asking");
        // The answer changes the lamp, so both ends can be told apart.
        let seed = if self.answer.is_some() { 7 } else { 8 };
        let lamp = json!({
            "id": "asked_lamp", "name": "Asked lamp", "driver": "sim",
            "config": { "model": "light", "seed": seed }
        });
        Ok(vec![serde_json::from_value(lamp).unwrap()])
    }
}

/// A Hub offering the asking app, and a sign-in at its list.
async fn asking() -> (Hub, Panel, String) {
    let hub = hub_with(vec![Arc::new(AskingApp)]).await;
    let panel = Panel::new(&hub);
    let id = panel
        .call(Method::POST, "/api/v1/accounts/asking_app/sessions", None)
        .await
        .session()
        .id;
    (hub, panel, id)
}

async fn skip(panel: &Panel, id: &str) -> Answer {
    panel
        .call(
            Method::POST,
            &format!("/api/v1/account-sessions/{id}/skip"),
            None,
        )
        .await
}

#[tokio::test]
async fn a_choice_can_wait_for_an_optional_answer() {
    // Answered: wrong first (said, nothing added), then right.
    let (_hub, panel, id) = asking().await;
    let step = panel.add(&id, &["lamp"]).await.session().step;
    let AccountStep::Ask { input, error, .. } = &step else {
        panic!("expected a question about the choice, got {step:?}");
    };
    assert!(error.is_none());
    assert_eq!(
        input.skip,
        Some(LocalizedText::new("Go on without it", "Seguir sin ella"))
    );
    assert!(!panel.device_ids().await.contains(&"asked_lamp".to_owned()));
    let step = panel.answer(&id, "wrong").await.session().step;
    assert!(
        matches!(
            step,
            AccountStep::Ask {
                error: Some(AccountFailure::WrongAnswer),
                ..
            }
        ),
        "{step:?}"
    );
    assert!(!panel.device_ids().await.contains(&"asked_lamp".to_owned()));
    assert_eq!(
        panel.answer(&id, "right").await.session().step,
        AccountStep::Done { added: 1 }
    );
    assert!(panel.device_ids().await.contains(&"asked_lamp".to_owned()));

    // Skipped: added all the same.
    let (_hub, panel, id) = asking().await;
    assert!(matches!(
        panel.add(&id, &["lamp"]).await.session().step,
        AccountStep::Ask { .. }
    ));
    assert_eq!(
        skip(&panel, &id).await.session().step,
        AccountStep::Done { added: 1 }
    );
    assert!(panel.device_ids().await.contains(&"asked_lamp".to_owned()));
    // Over: nothing more to skip.
    assert!(matches!(
        skip(&panel, &id).await.session().step,
        AccountStep::Done { .. }
    ));
}

#[tokio::test]
async fn skipping_needs_a_question_that_offers_it() {
    let (_hub, panel, id) = asking().await;
    // At the list there is nothing to skip: refused, and nothing changes.
    let refused = skip(&panel, &id).await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(refused.error(), "nothing_to_skip");
    assert!(matches!(
        panel.show(&id).await.session().step,
        AccountStep::Review { .. }
    ));
    // The made-up app's code cannot be skipped either.
    let hub = hub().await;
    let demo = Panel::new(&hub);
    let id = demo.begin().await.id;
    assert_eq!(skip(&demo, &id).await.error(), "nothing_to_skip");
    assert!(matches!(
        demo.show(&id).await.session().step,
        AccountStep::Ask { .. }
    ));
}

#[tokio::test]
async fn a_sign_in_dropped_while_asking_about_the_choice_adds_nothing() {
    let (_hub, panel, id) = asking().await;
    assert!(matches!(
        panel.add(&id, &["lamp"]).await.session().step,
        AccountStep::Ask { .. }
    ));
    let cancelled = panel
        .call(
            Method::DELETE,
            &format!("/api/v1/account-sessions/{id}"),
            None,
        )
        .await;
    assert_eq!(cancelled.status, StatusCode::NO_CONTENT);
    assert_eq!(panel.answer(&id, "right").await.error(), "gone");
    assert_eq!(skip(&panel, &id).await.error(), "gone");
    assert!(!panel.device_ids().await.contains(&"asked_lamp".to_owned()));
}
