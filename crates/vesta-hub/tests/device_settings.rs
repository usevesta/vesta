//! A device's settings from the screen, end to end: a real Hub with a
//! test driver that declares a switch and a secret (a key its pretend
//! service checks), driven over HTTP and WebSocket like the panel does.
//! The secret must never leave the Hub: not in an answer, a WebSocket
//! message, the log, the device's kept state or an error.

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::io;
use std::net::SocketAddr;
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
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tower::ServiceExt;
use vesta_core::{
    Capabilities, Command, Dashboard, DeviceConfig, DeviceDescriptor, DeviceDriver, DeviceSettings,
    DriverError, Endpoint, EndpointId, EndpointType, EventSink, HouseholdSettings, HubConfig,
    LocalizedText, NewSetting, OnOffCapability, ServerMessage, SettingChange, SettingRefusal,
    SettingValue, Snapshot, async_trait,
};
use vesta_hub::{
    ApiAuth, ConfigStore, Hub, HubOptions, JsonConfigStore, Registry, StateStorage, bind_loopback,
};

use common::shows_pin;

const SECRETS: [&str; 3] = ["SECRET-key-one", "SECRET-key-two", "SECRET-wrong-key"];
const PIN: &str = "2468";

const HOME: &str = r#"{
  "schema_version": 1,
  "home_name": "Test Home",
  "future_setting": { "kept": true },
  "devices": [
    { "id": "porch", "name": "Porch", "driver": "keyed", "config": { "extra": false } },
    { "id": "lamp", "name": "Lamp", "driver": "sim", "config": { "model": "light", "latency_ms": 0 } }
  ]
}
"#;

const DASHBOARD: &str = r#"{
  "schema_version": 1,
  "theme": { "preset": "glass-dark", "auto_dark_mode": true, "touch_scale": "large" },
  "kiosk": { "screensaver_timeout_sec": 120 },
  "pages": [{ "id": "home", "title": "Home", "grid_columns": 4, "widgets": [] }]
}"#;

// ---------------------------------------------------------------------------
// A test driver whose description follows its settings, and its settings
// ---------------------------------------------------------------------------

/// One switch, and a second one (`extra`) when its settings say so.
struct Keyed {
    extra: bool,
    /// Starts counted, to see the device start again.
    starts: Arc<AtomicUsize>,
}

fn switch_part(id: &str, name: &str) -> Endpoint {
    Endpoint {
        id: EndpointId::new(id).unwrap(),
        name: name.to_owned(),
        endpoint_type: EndpointType::Switch,
        room: None,
        capabilities: Capabilities {
            on_off: Some(OnOffCapability {
                features: None,
                state: None,
            }),
            ..Capabilities::default()
        },
    }
}

#[async_trait]
impl DeviceDriver for Keyed {
    fn describe(&self) -> DeviceDescriptor {
        let mut endpoints = vec![switch_part("main", "Main")];
        if self.extra {
            endpoints.push(switch_part("extra", "Extra"));
        }
        DeviceDescriptor { endpoints }
    }

    async fn execute(&self, _: &EndpointId, _: Command) -> Result<(), DriverError> {
        Ok(())
    }

    async fn run(&self, sink: EventSink) -> Result<(), DriverError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        sink.availability(true).await?;
        std::future::pending().await
    }
}

/// `extra` (a switch) and `key` (a secret its pretend service checks:
/// `SECRET-wrong-key` is refused, `offline` cannot be checked, `limit` is
/// over the day's limit).
struct KeyedSettings;

#[async_trait]
impl HouseholdSettings for KeyedSettings {
    fn settings(&self, config: &Value) -> Vec<vesta_core::DeviceSetting> {
        vec![
            vesta_core::DeviceSetting {
                key: "extra".to_owned(),
                label: LocalizedText::new("Extra", "Extra"),
                help: Vec::new(),
                value: SettingValue::Switch {
                    on: config["extra"].as_bool().unwrap_or(false),
                },
            },
            vesta_core::DeviceSetting {
                key: "key".to_owned(),
                label: LocalizedText::new("Key", "Clave"),
                help: vec![LocalizedText::new("Where to get it", "Dónde conseguirla")],
                value: SettingValue::Secret {
                    set: config.get("key").is_some(),
                    max_chars: 64,
                },
            },
        ]
    }

    fn apply(&self, config: &Value, changes: &[SettingChange]) -> Result<Value, SettingRefusal> {
        let mut next = config.clone();
        for change in changes {
            match (change.key.as_str(), &change.to) {
                ("extra" | "broken", NewSetting::Switch { on }) => {
                    next[change.key.as_str()] = json!(on);
                }
                ("key", NewSetting::Secret { value }) if !value.trim().is_empty() => {
                    next["key"] = json!(value.trim());
                }
                ("key", NewSetting::Clear) => {
                    next.as_object_mut().unwrap().remove("key");
                }
                ("extra" | "key" | "broken", _) => return Err(SettingRefusal::Invalid),
                _ => return Err(SettingRefusal::UnknownSetting),
            }
        }
        Ok(next)
    }

    async fn check(&self, before: &Value, after: Value) -> Result<Value, SettingRefusal> {
        if after.get("key") == before.get("key") {
            return Ok(after);
        }
        match after["key"].as_str() {
            Some("SECRET-wrong-key") => Err(SettingRefusal::NotAccepted),
            Some("offline") => Err(SettingRefusal::Offline),
            Some("limit") => Err(SettingRefusal::TryLater),
            // Learned on the way, and saved with it.
            Some(_) => {
                let mut after = after;
                after["checked"] = json!(true);
                Ok(after)
            }
            None => Ok(after),
        }
    }
}

fn registry(starts: &Arc<AtomicUsize>) -> Registry {
    let mut registry = Registry::builtin();
    let starts = Arc::clone(starts);
    registry
        .register("keyed", move |config, _| {
            // Settings this driver cannot run with.
            if config["broken"] == json!(true) {
                return Err(DriverError::InvalidConfig("broken".to_owned()));
            }
            Ok(Arc::new(Keyed {
                extra: config["extra"].as_bool().unwrap_or(false),
                starts: Arc::clone(&starts),
            }) as Arc<dyn DeviceDriver>)
        })
        .register_settings("keyed", Arc::new(KeyedSettings));
    registry
}

// ---------------------------------------------------------------------------
// The Hub, the panel, and everything that left the Hub
// ---------------------------------------------------------------------------

/// The Hub's log, all of it, for this test binary.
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
            "vesta-device-settings-test-{}-{}",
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

struct Answer {
    status: StatusCode,
    text: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }

    fn error(&self) -> String {
        self.json()["error"].as_str().unwrap_or_default().to_owned()
    }

    fn settings(&self) -> Vec<(String, SettingValue)> {
        assert_eq!(self.status, StatusCode::OK, "{}", self.text);
        let settings: DeviceSettings = serde_json::from_str(&self.text).unwrap();
        settings
            .settings
            .into_iter()
            .map(|setting| (setting.key, setting.value))
            .collect()
    }
}

struct Home {
    router: Router,
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    /// Every answer and WebSocket message.
    seen: String,
    dir: TempDir,
    config: PathBuf,
    starts: Arc<AtomicUsize>,
    _addr: SocketAddr,
}

async fn home_with(store: Option<Arc<dyn ConfigStore>>) -> Home {
    logs();
    let dir = TempDir::new();
    let config = dir.0.join("config.json");
    fs::write(&config, HOME).unwrap();
    let starts = Arc::new(AtomicUsize::new(0));
    let hub = Hub::start(
        &HubConfig::from_json(HOME).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &registry(&starts),
        HubOptions {
            auth: ApiAuth::Disabled,
            driver_state: StateStorage::Dir(dir.0.join("state")),
            ..HubOptions::default()
        },
    )
    .await
    .unwrap();
    let hub = match store {
        Some(store) => hub.with_config_store(SharedStore(store)),
        None => hub.with_config_store(JsonConfigStore::new(&config)),
    };
    let router = hub.router();
    let listener = bind_loopback("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(hub.serve(listener, std::future::pending()));
    let (ws, _) = connect_async(format!("ws://{addr}/api/v1/ws"))
        .await
        .unwrap();
    let mut home = Home {
        router,
        ws,
        seen: String::new(),
        dir,
        config,
        starts,
        _addr: addr,
    };
    home.snapshot().await;
    home
}

struct SharedStore(Arc<dyn ConfigStore>);

impl ConfigStore for SharedStore {
    fn add_devices(&self, devices: &[DeviceConfig]) -> anyhow::Result<()> {
        self.0.add_devices(devices)
    }

    fn set_device_config(&self, device: &DeviceConfig) -> anyhow::Result<()> {
        self.0.set_device_config(device)
    }
}

impl Home {
    async fn call(&mut self, method: Method, path: &str, body: Option<Value>) -> Answer {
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
        Answer { status, text }
    }

    async fn settings(&mut self, device: &str) -> Answer {
        self.call(
            Method::GET,
            &format!("/api/v1/devices/{device}/settings"),
            None,
        )
        .await
    }

    async fn change(&mut self, device: &str, pin: Option<&str>, changes: Value) -> Answer {
        let mut body = json!({ "changes": changes });
        if let Some(pin) = pin {
            body["pin"] = json!(pin);
        }
        self.call(
            Method::PUT,
            &format!("/api/v1/devices/{device}/settings"),
            Some(body),
        )
        .await
    }

    async fn snapshot(&mut self) -> Snapshot {
        loop {
            let message = timeout(Duration::from_secs(5), self.ws.next())
                .await
                .expect("no message within 5 s")
                .expect("connection closed")
                .unwrap();
            if let Message::Text(text) = message {
                self.seen.push_str(text.as_str());
                if let ServerMessage::Snapshot(snapshot) =
                    serde_json::from_str(text.as_str()).unwrap()
                {
                    return snapshot;
                }
            }
        }
    }

    fn saved(&self) -> Value {
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(&self.config).unwrap()).unwrap();
        saved["devices"][0]["config"].clone()
    }

    /// Nothing that left the Hub, nor its log, nor the devices' kept state
    /// holds a secret or the PIN.
    fn check_nothing_leaked(&self) {
        let logged = String::from_utf8_lossy(&logs().lock().unwrap()).into_owned();
        let mut kept = String::new();
        if let Ok(files) = fs::read_dir(self.dir.0.join("state")) {
            for file in files {
                kept.push_str(&fs::read_to_string(file.unwrap().path()).unwrap_or_default());
            }
        }
        for secret in SECRETS {
            assert!(!self.seen.contains(secret), "{secret} reached a client");
            assert!(!logged.contains(secret), "{secret} was logged");
            assert!(!kept.contains(secret), "{secret} is in a device's state");
        }
        // The PIN as a value of its own: its four digits also turn up inside
        // times, ports and ids (`common::shows_pin`).
        assert!(!shows_pin(&self.seen, PIN), "the PIN reached a client");
        assert!(!shows_pin(&logged, PIN), "the PIN was logged");
        assert!(!shows_pin(&kept, PIN), "the PIN is in a device's state");
    }
}

fn key(value: &str) -> Value {
    json!([{ "key": "key", "to": { "kind": "secret", "value": value } }])
}

const NOT_SET: SettingValue = SettingValue::Secret {
    set: false,
    max_chars: 64,
};
const SET: SettingValue = SettingValue::Secret {
    set: true,
    max_chars: 64,
};

fn shown(extra: bool, key: SettingValue) -> Vec<(String, SettingValue)> {
    vec![
        ("extra".to_owned(), SettingValue::Switch { on: extra }),
        ("key".to_owned(), key),
    ]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_key_is_put_in_replaced_and_taken_out() {
    let mut home = home_with(None).await;
    assert_eq!(
        home.settings("porch").await.settings(),
        shown(false, NOT_SET)
    );
    // A device whose driver lets nothing be set from the screen.
    assert!(home.settings("lamp").await.settings().is_empty());

    // Only behind the settings PIN: none chosen yet, then none sent, then
    // a wrong one.
    let refused = home.change("porch", Some(PIN), key("SECRET-key-one")).await;
    assert_eq!(
        (refused.status, refused.error().as_str()),
        (StatusCode::FORBIDDEN, "pin_not_set")
    );
    let chosen = home
        .call(
            Method::PUT,
            "/api/v1/settings-pin",
            Some(json!({ "new": PIN })),
        )
        .await;
    assert_eq!(chosen.status, StatusCode::NO_CONTENT, "{}", chosen.text);
    let refused = home.change("porch", None, key("SECRET-key-one")).await;
    assert_eq!(refused.error(), "pin_required");
    let refused = home
        .change("porch", Some("1357"), key("SECRET-key-one"))
        .await;
    assert_eq!(refused.error(), "pin_wrong");
    assert_eq!(home.saved(), json!({ "extra": false }), "nothing saved");
    assert_eq!(home.starts.load(Ordering::SeqCst), 1);

    // Put in: checked, saved with what the check learned, the device
    // started again, every screen told.
    let answer = home.change("porch", Some(PIN), key("SECRET-key-one")).await;
    assert_eq!(answer.settings(), shown(false, SET));
    assert_eq!(
        home.saved(),
        json!({ "extra": false, "key": "SECRET-key-one", "checked": true })
    );
    let snapshot = home.snapshot().await;
    assert!(snapshot.devices.iter().any(|device| device.id == "porch"));
    assert_eq!(home.starts.load(Ordering::SeqCst), 2);
    // The rest of the file is as it was, and only its owner can read it.
    let text = fs::read_to_string(&home.config).unwrap();
    assert!(
        text.contains(r#""future_setting": { "kept": true }"#),
        "{text}"
    );
    assert!(text.contains(r#"{ "id": "lamp", "name": "Lamp""#), "{text}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&home.config).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // Replaced, then a switch: the device's new description reaches the
    // screens, with the name the household gave it.
    let renamed = home
        .call(
            Method::PATCH,
            "/api/v1/devices/porch",
            Some(json!({ "name": "Porch light" })),
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.text);
    home.snapshot().await;
    let answer = home.change("porch", Some(PIN), key("SECRET-key-two")).await;
    assert_eq!(answer.settings(), shown(false, SET));
    home.snapshot().await;
    let answer = home
        .change(
            "porch",
            Some(PIN),
            json!([{ "key": "extra", "to": { "kind": "switch", "on": true } }]),
        )
        .await;
    assert_eq!(answer.settings(), shown(true, SET));
    let snapshot = home.snapshot().await;
    let porch = snapshot
        .devices
        .iter()
        .find(|device| device.id == "porch")
        .unwrap();
    assert_eq!(porch.name, "Porch light");
    let parts: Vec<&str> = porch
        .endpoints
        .iter()
        .map(|endpoint| endpoint.id.as_str())
        .collect();
    assert_eq!(parts, ["main", "extra"]);
    assert_eq!(
        home.saved(),
        json!({ "extra": true, "key": "SECRET-key-two", "checked": true })
    );

    // The same again changes nothing and saves nothing.
    let starts = home.starts.load(Ordering::SeqCst);
    let answer = home
        .change(
            "porch",
            Some(PIN),
            json!([{ "key": "extra", "to": { "kind": "switch", "on": true } }]),
        )
        .await;
    assert_eq!(answer.settings(), shown(true, SET));
    assert_eq!(home.starts.load(Ordering::SeqCst), starts);

    // Taken out.
    let answer = home
        .change(
            "porch",
            Some(PIN),
            json!([{ "key": "key", "to": { "kind": "clear" } }]),
        )
        .await;
    assert_eq!(answer.settings(), shown(true, NOT_SET));
    assert_eq!(home.saved(), json!({ "extra": true, "checked": true }));
    assert_eq!(
        home.settings("porch").await.settings(),
        shown(true, NOT_SET)
    );
    home.snapshot().await;

    home.check_nothing_leaked();
}

#[tokio::test]
async fn refusals_change_nothing() {
    let mut home = home_with(None).await;
    let chosen = home
        .call(
            Method::PUT,
            "/api/v1/settings-pin",
            Some(json!({ "new": PIN })),
        )
        .await;
    assert_eq!(chosen.status, StatusCode::NO_CONTENT);
    let before = fs::read_to_string(&home.config).unwrap();
    for (changes, status, code) in [
        (
            key("SECRET-wrong-key"),
            StatusCode::UNPROCESSABLE_ENTITY,
            "not_accepted",
        ),
        (
            key("offline"),
            StatusCode::SERVICE_UNAVAILABLE,
            "not_checked",
        ),
        (key("limit"), StatusCode::TOO_MANY_REQUESTS, "try_later"),
        (
            key("   "),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_setting",
        ),
        (
            json!([{ "key": "extra", "to": { "kind": "clear" } }]),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_setting",
        ),
        (
            json!([{ "key": "host", "to": { "kind": "switch", "on": true } }]),
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown_setting",
        ),
        // Settings its driver cannot run with: never saved.
        (
            json!([{ "key": "broken", "to": { "kind": "switch", "on": true } }]),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_setting",
        ),
        (
            json!([{ "key": "key", "to": { "kind": "nothing" } }]),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
        ),
    ] {
        let answer = home.change("porch", Some(PIN), changes.clone()).await;
        assert_eq!(
            (answer.status, answer.error().as_str()),
            (status, code),
            "{changes}"
        );
        // A code, never what was refused.
        assert_eq!(answer.json(), json!({ "error": code }));
    }
    // A device whose driver lets nothing be set.
    let answer = home
        .change(
            "lamp",
            Some(PIN),
            json!([{ "key": "solar", "to": { "kind": "switch", "on": true } }]),
        )
        .await;
    assert_eq!(answer.error(), "unknown_setting");
    // Not in the home: said before the PIN is asked for.
    let answer = home.change("garage", None, key("SECRET-key-one")).await;
    assert_eq!(
        (answer.status, answer.error().as_str()),
        (StatusCode::NOT_FOUND, "unknown_device")
    );
    assert_eq!(home.settings("garage").await.status, StatusCode::NOT_FOUND);
    // Not JSON.
    let answer = home
        .call(
            Method::PUT,
            "/api/v1/devices/porch/settings",
            Some(json!("SECRET-key-one")),
        )
        .await;
    assert_eq!(answer.error(), "invalid_request");

    assert_eq!(fs::read_to_string(&home.config).unwrap(), before);
    assert_eq!(
        home.settings("porch").await.settings(),
        shown(false, NOT_SET)
    );
    assert_eq!(home.starts.load(Ordering::SeqCst), 1, "never started again");
    home.check_nothing_leaked();
}

/// Saves nothing, ever.
struct BrokenStore;

impl ConfigStore for BrokenStore {
    fn add_devices(&self, _: &[DeviceConfig]) -> anyhow::Result<()> {
        anyhow::bail!("disk full")
    }

    fn set_device_config(&self, _: &DeviceConfig) -> anyhow::Result<()> {
        anyhow::bail!("disk full")
    }
}

#[tokio::test]
async fn a_failed_save_changes_nothing() {
    let mut home = home_with(Some(Arc::new(BrokenStore))).await;
    let chosen = home
        .call(
            Method::PUT,
            "/api/v1/settings-pin",
            Some(json!({ "new": PIN })),
        )
        .await;
    assert_eq!(chosen.status, StatusCode::NO_CONTENT);
    let answer = home
        .change(
            "porch",
            Some(PIN),
            json!([{ "key": "extra", "to": { "kind": "switch", "on": true } }]),
        )
        .await;
    assert_eq!(
        (answer.status, answer.error().as_str()),
        (StatusCode::INTERNAL_SERVER_ERROR, "save_failed")
    );
    assert_eq!(
        home.settings("porch").await.settings(),
        shown(false, NOT_SET)
    );
    assert_eq!(home.starts.load(Ordering::SeqCst), 1);
    let devices: Snapshot =
        serde_json::from_value(home.call(Method::GET, "/api/v1/devices", None).await.json())
            .unwrap();
    let porch = devices
        .devices
        .iter()
        .find(|device| device.id == "porch")
        .unwrap();
    assert_eq!(porch.endpoints.len(), 1, "the old description stays");
}
