//! A V2C charger's key from the screen, end to end, against a pretend
//! charger and a pretend cloud on loopback:
//! - put in while the charger is added ("Connect an app": refused once,
//!   then taken);
//! - replaced, taken out and put in again from its settings, behind the
//!   settings PIN;
//! - with the solar panels said there too.
//!
//! The key must never leave the Hub: not in an answer, a WebSocket message,
//! the log, an error or the device's kept state. In a test binary of its
//! own, because it captures the log of the whole process.

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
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
    AccountFailure, AccountSession, AccountStep, Dashboard, Device, DeviceSettings, HubConfig,
    ServerMessage, SettingValue,
};
use vesta_driver_v2c::mock::{MockCharger, MockCloud};
use vesta_driver_v2c::{V2cChargers, V2cSettings};
use vesta_drivers::Registry;
use vesta_hub::{ApiAuth, Hub, HubOptions, JsonConfigStore, StateStorage, bind_loopback};

const KEY: &str = "SECRET-v2c-key-0001";
const WRONG: &str = "SECRET-v2c-wrong-0002";
const OTHER: &str = "SECRET-v2c-other-0003";
const PIN: &str = "8642";

const HOME: &str = r#"{ "schema_version": 1, "home_name": "Test Home", "devices": [] }"#;

const DASHBOARD: &str = r#"{
  "schema_version": 1,
  "theme": { "preset": "glass-dark", "auto_dark_mode": true, "touch_scale": "large" },
  "kiosk": { "screensaver_timeout_sec": 120 },
  "pages": [{ "id": "home", "title": "Home", "grid_columns": 4, "widgets": [] }]
}"#;

/// The process's log, all of it.
fn logs() -> &'static Mutex<Vec<u8>> {
    struct Capture;

    impl io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            logs().lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    static LOGS: OnceLock<Mutex<Vec<u8>>> = OnceLock::new();
    static INSTALLED: OnceLock<()> = OnceLock::new();
    let logs = LOGS.get_or_init(Mutex::default);
    INSTALLED.get_or_init(|| {
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .without_time()
            .with_writer(|| Capture)
            .finish();
        tracing::subscriber::set_global_default(subscriber).unwrap();
    });
    logs
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vesta-v2c-key-test-{}-{}",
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

struct Panel {
    router: Router,
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    /// Every answer and WebSocket message.
    seen: String,
}

impl Panel {
    async fn call(
        &mut self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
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
        self.seen.push_str(&text);
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn step(&mut self, method: Method, path: &str, body: Option<Value>) -> AccountStep {
        let (status, body) = self.call(method, path, body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_value::<AccountSession>(body).unwrap().step
    }

    async fn change(&mut self, changes: Value) -> (StatusCode, Value) {
        self.call(
            Method::PUT,
            "/api/v1/devices/car_charger/settings",
            Some(json!({ "pin": PIN, "changes": changes })),
        )
        .await
    }

    /// The charger as the next snapshot shows it.
    async fn charger(&mut self) -> Device {
        loop {
            let message = timeout(Duration::from_secs(10), self.ws.next())
                .await
                .expect("no message within 10 s")
                .expect("connection closed")
                .unwrap();
            if let Message::Text(text) = message {
                self.seen.push_str(text.as_str());
                if let ServerMessage::Snapshot(snapshot) =
                    serde_json::from_str(text.as_str()).unwrap()
                    && let Some(charger) =
                        snapshot.devices.into_iter().find(|d| d.id == "car_charger")
                {
                    return charger;
                }
            }
        }
    }
}

fn hours_editable(charger: &Device) -> bool {
    charger.endpoints[0]
        .capabilities
        .ev_charger
        .as_ref()
        .unwrap()
        .features
        .charging_schedule
        .is_some()
}

fn key_setting(settings: &Value) -> SettingValue {
    let settings: DeviceSettings = serde_json::from_value(settings.clone()).unwrap();
    settings
        .settings
        .into_iter()
        .find(|setting| setting.key == "cloud_key")
        .unwrap()
        .value
}

fn secret(value: &str) -> Value {
    json!([{ "key": "cloud_key", "to": { "kind": "secret", "value": value } }])
}

#[tokio::test(flavor = "multi_thread")]
async fn the_key_never_leaves_the_hub() {
    logs();
    let charger = MockCharger::start(MockCharger::sample()).await;
    let cloud = MockCloud::start(KEY).await;
    let dir = TempDir::new();
    let path = dir.0.join("config.json");
    fs::write(&path, HOME).unwrap();
    let mut registry = Registry::builtin();
    registry.register_settings("v2c", Arc::new(V2cSettings::with_cloud(&cloud.base())));
    // Exactly the pretend charger: never the home network.
    let v2c = V2cChargers::only([charger.addr()])
        .with_waits(Duration::from_millis(500), Duration::from_secs(2))
        .with_cloud(&cloud.base());
    let hub = Hub::start(
        &HubConfig::from_json(HOME).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &registry,
        HubOptions {
            auth: ApiAuth::Disabled,
            driver_state: StateStorage::Dir(dir.0.join("state")),
            ..HubOptions::default()
        },
    )
    .await
    .unwrap()
    .with_config_store(JsonConfigStore::new(&path))
    .with_accounts(vec![Arc::new(v2c)]);
    let router = hub.router();
    let listener = bind_loopback(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(hub.serve(listener, std::future::pending()));
    let (ws, _) = connect_async(format!("ws://{addr}/api/v1/ws"))
        .await
        .unwrap();
    let mut panel = Panel {
        router,
        ws,
        seen: String::new(),
    };

    // Added with its key: refused once, then taken.
    let (_, session) = panel
        .call(Method::POST, "/api/v1/accounts/v2c_chargers/sessions", None)
        .await;
    let id = session["id"].as_str().unwrap().to_owned();
    let found = loop {
        match panel
            .step(Method::GET, &format!("/api/v1/account-sessions/{id}"), None)
            .await
        {
            AccountStep::Working { .. } => sleep(Duration::from_millis(30)).await,
            AccountStep::Review { found } => break found,
            other => panic!("unexpected {other:?}"),
        }
    };
    let step = panel
        .step(
            Method::POST,
            &format!("/api/v1/account-sessions/{id}/add"),
            Some(json!({ "things": [found[0].id] })),
        )
        .await;
    assert!(
        matches!(step, AccountStep::Ask { error: None, .. }),
        "{step:?}"
    );
    let step = panel
        .step(
            Method::POST,
            &format!("/api/v1/account-sessions/{id}/answer"),
            Some(json!({ "value": WRONG })),
        )
        .await;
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
    let step = panel
        .step(
            Method::POST,
            &format!("/api/v1/account-sessions/{id}/answer"),
            Some(json!({ "value": KEY })),
        )
        .await;
    assert_eq!(step, AccountStep::Done { added: 1 });
    assert!(
        hours_editable(&panel.charger().await),
        "the hours can be changed"
    );
    let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["devices"][0]["config"]["cloud_api_key"], KEY);

    // Its settings show only that a key is set.
    let (status, settings) = panel
        .call(Method::GET, "/api/v1/devices/car_charger/settings", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        key_setting(&settings),
        SettingValue::Secret {
            set: true,
            max_chars: 512
        }
    );
    let (status, _) = panel
        .call(
            Method::PUT,
            "/api/v1/settings-pin",
            Some(json!({ "new": PIN })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Replaced by one the cloud refuses: nothing changes.
    let (status, refused) = panel.change(secret(OTHER)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(refused, json!({ "error": "not_accepted" }));
    // No internet, the daily limit: nothing changes either. (The same key
    // again is no change at all, so another one is tried.)
    cloud.set_status(503);
    let (status, refused) = panel.change(secret(OTHER)).await;
    assert_eq!(
        (status, refused),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": "not_checked" })
        )
    );
    cloud.set_status(429);
    let (status, refused) = panel.change(secret(OTHER)).await;
    assert_eq!(
        (status, refused),
        (
            StatusCode::TOO_MANY_REQUESTS,
            json!({ "error": "try_later" })
        )
    );
    cloud.set_status(0);
    let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["devices"][0]["config"]["cloud_api_key"], KEY);

    // Taken out: the hours are set in V2C's app again.
    let (status, settings) = panel
        .change(json!([{ "key": "cloud_key", "to": { "kind": "clear" } }]))
        .await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(
        key_setting(&settings),
        SettingValue::Secret {
            set: false,
            max_chars: 512
        }
    );
    assert!(!hours_editable(&panel.charger().await));
    let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["devices"][0]["config"].get("cloud_api_key"), None);

    // Put in again, and the solar panels said.
    let (status, settings) = panel.change(secret(KEY)).await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert!(hours_editable(&panel.charger().await));
    let (status, _) = panel
        .change(json!([{ "key": "solar", "to": { "kind": "switch", "on": true } }]))
        .await;
    assert_eq!(status, StatusCode::OK);
    let charger_now = panel.charger().await;
    assert!(
        charger_now
            .endpoints
            .iter()
            .any(|endpoint| endpoint.id == "solar"),
        "the solar panels show"
    );
    assert!(hours_editable(&charger_now), "the key stays");

    // The cloud was only ever asked that one read, for this charger; the
    // charger was only read.
    let calls = cloud.calls();
    assert!(!calls.is_empty());
    assert!(
        calls
            .iter()
            .all(|call| call == "GET /device/reported?deviceId=ABC123"),
        "{calls:?}"
    );
    assert!(charger.writes().is_empty());

    // Never anywhere but the config file.
    sleep(Duration::from_millis(500)).await;
    let logged = String::from_utf8_lossy(&logs().lock().unwrap()).into_owned();
    let mut kept = String::new();
    for file in fs::read_dir(dir.0.join("state")).into_iter().flatten() {
        kept.push_str(&fs::read_to_string(file.unwrap().path()).unwrap_or_default());
    }
    for secret in [KEY, WRONG, OTHER, PIN] {
        assert!(!panel.seen.contains(secret), "{secret} reached a client");
        assert!(!logged.contains(secret), "{secret} was logged");
        assert!(!kept.contains(secret), "{secret} is in the charger's state");
    }
    assert!(
        logged.contains("device settings changed"),
        "the log is captured"
    );
}
