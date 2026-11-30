//! Scenes against the simulated home: saving how things are, activating
//! (every command once, nothing kept or sent again), devices that do not
//! respond, what a scene must never do, and who may do what: the panel on
//! this device is an admin; phones of each role reach the same routes
//! through their link (as in `phone_api.rs`).

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, HOST};
use axum::http::{Method, Request, StatusCode};
use futures_util::{SinkExt, StreamExt};
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tower::ServiceExt;
use vesta_core::{
    Capabilities, Command, CommandResult, Dashboard, DeviceDescriptor, DeviceDriver, DriverError,
    Endpoint, EndpointId, EndpointType, EventSink, HubConfig, OnOffCapability, Phone, PhoneRole,
    Scenes, ServerMessage, Timestamp, async_trait,
};
use vesta_hub::{
    ApiAuth, Hub, HubOptions, JsonFileStore, MemoryLink, MemoryStore, Registry, bind_loopback,
    load_scenes,
};

const HOME: &str = r#"{
  "schema_version": 1,
  "home_name": "Test Home",
  "devices": [
    { "id": "living_room_light", "name": "Living Room Light", "room": "living_room",
      "driver": "sim", "config": { "model": "light", "latency_ms": 10 } },
    { "id": "living_room_fan", "name": "Living Room Fan", "room": "living_room",
      "driver": "sim", "config": { "model": "ceiling_fan", "latency_ms": 10 } },
    { "id": "bedroom_blind", "name": "Bedroom Blind", "room": "bedroom",
      "driver": "sim", "config": { "model": "blind", "latency_ms": 10 } },
    { "id": "garage_door", "name": "Garage Door", "room": "garage",
      "driver": "sim", "config": { "model": "garage_door", "latency_ms": 10 } },
    { "id": "front_door_strike", "name": "Front Door", "room": "entrance",
      "driver": "sim", "config": { "model": "door_strike", "latency_ms": 10 } },
    { "id": "wall_charger", "name": "Charger", "room": "garage",
      "driver": "sim", "config": { "model": "ev_charger", "latency_ms": 10 } },
    { "id": "porch_switch", "name": "Porch", "driver": "unreachable" }
  ]
}"#;

const DASHBOARD: &str = r#"{
  "schema_version": 1,
  "theme": { "preset": "glass-dark", "auto_dark_mode": true, "touch_scale": "large" },
  "kiosk": { "screensaver_timeout_sec": 120, "wake_on": [] },
  "pages": [{ "id": "home", "title": "Home", "grid_columns": 4, "widgets": [] }]
}"#;

const LIGHT: &str = "living_room_light/main";
const FAN_LIGHT: &str = "living_room_fan/light";
const BLIND: &str = "bedroom_blind/main";
const GARAGE: &str = "garage_door/main";
const STRIKE: &str = "front_door_strike/main";
const CHARGER: &str = "wall_charger/charger";
const PORCH: &str = "porch_switch/main";

/// Never reports itself online, and must never be asked to do anything.
struct Unreachable;

#[async_trait]
impl DeviceDriver for Unreachable {
    fn describe(&self) -> DeviceDescriptor {
        DeviceDescriptor {
            endpoints: vec![Endpoint {
                id: EndpointId::main(),
                name: "Switch".to_owned(),
                endpoint_type: EndpointType::Switch,
                room: None,
                capabilities: Capabilities {
                    on_off: Some(OnOffCapability::with_state(false)),
                    ..Capabilities::default()
                },
            }],
        }
    }
    async fn execute(&self, _: &EndpointId, _: Command) -> Result<(), DriverError> {
        panic!("the hub must not call an offline device");
    }
    async fn run(&self, _: EventSink) -> Result<(), DriverError> {
        std::future::pending().await
    }
}

fn registry() -> Registry {
    let mut registry = Registry::builtin();
    registry.register("unreachable", |_, _| {
        Ok(Arc::new(Unreachable) as Arc<dyn DeviceDriver>)
    });
    registry
}

async fn hub_with(options: HubOptions) -> Hub {
    Hub::start(
        &HubConfig::from_json(HOME).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &registry(),
        options,
    )
    .await
    .unwrap()
}

/// Sign-in has its own tests (`session.rs`).
async fn hub() -> Hub {
    hub_with(HubOptions {
        auth: ApiAuth::Disabled,
        ..HubOptions::default()
    })
    .await
}

async fn call(
    router: &Router,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "127.0.0.1:8080")
        .header("origin", "http://localhost:5173");
    let body = match body {
        Some(body) => {
            request = request.header("content-type", "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn get(router: &Router, path: &str) -> (StatusCode, Value) {
    call(router, Method::GET, path, None).await
}

async fn post(router: &Router, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    call(router, Method::POST, path, body).await
}

async fn capture(router: &Router, name: &str, targets: &[&str]) -> (StatusCode, Value) {
    post(
        router,
        "/api/v1/scenes/capture",
        Some(json!({ "name": name, "targets": targets })),
    )
    .await
}

async fn activate(router: &Router, id: &str) -> Value {
    let (status, body) = post(router, &format!("/api/v1/scenes/{id}/activate"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The capabilities of one endpoint, as `GET /api/v1/devices` shows them,
/// and whether its device is online.
async fn endpoint(router: &Router, target: &str) -> (bool, Value) {
    let (device_id, endpoint_id) = target.split_once('/').unwrap();
    let (_, snapshot) = get(router, "/api/v1/devices").await;
    let device = snapshot["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|device| device["id"] == device_id)
        .unwrap_or_else(|| panic!("no device {device_id}"));
    let endpoint = device["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|endpoint| endpoint["id"] == endpoint_id)
        .unwrap_or_else(|| panic!("no endpoint {target}"));
    (
        device["online"].as_bool().unwrap(),
        endpoint["capabilities"].clone(),
    )
}

/// Polls until `done` holds for `target`'s capabilities.
async fn wait_for(router: &Router, target: &str, what: &str, done: impl Fn(&Value) -> bool) {
    let waiting = async {
        loop {
            let (online, capabilities) = endpoint(router, target).await;
            if online && done(&capabilities) {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(Duration::from_secs(5), waiting)
        .await
        .unwrap_or_else(|_| panic!("{target} never got {what}"));
}

/// Waits until every simulated device has come online.
async fn home_ready(router: &Router) {
    for target in [LIGHT, FAN_LIGHT, BLIND, GARAGE, STRIKE, CHARGER] {
        wait_for(router, target, "online", |_| true).await;
    }
}

fn is_on(capabilities: &Value) -> bool {
    capabilities["on_off"]["state"]["on"] == true
}

fn is_off(capabilities: &Value) -> bool {
    capabilities["on_off"]["state"]["on"] == false
}

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A person at a widget (or at the wall switch, as far as the Hub can
/// tell): one command over the WebSocket, waiting for its result.
async fn tap<S>(ws: &mut WebSocketStream<S>, target: &str, command: Value)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let request = json!({
        "type": "command", "request_id": "tap", "target": target, "command": command,
    });
    ws.send(Message::text(request.to_string())).await.unwrap();
    loop {
        let message = timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("no message within 5 s")
            .expect("connection closed")
            .unwrap();
        let Message::Text(text) = message else {
            continue;
        };
        if let ServerMessage::CommandResult(result) = serde_json::from_str(&text).unwrap() {
            assert_eq!(result, CommandResult::ok("tap"), "{target}");
            return;
        }
    }
}

/// A router for HTTP calls plus a WebSocket to the same Hub.
async fn served() -> (Router, Ws) {
    served_with(hub().await).await
}

/// The same for `hub`.
async fn served_with(hub: Hub) -> (Router, Ws) {
    let router = hub.router();
    let listener = bind_loopback("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(hub.serve(listener, std::future::pending()));
    let (ws, _) = connect_async(format!("ws://{addr}/api/v1/ws"))
        .await
        .unwrap();
    home_ready(&router).await;
    (router, ws)
}

fn steps_for<'a>(scene: &'a Value, target: &str) -> Vec<&'a Value> {
    scene["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|step| step["target"] == target)
        .map(|step| &step["command"])
        .collect()
}

// ---------------------------------------------------------------------------
// Capture and activate
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_home_starts_without_scenes() {
    let hub = hub().await;
    let (status, body) = get(&hub.router(), "/api/v1/scenes").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "schema_version": 1, "scenes": [] }));
}

#[tokio::test]
async fn capture_saves_how_things_are_and_activating_brings_them_back() {
    let (router, mut ws) = served().await;

    // The evening: living room light dimmed to 40, fan light off.
    tap(
        &mut ws,
        LIGHT,
        json!({ "capability": "level", "action": "set", "level": 40 }),
    )
    .await;
    wait_for(&router, LIGHT, "level 40", |caps| {
        is_on(caps) && caps["level"]["state"]["level"] == 40
    })
    .await;
    wait_for(&router, FAN_LIGHT, "off", is_off).await;

    let (status, body) = capture(&router, "  Movie night ", &[LIGHT, FAN_LIGHT, BLIND]).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["skipped"], json!([]));
    let scene = &body["scene"];
    assert_eq!(scene["id"], "movie_night");
    assert_eq!(scene["name"], "Movie night");

    // The hub wrote the commands, from the state it knows.
    let light = steps_for(scene, LIGHT);
    assert_eq!(
        light[0],
        &json!({ "capability": "level", "action": "set", "level": 40 })
    );
    assert_eq!(light[1], &json!({ "capability": "on_off", "action": "on" }));
    assert_eq!(
        steps_for(scene, FAN_LIGHT),
        [&json!({ "capability": "on_off", "action": "off" })]
    );
    assert_eq!(
        steps_for(scene, BLIND),
        [&json!({ "capability": "cover", "action": "set_position", "position": 100 })]
    );

    let (_, listed) = get(&router, "/api/v1/scenes").await;
    assert_eq!(listed["scenes"], json!([scene]));

    // Later: everything changed.
    tap(
        &mut ws,
        LIGHT,
        json!({ "capability": "on_off", "action": "off" }),
    )
    .await;
    tap(
        &mut ws,
        FAN_LIGHT,
        json!({ "capability": "on_off", "action": "on" }),
    )
    .await;
    wait_for(&router, LIGHT, "off", is_off).await;
    wait_for(&router, FAN_LIGHT, "on", is_on).await;

    let result = activate(&router, "movie_night").await;
    assert_eq!(
        result,
        json!({ "scene_id": "movie_night", "targets": 3, "failed": [], "missing": [] })
    );
    wait_for(&router, LIGHT, "on at 40", |caps| {
        is_on(caps) && caps["level"]["state"]["level"] == 40
    })
    .await;
    wait_for(&router, FAN_LIGHT, "off", is_off).await;
}

#[tokio::test]
async fn a_scene_is_sent_once_and_the_wall_switch_wins_afterwards() {
    let (router, mut ws) = served().await;
    tap(
        &mut ws,
        LIGHT,
        json!({ "capability": "on_off", "action": "on" }),
    )
    .await;
    wait_for(&router, LIGHT, "on", is_on).await;
    let (status, _) = capture(&router, "Lights on", &[LIGHT]).await;
    assert_eq!(status, StatusCode::CREATED);

    let result = activate(&router, "lights_on").await;
    assert_eq!(result["failed"], json!([]));
    wait_for(&router, LIGHT, "on", is_on).await;

    // Someone switches the light off right after the scene ran.
    tap(
        &mut ws,
        LIGHT,
        json!({ "capability": "on_off", "action": "off" }),
    )
    .await;
    wait_for(&router, LIGHT, "off", is_off).await;

    // The hub holds no "expected state": it stays off.
    sleep(Duration::from_millis(500)).await;
    let (_, capabilities) = endpoint(&router, LIGHT).await;
    assert!(is_off(&capabilities), "the scene was sent again");
}

#[tokio::test]
async fn capture_leaves_out_what_a_scene_never_touches() {
    let (router, _ws) = served().await;

    // Garage door and door strike guard access; the charger keeps its own
    // rules; the porch switch is not responding; the last one is unknown.
    let (status, body) = capture(
        &router,
        "Leaving",
        &[LIGHT, GARAGE, STRIKE, CHARGER, PORCH, "ghost/main", LIGHT],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["skipped"],
        json!([GARAGE, STRIKE, CHARGER, PORCH, "ghost/main"])
    );
    let steps = body["scene"]["steps"].as_array().unwrap();
    assert!(!steps.is_empty());
    assert!(
        steps.iter().all(|step| step["target"] == LIGHT),
        "{steps:?}"
    );

    // Nothing but those: there is nothing to save.
    let (status, body) = capture(&router, "Open up", &[GARAGE, STRIKE, CHARGER]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "nothing_to_save");
    let (status, body) = capture(&router, "Nothing", &[]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "nothing_to_save");

    let (_, listed) = get(&router, "/api/v1/scenes").await;
    assert_eq!(listed["scenes"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn capture_checks_the_request() {
    let (router, _ws) = served().await;
    // Names follow the rule for every name typed on the panel (phones,
    // things, rooms): kept as typed, or refused.
    for name in [
        "",
        "   ",
        &"x".repeat(65),
        "Night\u{200B}",
        "\u{202E}thgiN",
        "Ni\tght",
    ] {
        let (status, body) = capture(&router, name, &[LIGHT]).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{name:?}");
        assert_eq!(body["error"], "invalid_name");
    }
    let (status, body) = post(
        &router,
        "/api/v1/scenes/capture",
        Some(json!({ "name": "Night", "icon": "Not An Icon", "targets": [LIGHT] })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "invalid_scene");

    // Clients never send commands: unknown fields change nothing, bad
    // targets are refused.
    let (status, body) = post(
        &router,
        "/api/v1/scenes/capture",
        Some(json!({ "name": "Night", "targets": ["Not A Target"] })),
    )
    .await;
    assert!(status.is_client_error(), "{status}");
    assert_eq!(body["error"], "invalid_request");

    let (status, _) = post(&router, "/api/v1/scenes/missing/activate", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Same name twice: two scenes, two ids.
    let (_, first) = capture(&router, "Night", &[LIGHT]).await;
    let (_, second) = capture(&router, "Night", &[LIGHT]).await;
    assert_eq!(first["scene"]["id"], "night");
    assert_eq!(second["scene"]["id"], "night_2");

    // The limit.
    let mut status = StatusCode::CREATED;
    let mut body = Value::Null;
    for n in 0..vesta_core::MAX_SCENES {
        (status, body) = capture(&router, &format!("Scene {n}"), &[LIGHT]).await;
        if status != StatusCode::CREATED {
            break;
        }
    }
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "too_many_scenes");
    let (_, listed) = get(&router, "/api/v1/scenes").await;
    assert_eq!(
        listed["scenes"].as_array().unwrap().len(),
        vesta_core::MAX_SCENES
    );
}

// ---------------------------------------------------------------------------
// Failure and safety
// ---------------------------------------------------------------------------

fn scenes(steps: Value) -> Scenes {
    serde_json::from_value(json!({
        "schema_version": 1,
        "scenes": [{ "id": "leaving", "name": "Leaving", "steps": steps }]
    }))
    .unwrap()
}

#[tokio::test]
async fn an_offline_device_fails_only_its_own_steps() {
    let hub = hub()
        .await
        .with_scenes(
            scenes(json!([
                { "target": PORCH, "command": { "capability": "on_off", "action": "on" } },
                { "target": LIGHT, "command": { "capability": "on_off", "action": "on" } },
                { "target": "ghost/main", "command": { "capability": "on_off", "action": "on" } },
                { "target": FAN_LIGHT, "command": { "capability": "on_off", "action": "on" } }
            ])),
            MemoryStore,
        )
        .unwrap();
    let router = hub.router();
    home_ready(&router).await;
    wait_for(&router, LIGHT, "off", is_off).await;

    let result = activate(&router, "leaving").await;
    assert_eq!(
        result,
        json!({
            "scene_id": "leaving",
            "targets": 4,
            "failed": [{ "target": PORCH, "error": { "code": "offline" } }],
            "missing": ["ghost/main"]
        })
    );
    // The rest of the home did what the scene says.
    wait_for(&router, LIGHT, "on", is_on).await;
    wait_for(&router, FAN_LIGHT, "on", is_on).await;
}

#[tokio::test]
async fn a_thing_removed_from_the_home_is_left_out_and_said_so() {
    let dir = TempDir::new();
    let path = dir.0.join("scenes.json");
    let (router, mut ws) = served_with(hub().await.with_scenes_file(&path)).await;
    wait_for(&router, LIGHT, "off", is_off).await;

    // Saved while the fan (and its light) were in the home.
    let (status, body) = capture(&router, "Evening", &[LIGHT, FAN_LIGHT, BLIND]).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["skipped"], json!([]));

    // Then the fan is removed from the home, from the settings.
    let (status, _) = call(
        &router,
        Method::DELETE,
        "/api/v1/devices/living_room_fan",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Its steps are not sent and it is named as no longer in the home; the
    // rest of the scene runs.
    tap(
        &mut ws,
        LIGHT,
        json!({ "capability": "on_off", "action": "on" }),
    )
    .await;
    wait_for(&router, LIGHT, "on", is_on).await;
    let result = activate(&router, "evening").await;
    assert_eq!(
        result,
        json!({ "scene_id": "evening", "targets": 3, "failed": [], "missing": [FAN_LIGHT] })
    );
    wait_for(&router, LIGHT, "off", is_off).await;

    // A new scene does not take it: it is not there.
    let (status, body) = capture(&router, "Later", &[FAN_LIGHT, LIGHT]).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["skipped"], json!([FAN_LIGHT]));
    let (status, body) = capture(&router, "Fan only", &[FAN_LIGHT]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "nothing_to_save");

    // After a restart without the fan, the file still names it and still
    // loads whole: the scene is unchanged and runs the same way.
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(on_disk.contains(FAN_LIGHT), "{on_disk}");
    let mut config: Value = serde_json::from_str(HOME).unwrap();
    config["devices"]
        .as_array_mut()
        .unwrap()
        .retain(|device| device["id"] != "living_room_fan");
    let again = Hub::start(
        &HubConfig::from_json(&config.to_string()).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &registry(),
        HubOptions {
            auth: ApiAuth::Disabled,
            ..HubOptions::default()
        },
    )
    .await
    .unwrap()
    .with_scenes_file(&path);
    let router = again.router();
    let (_, listed) = get(&router, "/api/v1/scenes").await;
    let ids: Vec<&str> = listed["scenes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|scene| scene["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["evening", "later"]);
    for target in [LIGHT, BLIND] {
        wait_for(&router, target, "online", |_| true).await;
    }
    let result = activate(&router, "evening").await;
    assert_eq!(result["failed"], json!([]));
    assert_eq!(result["missing"], json!([FAN_LIGHT]));
}

#[tokio::test]
async fn sensitive_steps_never_run() {
    // What can be told from the command alone does not even load.
    for command in [
        json!({ "capability": "trigger", "action": "fire" }),
        json!({ "capability": "lock", "action": "unlock" }),
        json!({ "capability": "ev_charger", "action": "unlock" }),
        json!({ "capability": "ev_charger", "action": "pause" }),
    ] {
        let unsafe_scenes = scenes(json!([{ "target": STRIKE, "command": command }]));
        assert!(
            hub().await.with_scenes(unsafe_scenes, MemoryStore).is_err(),
            "{command}"
        );
    }

    // What depends on the endpoint (a file edited by hand: opening the
    // garage, switching a charger) loads, and is refused when the scene
    // runs. The rest of the scene still runs.
    let hub = hub()
        .await
        .with_scenes(
            scenes(json!([
                { "target": GARAGE, "command": { "capability": "cover", "action": "open" } },
                { "target": GARAGE, "command": { "capability": "cover", "action": "close" } },
                { "target": CHARGER, "command": { "capability": "on_off", "action": "off" } },
                { "target": LIGHT, "command": { "capability": "on_off", "action": "on" } }
            ])),
            MemoryStore,
        )
        .unwrap();
    let router = hub.router();
    home_ready(&router).await;
    let (_, garage_before) = endpoint(&router, GARAGE).await;

    let result = activate(&router, "leaving").await;
    let not_allowed = json!({ "code": "rejected", "reason": "not_allowed" });
    assert_eq!(
        result["failed"],
        json!([
            { "target": GARAGE, "error": not_allowed },
            { "target": CHARGER, "error": not_allowed }
        ])
    );
    wait_for(&router, LIGHT, "on", is_on).await;

    sleep(Duration::from_millis(300)).await;
    let (_, garage_after) = endpoint(&router, GARAGE).await;
    assert_eq!(garage_after, garage_before, "the garage door moved");
    assert_eq!(garage_after["cover"]["state"]["motion"], "stopped");
}

// ---------------------------------------------------------------------------
// Storage and sign-in
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vesta-hub-scenes-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn scenes_survive_a_restart_when_stored_in_a_file() {
    let dir = TempDir::new();
    let path = dir.0.join("scenes.json");

    let first = hub()
        .await
        .with_scenes(load_scenes(&path).unwrap(), JsonFileStore::new(&path))
        .unwrap();
    let router = first.router();
    home_ready(&router).await;
    assert!(!path.exists(), "no file until someone saves a scene");
    let (status, body) = capture(&router, "Good night", &[LIGHT, BLIND]).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let on_disk = Scenes::from_json(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(on_disk.scenes.len(), 1);
    assert_eq!(on_disk.scenes[0].id, "good_night");
    drop(first);

    let second = hub().await.with_scenes_file(&path);
    let router = second.router();
    let (_, listed) = get(&router, "/api/v1/scenes").await;
    assert_eq!(listed["scenes"], json!([body["scene"]]));

    let (status, _) = call(&router, Method::DELETE, "/api/v1/scenes/good_night", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let on_disk = Scenes::from_json(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(on_disk.scenes.is_empty());
}

#[tokio::test]
async fn a_broken_scenes_file_never_stops_the_home_and_is_left_alone() {
    let dir = TempDir::new();
    let path = dir.0.join("scenes.json");
    // Written by hand: a scene that would open the front door.
    let broken = json!({ "schema_version": 1, "scenes": [{
        "id": "welcome", "name": "Welcome",
        "steps": [{ "target": STRIKE, "command": { "capability": "trigger", "action": "fire" } }]
    }] })
    .to_string();
    std::fs::write(&path, &broken).unwrap();

    let hub = hub().await.with_scenes_file(&path);
    let router = hub.router();
    home_ready(&router).await;

    // The home works, without that scene.
    let (status, listed) = get(&router, "/api/v1/scenes").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["scenes"], json!([]));
    let (status, _) = post(&router, "/api/v1/scenes/welcome/activate", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // New scenes work for now, and the file someone has to look at is kept.
    let (status, _) = capture(&router, "Good night", &[LIGHT]).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
}

#[tokio::test]
async fn scenes_need_a_session() {
    let hub = hub_with(HubOptions {
        allowed_origins: vec!["http://localhost:5173".to_owned()],
        ..HubOptions::default()
    })
    .await;
    let router = hub.router();
    let (status, _) = get(&router, "/api/v1/scenes").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = capture(&router, "Night", &[LIGHT]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = post(&router, "/api/v1/scenes/night/activate", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ---------------------------------------------------------------------------
// Who may do what, from a phone
// ---------------------------------------------------------------------------

const ADMIN: &str = "phone-admin";
const MEMBER: &str = "phone-member";
const GUEST: &str = "phone-guest";

fn phone(id: &str, role: PhoneRole) -> Phone {
    let expires_at = (role == PhoneRole::Guest).then(|| {
        Timestamp::now()
            .checked_add(Duration::from_secs(3600))
            .unwrap()
    });
    Phone {
        id: id.to_owned(),
        name: id.to_owned(),
        role,
        added_at: Timestamp::now(),
        expires_at,
        last_seen_at: None,
        connected: false,
        invited_by: None,
        let_in_by: None,
    }
}

/// A home with sessions on (like a real one), one phone of each role, and
/// a scene that switches the light off.
async fn home_with_phones() -> (Hub, MemoryLink) {
    let link = MemoryLink::with_phones(vec![
        phone(ADMIN, PhoneRole::Admin),
        phone(MEMBER, PhoneRole::Member),
        phone(GUEST, PhoneRole::Guest),
    ]);
    let hub = hub_with(HubOptions {
        phone_link: Some(Arc::new(link.clone())),
        ..HubOptions::default()
    })
    .await
    .with_scenes(
        scenes(json!([
            { "target": LIGHT, "command": { "capability": "on_off", "action": "off" } }
        ])),
        MemoryStore,
    )
    .unwrap();
    (hub, link)
}

/// One HTTP connection from a phone, through its link.
async fn phone_http(link: &MemoryLink, id: &str) -> SendRequest<Body> {
    let io = link.open_stream(id).expect("the link refused the stream");
    let (sender, connection) = http1::handshake(TokioIo::new(io)).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    sender
}

async fn phone_call(
    sender: &mut SendRequest<Body>,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    timeout(Duration::from_secs(5), sender.ready())
        .await
        .expect("not ready in 5 s")
        .unwrap();
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, "phone.invalid");
    let body = match body {
        Some(value) => {
            request = request.header(CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = timeout(
        Duration::from_secs(5),
        sender.send_request(request.body(body).unwrap()),
    )
    .await
    .expect("no answer in 5 s")
    .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(Body::new(response.into_body()), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn refused(reply: &(StatusCode, Value)) -> bool {
    reply.0 == StatusCode::FORBIDDEN && reply.1["error"] == "not_allowed"
}

/// Whether the light is on, as the admin's phone sees it (`None` until
/// its device is online and its state known).
async fn light_on(link: &MemoryLink) -> Option<bool> {
    let mut phone = phone_http(link, ADMIN).await;
    let (_, snapshot) = phone_call(&mut phone, Method::GET, "/api/v1/devices", None).await;
    let (device_id, endpoint_id) = LIGHT.split_once('/').unwrap();
    let device = snapshot["devices"]
        .as_array()?
        .iter()
        .find(|device| device["id"] == device_id)?;
    if device["online"] != true {
        return None;
    }
    let endpoint = device["endpoints"]
        .as_array()?
        .iter()
        .find(|endpoint| endpoint["id"] == endpoint_id)?;
    endpoint["capabilities"]["on_off"]["state"]["on"].as_bool()
}

async fn wait_light(link: &MemoryLink, on: bool) {
    let waiting = async {
        while light_on(link).await != Some(on) {
            sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(Duration::from_secs(5), waiting)
        .await
        .unwrap_or_else(|_| panic!("the light never got {}", if on { "on" } else { "off" }));
}

#[tokio::test]
async fn every_phone_sees_the_scenes_and_only_admins_change_them() {
    let (_hub, link) = home_with_phones().await;
    // The admin's capture needs the light's state.
    wait_light(&link, false).await;
    // The admin last: its calls change the scenes.
    for (id, admin) in [(GUEST, false), (MEMBER, false), (ADMIN, true)] {
        let mut phone = phone_http(&link, id).await;
        let (status, listed) = phone_call(&mut phone, Method::GET, "/api/v1/scenes", None).await;
        assert_eq!(status, StatusCode::OK, "{id}");
        assert_eq!(listed["scenes"][0]["id"], "leaving", "{id}");

        let changes = [
            (
                Method::POST,
                "/api/v1/scenes/capture",
                Some(json!({ "name": "Night", "targets": [LIGHT] })),
            ),
            (
                Method::PATCH,
                "/api/v1/scenes/leaving",
                Some(json!({ "name": "Away" })),
            ),
            (Method::DELETE, "/api/v1/scenes/leaving", None),
        ];
        for (method, path, body) in changes {
            let reply = phone_call(&mut phone, method.clone(), path, body).await;
            if admin {
                assert!(
                    reply.0.is_success(),
                    "{id} {method} {path}: {} {}",
                    reply.0,
                    reply.1
                );
            } else {
                assert!(refused(&reply), "{id} {method} {path}: {reply:?}");
            }
        }
        if !admin {
            // Nothing changed.
            let (_, after) = phone_call(&mut phone, Method::GET, "/api/v1/scenes", None).await;
            assert_eq!(after, listed, "{id}");
        }
    }
}

#[tokio::test]
async fn members_activate_scenes_and_guests_do_not() {
    let (_hub, link) = home_with_phones().await;
    let io = link
        .open_stream(ADMIN)
        .expect("the link refused the stream");
    let (mut by_hand, _) = tokio_tungstenite::client_async("ws://phone.invalid/api/v1/ws", io)
        .await
        .unwrap();
    // The simulated light starts off.
    wait_light(&link, false).await;

    for (id, allowed) in [(GUEST, false), (MEMBER, true), (ADMIN, true)] {
        // Someone switches the light on first; the scene switches it off.
        tap(
            &mut by_hand,
            LIGHT,
            json!({ "capability": "on_off", "action": "on" }),
        )
        .await;
        wait_light(&link, true).await;

        let mut phone = phone_http(&link, id).await;
        let reply = phone_call(
            &mut phone,
            Method::POST,
            "/api/v1/scenes/leaving/activate",
            None,
        )
        .await;
        if allowed {
            assert_eq!(reply.0, StatusCode::OK, "{id}: {}", reply.1);
            assert_eq!(
                reply.1,
                json!({ "scene_id": "leaving", "targets": 1, "failed": [], "missing": [] }),
                "{id}"
            );
            wait_light(&link, false).await;
        } else {
            assert!(refused(&reply), "{id}: {reply:?}");
            sleep(Duration::from_millis(200)).await;
            assert_eq!(light_on(&link).await, Some(true), "a guest's scene ran");
        }
    }
}

#[tokio::test]
async fn a_new_role_counts_for_the_next_activation_on_the_same_stream() {
    let (_hub, link) = home_with_phones().await;
    let mut phone = phone_http(&link, MEMBER).await;
    let path = "/api/v1/scenes/leaving/activate";
    let (status, _) = phone_call(&mut phone, Method::POST, path, None).await;
    assert_eq!(status, StatusCode::OK);

    let later = Timestamp::now()
        .checked_add(Duration::from_secs(3600))
        .unwrap();
    link.set_role(MEMBER, PhoneRole::Guest, Some(later))
        .unwrap();
    assert!(refused(
        &phone_call(&mut phone, Method::POST, path, None).await
    ));
    let (status, _) = phone_call(&mut phone, Method::GET, "/api/v1/scenes", None).await;
    assert_eq!(status, StatusCode::OK);
}
