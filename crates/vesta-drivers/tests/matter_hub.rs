//! A light "already in another app" brought into a real Hub with the number
//! that app shows, end to end, through the Hub's session API, then switched
//! over the WebSocket like the panel does. The light is the Matter driver's
//! virtual one, on loopback; it is checked against the CHIP SDK's test root
//! (its credentials are test ones), and found at its known address: nothing
//! here talks to the home network or any service.

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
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
    AccountFailure, AccountSession, AccountStep, CapabilityState, ClientMessage, Command,
    CommandRequest, Dashboard, EndpointType, FoundStatus, HubConfig, OnOffCommand, ServerMessage,
};
use vesta_driver_matter::discover::Fixed;
use vesta_driver_matter::testing::light::VirtualLight;
use vesta_driver_matter::testing::light_code;
use vesta_driver_matter::{ControllerOptions, MatterController, SharedDevices, Unsealed};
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

fn temp_home() -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("vesta-matter-hub-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Panel {
    router: Router,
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
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn session(&self, method: Method, path: &str, body: Option<Value>) -> AccountSession {
        let (status, body) = self.call(method, path, body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_value(body).unwrap()
    }

    /// Asks again while the step is "working".
    async fn settle(&self, id: &str, mut step: AccountStep) -> AccountStep {
        for _ in 0..600 {
            if !matches!(step, AccountStep::Working { .. }) {
                return step;
            }
            sleep(Duration::from_millis(50)).await;
            step = self
                .session(Method::GET, &format!("/api/v1/account-sessions/{id}"), None)
                .await
                .step;
        }
        panic!("still working after 30 s");
    }
}

async fn until(ws: &mut Ws, wanted: impl Fn(&ServerMessage) -> bool) -> ServerMessage {
    loop {
        let message = timeout(Duration::from_secs(20), ws.next())
            .await
            .expect("no message within 20 s")
            .expect("connection closed")
            .unwrap();
        if let Message::Text(text) = message {
            let message: ServerMessage = serde_json::from_str(text.as_str()).unwrap();
            if wanted(&message) {
                return message;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_light_shared_from_another_app_is_added_with_its_number_and_switched() {
    let light = VirtualLight::start();
    let home = temp_home();
    let path = home.join("config.json");
    std::fs::write(&path, HOME).unwrap();
    let controller =
        MatterController::start(&home, Arc::new(Unsealed), ControllerOptions::loopback()).unwrap();
    let mut registry = Registry::builtin();
    registry.register_matter(Arc::clone(&controller));
    let provider = SharedDevices::for_test_devices(
        Arc::clone(&controller),
        Arc::new(Fixed {
            commissionable: vec![light.address],
        }),
    );
    let hub = Hub::start(
        &HubConfig::from_json(HOME).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &registry,
        HubOptions {
            auth: ApiAuth::Disabled,
            ..HubOptions::default()
        },
    )
    .await
    .unwrap()
    .with_config_store(JsonConfigStore::new(&path))
    .with_accounts(vec![Arc::new(provider)]);
    let panel = Panel {
        router: hub.router(),
    };
    let listener = bind_loopback(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(hub.serve(listener, std::future::pending()));
    let (mut ws, _) = connect_async(format!("ws://{addr}/api/v1/ws"))
        .await
        .unwrap();

    // The number is asked for, in the panel's words.
    let session = panel
        .session(
            Method::POST,
            "/api/v1/accounts/shared_device/sessions",
            None,
        )
        .await;
    let id = session.id.clone();
    let AccountStep::Ask { title, input, .. } = &session.step else {
        panic!("{:?}", session.step);
    };
    assert_eq!(title.en, "Add something from another app");
    assert_eq!(input.label.es, "El número de 11 cifras");
    let words = serde_json::to_string(&session).unwrap();
    assert!(!words.contains("Matter"), "{words}");

    // A typo is caught by the check digit, before anything is sent.
    let typo = panel
        .session(
            Method::POST,
            &format!("/api/v1/account-sessions/{id}/answer"),
            Some(json!({ "value": "1234-567-8901" })),
        )
        .await;
    assert!(
        matches!(
            typo.step,
            AccountStep::Ask {
                error: Some(AccountFailure::WrongAnswer),
                ..
            }
        ),
        "{:?}",
        typo.step
    );
    assert_eq!(light.fabrics(), 0);

    // The light's own number: found, checked, added, listed.
    let code = light_code();
    assert_eq!(code.len(), 11);
    let answered = panel
        .session(
            Method::POST,
            &format!("/api/v1/account-sessions/{id}/answer"),
            Some(json!({ "value": code })),
        )
        .await;
    let AccountStep::Review { found } = panel.settle(&id, answered.step).await else {
        panic!("expected the light to be listed");
    };
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, EndpointType::Light);
    assert_eq!(found[0].status, FoundStatus::Ready);
    assert_eq!(light.fabrics(), 1);

    // Added to the home.
    let done = panel
        .session(
            Method::POST,
            &format!("/api/v1/account-sessions/{id}/add"),
            Some(json!({ "things": [found[0].id] })),
        )
        .await;
    assert_eq!(done.step, AccountStep::Done { added: 1 });
    let ServerMessage::Snapshot(snapshot) = until(
        &mut ws,
        |m| matches!(m, ServerMessage::Snapshot(s) if !s.devices.is_empty()),
    )
    .await
    else {
        unreachable!();
    };
    let device = &snapshot.devices[0];
    assert_eq!(device.endpoints.len(), 1);
    assert_eq!(device.endpoints[0].endpoint_type, EndpointType::Light);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("\"verified\":true") || saved.contains("\"verified\": true"));
    let device_id = device.id.clone();

    // Switched from the panel, confirmed by the light's own report.
    until(&mut ws, |m| {
        matches!(m, ServerMessage::Availability(change) if change.device_id == device_id && change.online)
    })
    .await;
    let command = ClientMessage::Command(CommandRequest {
        request_id: "c-1".to_owned(),
        target: format!("{device_id}/main").parse().unwrap(),
        command: Command::OnOff(OnOffCommand::On),
        confirmed: false,
    });
    ws.send(Message::text(serde_json::to_string(&command).unwrap()))
        .await
        .unwrap();
    until(&mut ws, |m| {
        matches!(m, ServerMessage::State(change)
            if matches!(&change.state, CapabilityState::OnOff(on) if on.on))
    })
    .await;

    controller.stop();
    drop(light);
    let _ = std::fs::remove_dir_all(home);
}
