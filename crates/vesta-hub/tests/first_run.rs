//! The first run end to end: a Hub started on an empty folder
//! ([`HomeFolder`]) is a real, empty home that is not set up; it is named,
//! given a settings PIN, things and a screen through the API, like the
//! panel does, and finished. Started again from the same folder it is the
//! same home. A folder that already holds a home comes up set up and
//! untouched.

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use tokio::time::sleep;
use tower::ServiceExt;
use vesta_core::{AccountProvider, HubConfig, SetupState};
use vesta_drivers::DemoApp;
use vesta_hub::{ApiAuth, HomeFolder, Hub, HubOptions, Registry};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vesta-hub-first-run-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The files of the home itself in `dir` (`HomeFolder::HOME_FILES`), by
/// name. Whatever else the hub keeps there (its key, the phones,
/// `link.json`, …) is not the home and is left out on purpose.
fn home_files_in(dir: &Path) -> Vec<&'static str> {
    HomeFolder::HOME_FILES
        .into_iter()
        .filter(|name| dir.join(name).exists())
        .collect()
}

/// What the hub keeps in a home's folder besides the home: the link's key,
/// the phones and their lock, where the link listens and how phones look
/// the home up (`vesta-hubd --home`), the app's remembered port. Contents
/// do not matter here: the folder never reads them.
const HUB_OWN_FILES: [&str; 6] = [
    "identity.key",
    "clients.json",
    "clients.lock",
    "link.json",
    "lookup.key",
    "panel-port",
];

fn write_hub_own_files(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    for name in HUB_OWN_FILES {
        fs::write(dir.join(name), "{}").unwrap();
    }
}

/// The made-up app without its waits.
fn instant_app() -> Vec<Arc<dyn AccountProvider>> {
    vec![Arc::new(DemoApp::with_waits(
        Duration::ZERO,
        Duration::ZERO,
    ))]
}

/// The home in `dir`, as `vesta-hubd --home` runs it, with sign-in off so
/// the router can be called directly (the panel is an admin either way).
async fn start(dir: &Path) -> Hub {
    HomeFolder::load(dir)
        .unwrap()
        .start(
            &Registry::builtin(),
            HubOptions {
                auth: ApiAuth::Disabled,
                ..HubOptions::default()
            },
        )
        .await
        .unwrap()
        .with_demo_accounts(instant_app())
}

struct Reply {
    status: StatusCode,
    json: Value,
    no_store: bool,
}

impl Reply {
    fn error(&self) -> Option<&str> {
        self.json.get("error").and_then(Value::as_str)
    }
}

async fn call(app: &Router, method: Method, path: &str, body: Option<Value>) -> Reply {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "127.0.0.1:8080");
    let body = match body {
        Some(value) => {
            request = request.header(CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let no_store = response
        .headers()
        .get(CACHE_CONTROL)
        .is_some_and(|value| value == "no-store");
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    Reply {
        status,
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        no_store,
    }
}

async fn get(app: &Router, path: &str) -> Value {
    let reply = call(app, Method::GET, path, None).await;
    assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.json);
    reply.json
}

/// "Connect an app" with the made-up app, adding everything it offers.
async fn bring_in_things(app: &Router) -> usize {
    let session = call(
        app,
        Method::POST,
        "/api/v1/accounts/demo_app/sessions",
        None,
    )
    .await;
    assert_eq!(session.status, StatusCode::OK, "{}", session.json);
    let id = session.json["id"].as_str().unwrap().to_owned();
    let path = format!("/api/v1/account-sessions/{id}");
    let mut step = call(
        app,
        Method::POST,
        &format!("{path}/answer"),
        Some(json!({ "value": "abc123" })),
    )
    .await
    .json["step"]
        .clone();
    while step["step"] != "review" {
        sleep(Duration::from_millis(20)).await;
        step = get(app, &path).await["step"].clone();
    }
    let ready: Vec<Value> = step["found"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|thing| thing["status"] == "ready")
        .map(|thing| thing["id"].clone())
        .collect();
    let done = call(
        app,
        Method::POST,
        &format!("{path}/add"),
        Some(json!({ "things": ready })),
    )
    .await;
    assert_eq!(done.json["step"]["step"], "done", "{}", done.json);
    usize::try_from(done.json["step"]["added"].as_u64().unwrap()).unwrap()
}

#[tokio::test]
async fn an_empty_folder_is_set_up_through_the_api_and_stays_set_up() {
    let dir = TempDir::new();
    let hub = start(&dir.0).await;
    let app = hub.router();

    // A real home, empty, that says it is not set up. Nothing is written.
    let home = call(&app, Method::GET, "/api/v1/home", None).await;
    assert_eq!(home.status, StatusCode::OK);
    assert!(home.no_store);
    assert_eq!(home.json, json!({ "set_up": false }));
    assert_eq!(get(&app, "/api/v1/devices").await["devices"], json!([]));
    assert_eq!(get(&app, "/api/v1/dashboard").await["pages"], json!([]));
    assert_eq!(
        home_files_in(&dir.0),
        Vec::<&str>::new(),
        "nothing of the home is written before something is saved"
    );

    // The first run cannot end without a settings PIN, not even with a
    // name in the same request.
    let early = call(
        &app,
        Method::PATCH,
        "/api/v1/home",
        Some(json!({ "name": "Casa", "set_up": true })),
    )
    .await;
    assert_eq!(early.status, StatusCode::FORBIDDEN);
    assert_eq!(early.error(), Some("pin_not_set"));
    assert_eq!(get(&app, "/api/v1/home").await, json!({ "set_up": false }));

    // "What do you call this home?"
    let named = call(
        &app,
        Method::PATCH,
        "/api/v1/home",
        Some(json!({ "name": "  Casa de prueba " })),
    )
    .await;
    assert_eq!(named.status, StatusCode::OK, "{}", named.json);
    assert_eq!(
        named.json,
        json!({ "name": "Casa de prueba", "set_up": false })
    );
    let saved =
        HubConfig::from_json(&fs::read_to_string(dir.file("config.json")).unwrap()).unwrap();
    assert_eq!(saved.name(), Some("Casa de prueba"));
    assert_eq!(saved.setup, SetupState::Pending);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dir.file("config.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "config.json will hold device keys");
    }

    // The settings PIN, the things, the screen.
    let pin = call(
        &app,
        Method::PUT,
        "/api/v1/settings-pin",
        Some(json!({ "new": "2468" })),
    )
    .await;
    assert_eq!(pin.status, StatusCode::NO_CONTENT, "{}", pin.json);
    let added = bring_in_things(&app).await;
    assert!(added > 0);
    let mut dashboard = get(&app, "/api/v1/dashboard").await;
    let revision = call(&app, Method::GET, "/api/v1/dashboard", None).await;
    assert_eq!(revision.status, StatusCode::OK);
    dashboard["pages"] = json!([{ "id": "home", "title": "Casa", "grid_columns": 4, "widgets": [
        { "type": "clock-weather", "col_span": 2, "row_span": 1 },
        { "type": "light-control", "target": "demo_desk_lamp/main", "col_span": 2, "row_span": 1 }
    ] }]);
    let etag = app
        .clone()
        .oneshot(
            Request::get("/api/v1/dashboard")
                .header("host", "127.0.0.1:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .headers()["etag"]
        .to_str()
        .unwrap()
        .to_owned();
    let put = app
        .clone()
        .oneshot(
            Request::put("/api/v1/dashboard")
                .header("host", "127.0.0.1:8080")
                .header(CONTENT_TYPE, "application/json")
                .header("if-match", etag)
                .body(Body::from(dashboard.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put.status(), StatusCode::OK);

    // Done.
    let finished = call(
        &app,
        Method::PATCH,
        "/api/v1/home",
        Some(json!({ "set_up": true })),
    )
    .await;
    assert_eq!(finished.status, StatusCode::OK, "{}", finished.json);
    assert_eq!(
        finished.json,
        json!({ "name": "Casa de prueba", "set_up": true })
    );
    let text = fs::read_to_string(dir.file("config.json")).unwrap();
    assert!(!text.contains("setup"), "a home that is set up: {text}");
    // Finishing again changes nothing.
    let again = call(
        &app,
        Method::PATCH,
        "/api/v1/home",
        Some(json!({ "set_up": true })),
    )
    .await;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(fs::read_to_string(dir.file("config.json")).unwrap(), text);

    let devices_before = get(&app, "/api/v1/devices").await["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|device| device["id"].clone())
        .collect::<Vec<_>>();
    let dashboard_before = get(&app, "/api/v1/dashboard").await;
    drop(app);
    drop(hub);

    // Started again from the same folder: the same home.
    let hub = start(&dir.0).await;
    let app = hub.router();
    assert_eq!(
        get(&app, "/api/v1/home").await,
        json!({ "name": "Casa de prueba", "set_up": true })
    );
    let devices_after = get(&app, "/api/v1/devices").await["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|device| device["id"].clone())
        .collect::<Vec<_>>();
    assert_eq!(devices_after, devices_before);
    assert_eq!(devices_after.len(), added);
    assert_eq!(get(&app, "/api/v1/dashboard").await, dashboard_before);
    let pairing = get(&app, "/api/v1/pairing").await;
    assert_eq!(pairing["pin_set"], true, "{pairing}");
    // The PIN is the one chosen: a new one is not accepted as the first.
    let other = call(
        &app,
        Method::PUT,
        "/api/v1/settings-pin",
        Some(json!({ "new": "1357" })),
    )
    .await;
    assert_eq!(other.status, StatusCode::FORBIDDEN, "{}", other.json);
}

#[tokio::test]
async fn a_restart_half_way_resumes_the_first_run() {
    let dir = TempDir::new();
    {
        let hub = start(&dir.0).await;
        let app = hub.router();
        let named = call(
            &app,
            Method::PATCH,
            "/api/v1/home",
            Some(json!({ "name": "Casa" })),
        )
        .await;
        assert_eq!(named.status, StatusCode::OK);
    }
    // Named, no PIN, no screen yet: still not set up, and still asking.
    let folder = HomeFolder::load(&dir.0).unwrap();
    assert!(!folder.is_new());
    assert!(folder.dashboard().pages.is_empty());
    let hub = start(&dir.0).await;
    let app = hub.router();
    assert_eq!(
        get(&app, "/api/v1/home").await,
        json!({ "name": "Casa", "set_up": false })
    );
    assert_eq!(get(&app, "/api/v1/pairing").await["pin_set"], false);
}

#[tokio::test]
async fn an_existing_home_comes_up_set_up_and_untouched() {
    let dir = TempDir::new();
    fs::create_dir_all(&dir.0).unwrap();
    // Laid out by hand, before the first run existed: no `setup`.
    let config = r#"{
  "schema_version": 1,
  "home_name": "Home",
  "devices": [
    { "id": "lamp", "name": "Lamp", "driver": "sim", "config": { "model": "light", "latency_ms": 10 } }
  ]
}
"#;
    let dashboard = r#"{
  "schema_version": 1,
  "theme": { "preset": "glass-dark", "auto_dark_mode": true, "touch_scale": "large" },
  "kiosk": { "screensaver_timeout_sec": 120 },
  "pages": [{ "id": "home", "title": "Home", "grid_columns": 4, "widgets": [] }]
}
"#;
    fs::write(dir.file("config.json"), config).unwrap();
    fs::write(dir.file("dashboard.json"), dashboard).unwrap();

    let hub = start(&dir.0).await;
    let app = hub.router();
    assert_eq!(
        get(&app, "/api/v1/home").await,
        json!({ "name": "Home", "set_up": true })
    );
    assert_eq!(
        get(&app, "/api/v1/devices").await["devices"][0]["id"],
        "lamp"
    );
    drop(app);
    drop(hub);
    assert_eq!(fs::read_to_string(dir.file("config.json")).unwrap(), config);
    assert_eq!(
        fs::read_to_string(dir.file("dashboard.json")).unwrap(),
        dashboard
    );
    assert_eq!(home_files_in(&dir.0), ["config.json", "dashboard.json"]);

    // A file that is there but broken stops the hub; it is never replaced.
    fs::write(dir.file("dashboard.json"), "{ not json").unwrap();
    assert!(HomeFolder::load(&dir.0).is_err());
    assert_eq!(
        fs::read_to_string(dir.file("dashboard.json")).unwrap(),
        "{ not json"
    );
}

#[tokio::test]
async fn what_the_home_route_refuses() {
    let dir = TempDir::new();
    let hub = start(&dir.0).await;
    let app = hub.router();
    for (body, code) in [
        (json!({ "name": "" }), "invalid_name"),
        (json!({ "name": "   " }), "invalid_name"),
        (json!({ "name": "Ca\u{202E}sa" }), "invalid_name"),
        (json!({ "name": "x".repeat(41) }), "invalid_name"),
        (json!({ "name": 3 }), "invalid_update"),
        (json!({ "set_up": false }), "invalid_update"),
    ] {
        let reply = call(&app, Method::PATCH, "/api/v1/home", Some(body.clone())).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(reply.error(), Some(code), "{body}");
        assert!(reply.no_store, "{body}");
    }
    let not_json = app
        .clone()
        .oneshot(
            Request::patch("/api/v1/home")
                .header("host", "127.0.0.1:8080")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from("{"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(not_json.status(), StatusCode::BAD_REQUEST);
    let plain = app
        .clone()
        .oneshot(
            Request::patch("/api/v1/home")
                .header("host", "127.0.0.1:8080")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(plain.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    // Nothing of that was saved.
    assert_eq!(home_files_in(&dir.0), Vec::<&str>::new());
    assert_eq!(get(&app, "/api/v1/home").await, json!({ "set_up": false }));
}

/// Captures `targets` as a scene called `name`, as the editor does.
async fn capture(app: &Router, name: &str, targets: &[&str]) -> Reply {
    call(
        app,
        Method::POST,
        "/api/v1/scenes/capture",
        Some(json!({ "name": name, "targets": targets })),
    )
    .await
}

#[tokio::test]
async fn scenes_are_kept_with_the_home_s_other_files() {
    let dir = TempDir::new();
    let hub = start(&dir.0).await;
    let app = hub.router();

    // A home that is not set up yet has no scenes, and the first run
    // writes none.
    assert_eq!(get(&app, "/api/v1/scenes").await["scenes"], json!([]));
    let named = call(
        &app,
        Method::PATCH,
        "/api/v1/home",
        Some(json!({ "name": "Casa" })),
    )
    .await;
    assert_eq!(named.status, StatusCode::OK);
    let pin = call(
        &app,
        Method::PUT,
        "/api/v1/settings-pin",
        Some(json!({ "new": "2468" })),
    )
    .await;
    assert_eq!(pin.status, StatusCode::NO_CONTENT);
    bring_in_things(&app).await;
    let done = call(
        &app,
        Method::PATCH,
        "/api/v1/home",
        Some(json!({ "set_up": true })),
    )
    .await;
    assert_eq!(done.status, StatusCode::OK);
    assert_eq!(
        home_files_in(&dir.0),
        ["config.json"],
        "no scenes, no screen yet"
    );
    assert_eq!(get(&app, "/api/v1/scenes").await["scenes"], json!([]));

    // A scene saved afterwards lands in the home's folder...
    let captured = capture(&app, "Evening", &["demo_desk_lamp/main"]).await;
    assert_eq!(captured.status, StatusCode::CREATED, "{}", captured.json);
    assert!(dir.file("scenes.json").is_file());
    drop(app);
    drop(hub);

    // ...and is there after a restart.
    let hub = start(&dir.0).await;
    let app = hub.router();
    let scenes = get(&app, "/api/v1/scenes").await;
    assert_eq!(scenes["scenes"][0]["name"], "Evening", "{scenes}");
}

#[tokio::test]
async fn a_broken_scenes_file_does_not_hold_up_the_first_run() {
    let dir = TempDir::new();
    fs::create_dir_all(&dir.0).unwrap();
    // Left over, or damaged: never a reason for the home not to start.
    fs::write(dir.file("scenes.json"), "{ not json").unwrap();
    let hub = start(&dir.0).await;
    let app = hub.router();
    assert_eq!(get(&app, "/api/v1/home").await, json!({ "set_up": false }));
    assert_eq!(get(&app, "/api/v1/scenes").await["scenes"], json!([]));
    for (body, status) in [
        (json!({ "name": "Casa" }), StatusCode::OK),
        (json!({ "set_up": true }), StatusCode::FORBIDDEN),
    ] {
        let reply = call(&app, Method::PATCH, "/api/v1/home", Some(body)).await;
        assert_eq!(reply.status, status, "{}", reply.json);
    }
    let pin = call(
        &app,
        Method::PUT,
        "/api/v1/settings-pin",
        Some(json!({ "new": "2468" })),
    )
    .await;
    assert_eq!(pin.status, StatusCode::NO_CONTENT);
    let done = call(
        &app,
        Method::PATCH,
        "/api/v1/home",
        Some(json!({ "set_up": true })),
    )
    .await;
    assert_eq!(done.status, StatusCode::OK);
    // The file is left for someone to look at.
    assert_eq!(
        fs::read_to_string(dir.file("scenes.json")).unwrap(),
        "{ not json"
    );
}

#[tokio::test]
async fn the_hub_s_own_files_never_decide_whether_there_is_a_home() {
    // A new home whose folder already holds what the hub keeps for itself
    // (the link starts before the first run, a PIN may be chosen half way):
    // still new, still not set up, and the first run goes on.
    let dir = TempDir::new();
    write_hub_own_files(&dir.0);
    fs::write(dir.file("settings-pin.json"), "{ not a pin record").unwrap();
    let folder = HomeFolder::load(&dir.0).unwrap();
    assert!(folder.is_new());
    assert_eq!(folder.config().setup, SetupState::Pending);
    let hub = start(&dir.0).await;
    let app = hub.router();
    assert_eq!(get(&app, "/api/v1/home").await, json!({ "set_up": false }));
    assert_eq!(get(&app, "/api/v1/devices").await["devices"], json!([]));
    assert_eq!(home_files_in(&dir.0), Vec::<&str>::new());
    let named = call(
        &app,
        Method::PATCH,
        "/api/v1/home",
        Some(json!({ "name": "Casa" })),
    )
    .await;
    assert_eq!(named.status, StatusCode::OK);
    assert_eq!(home_files_in(&dir.0), ["config.json"]);
    drop(app);
    drop(hub);
    // The hub's files were not touched by the home.
    for name in HUB_OWN_FILES {
        assert_eq!(fs::read_to_string(dir.file(name)).unwrap(), "{}", "{name}");
    }

    // A home that is set up, with the same files around it: set up.
    let set_up = TempDir::new();
    write_hub_own_files(&set_up.0);
    fs::write(
        set_up.file("config.json"),
        r#"{ "schema_version": 1, "home_name": "Home" }"#,
    )
    .unwrap();
    let folder = HomeFolder::load(&set_up.0).unwrap();
    assert!(!folder.is_new());
    assert!(folder.config().setup.is_done());
    let hub = start(&set_up.0).await;
    assert_eq!(
        get(&hub.router(), "/api/v1/home").await,
        json!({ "name": "Home", "set_up": true })
    );
}
