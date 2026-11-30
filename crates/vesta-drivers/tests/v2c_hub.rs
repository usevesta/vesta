//! A V2C charger brought into a real Hub from the panel and paused, end to
//! end: found among a fixed list of addresses on loopback (a pretend
//! charger and something that is not a charger), added through the Hub's
//! session API, then paused over the WebSocket like the panel does.
//! Nothing here talks to real hardware or to the home network.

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
    AccountProviders, AccountSession, AccountStep, CapabilityState, ClientMessage, Command,
    CommandRequest, Dashboard, EndpointType, EvChargerCommand, EvChargerStatus, FoundStatus,
    HubConfig, ServerMessage,
};
use vesta_driver_v2c::V2cChargers;
use vesta_driver_v2c::mock::MockCharger;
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

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vesta-v2c-hub-test-{}-{}",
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

/// Everything a client received, to check nothing says how the charger is
/// reached.
#[derive(Default)]
struct Seen(std::sync::Mutex<String>);

impl Seen {
    fn add(&self, text: &str) {
        self.0.lock().unwrap().push_str(text);
    }
}

/// The panel's HTTP calls.
struct Panel {
    router: Router,
    seen: Arc<Seen>,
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
        self.seen.add(&text);
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn session(&self, method: Method, path: &str, body: Option<Value>) -> AccountSession {
        let (status, body) = self.call(method, path, body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_value(body).unwrap()
    }
}

async fn recv(ws: &mut Ws, seen: &Seen) -> ServerMessage {
    loop {
        let message = timeout(Duration::from_secs(10), ws.next())
            .await
            .expect("no message within 10 s")
            .expect("connection closed")
            .unwrap();
        if let Message::Text(text) = message {
            seen.add(text.as_str());
            return serde_json::from_str(text.as_str()).unwrap();
        }
    }
}

async fn until(ws: &mut Ws, seen: &Seen, wanted: impl Fn(&ServerMessage) -> bool) -> ServerMessage {
    loop {
        let message = recv(ws, seen).await;
        if wanted(&message) {
            return message;
        }
    }
}

fn status_is(message: &ServerMessage, wanted: EvChargerStatus) -> bool {
    matches!(message, ServerMessage::State(change)
        if matches!(&change.state, CapabilityState::EvCharger(state) if state.status == wanted))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_v2c_charger_is_found_added_and_paused() {
    let charger = MockCharger::start(MockCharger::sample()).await;
    let router = MockCharger::not_a_charger(200, "<html>Router</html>").await;
    let dir = TempDir::new();
    let path = dir.0.join("config.json");
    fs::write(&path, HOME).unwrap();
    // Exactly these two addresses: never the home network.
    let v2c = V2cChargers::only([charger.addr(), router.addr()])
        .with_waits(Duration::from_millis(500), Duration::from_secs(2));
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
    .with_accounts(vec![Arc::new(v2c)]);
    let seen = Arc::new(Seen::default());
    let panel = Panel {
        router: hub.router(),
        seen: Arc::clone(&seen),
    };
    let listener = bind_loopback(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(hub.serve(listener, std::future::pending()));
    let (mut ws, _) = connect_async(format!("ws://{addr}/api/v1/ws"))
        .await
        .unwrap();
    let ServerMessage::Snapshot(first) = recv(&mut ws, &seen).await else {
        panic!("expected a snapshot first");
    };
    assert!(first.devices.is_empty());

    // Offered, with its own words.
    let (_, offered) = panel.call(Method::GET, "/api/v1/accounts", None).await;
    let offered: AccountProviders = serde_json::from_value(offered).unwrap();
    assert_eq!(offered.providers.len(), 1);
    assert_eq!(offered.providers[0].id, "v2c_chargers");
    assert_eq!(offered.providers[0].name, "V2C");

    // Looking, then the list: the charger, not the other thing.
    let session = panel
        .session(Method::POST, "/api/v1/accounts/v2c_chargers/sessions", None)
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
        [("Car charger", EndpointType::EvCharger, FoundStatus::Ready)]
    );

    // Chosen: the key is asked for, and left out.
    let asked = panel
        .session(
            Method::POST,
            &format!("/api/v1/account-sessions/{id}/add"),
            Some(json!({ "things": [found[0].id] })),
        )
        .await;
    assert!(
        matches!(&asked.step, AccountStep::Ask { input, .. } if input.skip.is_some()),
        "{:?}",
        asked.step
    );
    let done = panel
        .session(
            Method::POST,
            &format!("/api/v1/account-sessions/{id}/skip"),
            None,
        )
        .await;
    assert_eq!(done.step, AccountStep::Done { added: 1 });
    let ServerMessage::Snapshot(snapshot) =
        until(&mut ws, &seen, |m| matches!(m, ServerMessage::Snapshot(_))).await
    else {
        unreachable!();
    };
    assert_eq!(snapshot.devices.len(), 1);
    let device = &snapshot.devices[0];
    assert_eq!(device.id, "car_charger");
    assert_eq!(device.name, "Car charger");
    let endpoints: Vec<(&str, EndpointType)> = device
        .endpoints
        .iter()
        .map(|endpoint| (endpoint.id.as_str(), endpoint.endpoint_type))
        .collect();
    assert_eq!(
        endpoints,
        [
            ("charger", EndpointType::EvCharger),
            ("grid", EndpointType::Meter),
            ("house", EndpointType::Meter),
        ]
    );
    let features = &device.endpoints[0]
        .capabilities
        .ev_charger
        .as_ref()
        .unwrap()
        .features;
    assert!(features.pause);
    // No key: the hours are switched on and off, not edited.
    assert!(features.charging_schedule.is_none());

    // It answers, and it is charging.
    until(&mut ws, &seen, |m| {
        matches!(m, ServerMessage::Availability(change) if change.device_id == "car_charger" && change.online)
    })
    .await;
    until(&mut ws, &seen, |m| status_is(m, EvChargerStatus::Charging)).await;

    // Paused from the panel: confirmed, the charger got exactly that write,
    // and the screen shows it paused. (The driver publishes the new state
    // before it confirms; the Hub may still hand the panel the confirmation
    // a moment before the state, so the order is not checked here.)
    let command = ClientMessage::Command(CommandRequest {
        request_id: "c-1".to_owned(),
        target: "car_charger/charger".parse().unwrap(),
        command: Command::EvCharger(EvChargerCommand::Pause),
        confirmed: false,
    });
    ws.send(Message::text(serde_json::to_string(&command).unwrap()))
        .await
        .unwrap();
    let mut paused = false;
    loop {
        let message = recv(&mut ws, &seen).await;
        paused |= status_is(&message, EvChargerStatus::Paused);
        if let ServerMessage::CommandResult(result) = message {
            assert!(result.ok, "{result:?}");
            break;
        }
    }
    if !paused {
        until(&mut ws, &seen, |m| status_is(m, EvChargerStatus::Paused)).await;
    }
    assert_eq!(charger.writes(), ["/write/Paused=1"]);
    assert_eq!(charger.get("Paused"), json!(1));
    // The other thing was asked once, for readings, and nothing else.
    assert_eq!(router.requests(), ["GET /RealTimeData"]);

    // Saved for the next start: an ordinary entry.
    let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let entry = &saved["devices"][0];
    assert_eq!(entry["driver"], "v2c");
    assert_eq!(entry["id"], "car_charger");
    assert_eq!(
        entry["config"],
        json!({ "host": charger.host(), "charger_id": "ABC123" })
    );

    // Nothing a client received says how the charger is reached.
    for hidden in [
        charger.host(),
        "ABC123".to_owned(),
        "192.0.2.10".to_owned(),
        "example-wifi".to_owned(),
        "\"driver\"".to_owned(),
        "\"config\"".to_owned(),
        "v2c\"".to_owned(),
    ] {
        assert!(
            !seen.0.lock().unwrap().contains(&hidden),
            "{hidden} reached a client"
        );
    }

    // Taken out again: nothing is asked of the charger any more.
    let (status, _) = panel
        .call(Method::DELETE, "/api/v1/devices/car_charger", None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    sleep(Duration::from_millis(500)).await;
    let reads = charger.reads();
    sleep(Duration::from_millis(3_500)).await;
    assert_eq!(charger.reads(), reads, "the charger is still read");
}
