//! The API as paired phones reach it: on the streams their link hands to
//! the Hub (here [`MemoryLink::open_stream`], in-memory), with every route
//! and every command checked against the phone's role **now**.
//!
//! The Hub here uses sessions, like a real home: a phone needs no cookie,
//! and the loopback listener still does.

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::time::Duration;

use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use futures_util::{SinkExt, StreamExt};
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tower::ServiceExt;
use vesta_core::{
    AwayState, CONFIRMED_BY_HEADER, Dashboard, HubConfig, Phone, PhoneLink, PhoneRole, Timestamp,
};
use vesta_hub::{Hub, HubOptions, MemoryLink, MemoryPinStore, Registry};

const HOME: &str = r#"{
  "schema_version": 1,
  "home_name": "Test Home",
  "devices": [
    { "id": "living_room_light", "name": "Living Room Light", "room": "living_room",
      "driver": "sim", "config": { "model": "light", "latency_ms": 10 } },
    { "id": "garage", "name": "Garage", "driver": "sim",
      "config": { "model": "garage_door", "latency_ms": 10 } },
    { "id": "front_door", "name": "Front Door", "driver": "sim",
      "config": { "model": "door_strike", "latency_ms": 10 } }
  ]
}"#;

const DASHBOARD: &str = r#"{
  "schema_version": 1,
  "theme": { "preset": "default", "auto_dark_mode": true, "touch_scale": "large" },
  "kiosk": { "screensaver_timeout_sec": 120, "wake_on": [] },
  "pages": [{ "id": "home", "title": "Home", "grid_columns": 4, "widgets": [] }]
}"#;

const LIGHT: &str = "living_room_light/main";
const GARAGE: &str = "garage/main";
const DOOR: &str = "front_door/main";

const ADMIN: &str = "phone-admin";
const MEMBER: &str = "phone-member";
const GUEST: &str = "phone-guest";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn phone(id: &str, role: PhoneRole, expires_at: Option<Timestamp>) -> Phone {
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

fn in_secs(secs: u64) -> Timestamp {
    Timestamp::now()
        .checked_add(Duration::from_secs(secs))
        .unwrap()
}

/// A home with one phone of each role (the guest stays for an hour), served
/// with sessions on (the default).
async fn home() -> (Hub, MemoryLink) {
    home_with(vec![
        phone(ADMIN, PhoneRole::Admin, None),
        phone(MEMBER, PhoneRole::Member, None),
        phone(GUEST, PhoneRole::Guest, Some(in_secs(3600))),
    ])
    .await
}

async fn home_with(phones: Vec<Phone>) -> (Hub, MemoryLink) {
    start_home(phones, None).await
}

/// [`home`], with the household's choice about away from home kept in
/// `away_file`.
async fn home_with_away_file(away_file: std::path::PathBuf) -> (Hub, MemoryLink) {
    start_home(
        vec![
            phone(ADMIN, PhoneRole::Admin, None),
            phone(MEMBER, PhoneRole::Member, None),
            phone(GUEST, PhoneRole::Guest, Some(in_secs(3600))),
        ],
        Some(away_file),
    )
    .await
}

async fn start_home(
    phones: Vec<Phone>,
    away_file: Option<std::path::PathBuf>,
) -> (Hub, MemoryLink) {
    let link = MemoryLink::with_phones(phones);
    let options = HubOptions {
        phone_link: Some(std::sync::Arc::new(link.clone())),
        away_file,
        // The panel's origin, for `panel_sets_pin` (no socket here).
        allowed_origins: vec![PANEL_ORIGIN.to_owned()],
        ..HubOptions::default()
    };
    let hub = Hub::start(
        &HubConfig::from_json(HOME).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &Registry::builtin(),
        options,
    )
    .await
    .unwrap();
    (hub, link)
}

/// One HTTP connection from a phone, through its link.
async fn http(link: &MemoryLink, id: &str) -> SendRequest<Body> {
    let io = link.open_stream(id).expect("the link refused the stream");
    http_on(io).await
}

/// The same from away (the home's endpoint for away).
async fn http_from_away(link: &MemoryLink, id: &str) -> SendRequest<Body> {
    let io = link
        .open_stream_from_away(id)
        .expect("the link refused the stream from away");
    http_on(io).await
}

async fn http_on(io: DuplexStream) -> SendRequest<Body> {
    let (sender, connection) = http1::handshake(TokioIo::new(io)).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    sender
}

struct Reply {
    status: StatusCode,
    json: Value,
}

impl Reply {
    fn error(&self) -> Option<&str> {
        self.json.get("error").and_then(Value::as_str)
    }

    fn refused(&self) -> bool {
        self.status == StatusCode::FORBIDDEN && self.error() == Some("not_allowed")
    }
}

/// One request on `sender`; `Err` when the stream is gone.
async fn try_call(
    sender: &mut SendRequest<Body>,
    method: &Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Reply, String> {
    timeout(Duration::from_secs(5), sender.ready())
        .await
        .map_err(|_| "not ready in 5 s".to_owned())?
        .map_err(|error| error.to_string())?;
    // Headers a loopback listener would refuse: on a phone's stream they
    // do not matter, the link authenticated the connection.
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, "phone.invalid")
        .header(ORIGIN, "https://somewhere.invalid");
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
    .map_err(|_| "no answer in 5 s".to_owned())?
    .map_err(|error| error.to_string())?;
    let status = response.status();
    let bytes = axum::body::to_bytes(Body::new(response.into_body()), 1 << 20)
        .await
        .map_err(|error| error.to_string())?;
    Ok(Reply {
        status,
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    })
}

async fn call(sender: &mut SendRequest<Body>, method: Method, path: &str) -> Reply {
    try_call(sender, &method, path, None).await.unwrap()
}

/// A WebSocket from a phone, through its link, with the snapshot read and
/// every device online.
struct Socket {
    ws: WebSocketStream<DuplexStream>,
    /// `phones_changed` and `pairing_alert` messages seen so far.
    phone_news: Vec<Value>,
    next_id: u32,
}

impl Socket {
    async fn open(link: &MemoryLink, id: &str) -> Self {
        let io = link.open_stream(id).expect("the link refused the stream");
        Self::open_on(io).await
    }

    /// The same from away (the home's endpoint for away).
    async fn open_from_away(link: &MemoryLink, id: &str) -> Self {
        let io = link
            .open_stream_from_away(id)
            .expect("the link refused the stream from away");
        Self::open_on(io).await
    }

    async fn open_on(io: DuplexStream) -> Self {
        let (ws, response) = tokio_tungstenite::client_async("ws://phone.invalid/api/v1/ws", io)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        let mut socket = Self {
            ws,
            phone_news: Vec::new(),
            next_id: 0,
        };
        let snapshot = socket.next().await.unwrap();
        assert_eq!(snapshot["type"], "snapshot");
        let mut offline: BTreeSet<String> = snapshot["devices"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|device| device["online"] == false)
            .map(|device| device["id"].as_str().unwrap().to_owned())
            .collect();
        while !offline.is_empty() {
            let message = socket.next().await.unwrap();
            if message["type"] == "availability" && message["online"] == true {
                offline.remove(message["device_id"].as_str().unwrap());
            }
        }
        socket
    }

    /// The next message; `None` once the socket is closed. Phone news is
    /// also kept in `phone_news`.
    async fn next(&mut self) -> Option<Value> {
        loop {
            let frame = timeout(Duration::from_secs(5), self.ws.next())
                .await
                .expect("nothing within 5 s");
            match frame {
                Some(Ok(Message::Text(text))) => {
                    let value: Value = serde_json::from_str(&text).unwrap();
                    if value["type"] == "phones_changed" || value["type"] == "pairing_alert" {
                        self.phone_news.push(value.clone());
                    }
                    return Some(value);
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(frame))) => {
                    if let Some(frame) = frame {
                        assert_eq!(frame.code, CloseCode::Policy, "{frame:?}");
                    }
                    return None;
                }
                Some(Ok(other)) => panic!("unexpected frame {other:?}"),
                Some(Err(_)) | None => return None,
            }
        }
    }

    /// Sends a command and returns its `command_result`.
    async fn command(&mut self, target: &str, command: Value, confirmed: bool) -> Value {
        self.next_id += 1;
        let request_id = format!("c-{}", self.next_id);
        let message = json!({
            "type": "command",
            "request_id": request_id,
            "target": target,
            "command": command,
            "confirmed": confirmed,
        });
        self.ws
            .send(Message::text(message.to_string()))
            .await
            .unwrap();
        loop {
            let message = self.next().await.expect("closed before the result");
            if message["type"] == "command_result" && message["request_id"] == request_id {
                return message;
            }
        }
    }

    /// Whether the Hub closes this socket within `within`, reading (and
    /// keeping) whatever comes before.
    async fn closes_within(&mut self, within: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let Ok(frame) = tokio::time::timeout_at(deadline, self.ws.next()).await else {
                return false;
            };
            match frame {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return true,
                Some(Ok(_)) => {}
            }
        }
    }

    /// Phone news that arrives within `within`.
    async fn news_within(&mut self, within: Duration) -> Vec<Value> {
        let before = self.phone_news.len();
        let deadline = tokio::time::Instant::now() + within;
        while let Ok(Some(Ok(frame))) = tokio::time::timeout_at(deadline, self.ws.next()).await {
            if let Message::Text(text) = frame {
                let value: Value = serde_json::from_str(&text).unwrap();
                if value["type"] == "phones_changed" || value["type"] == "pairing_alert" {
                    self.phone_news.push(value);
                }
            }
        }
        self.phone_news[before..].to_vec()
    }
}

fn on() -> Value {
    json!({ "capability": "on_off", "action": "on" })
}

fn open_cover() -> Value {
    json!({ "capability": "cover", "action": "open" })
}

fn fire() -> Value {
    json!({ "capability": "trigger", "action": "fire" })
}

fn ok(result: &Value) -> bool {
    result["ok"] == true
}

fn rejected(result: &Value, reason: &str) -> bool {
    result["ok"] == false
        && result["error"]["code"] == "rejected"
        && result["error"]["reason"] == reason
}

/// The routes that change how the home is set up, with bodies that would
/// change nothing even for an admin.
fn settings_routes() -> Vec<(Method, &'static str, Option<Value>)> {
    vec![
        (Method::PUT, "/api/v1/dashboard", Some(json!({}))),
        (Method::GET, "/api/v1/phones", None),
        (
            Method::PATCH,
            "/api/v1/phones/nobody",
            Some(json!({ "name": "x" })),
        ),
        (Method::DELETE, "/api/v1/phones/nobody", None),
        (Method::GET, "/api/v1/pairing", None),
        (
            Method::POST,
            "/api/v1/pairing",
            Some(json!({ "role": "guest" })),
        ),
        (Method::DELETE, "/api/v1/pairing", None),
        (
            Method::PUT,
            "/api/v1/settings-pin",
            Some(json!({ "new": "x" })),
        ),
        (Method::GET, "/api/v1/accounts", None),
        (Method::POST, "/api/v1/accounts/nothing/sessions", None),
        (Method::GET, "/api/v1/account-sessions/nothing", None),
        (
            Method::POST,
            "/api/v1/account-sessions/nothing/answer",
            Some(json!({})),
        ),
        (
            Method::POST,
            "/api/v1/account-sessions/nothing/add",
            Some(json!({})),
        ),
        (Method::DELETE, "/api/v1/account-sessions/nothing", None),
        (
            Method::PATCH,
            "/api/v1/devices/nothing",
            Some(json!({ "name": "x" })),
        ),
        (Method::DELETE, "/api/v1/devices/nothing", None),
        (Method::PATCH, "/api/v1/home", Some(json!({}))),
    ]
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

#[tokio::test]
async fn every_role_reads_the_home_and_only_admins_change_settings() {
    let (hub, link) = home().await;
    for (id, admin) in [(ADMIN, true), (MEMBER, false), (GUEST, false)] {
        let mut phone = http(&link, id).await;

        // Everyone of the home sees it, without a cookie.
        let health = call(&mut phone, Method::GET, "/api/v1/health").await;
        assert_eq!(health.status, StatusCode::OK, "{id}");
        let devices = call(&mut phone, Method::GET, "/api/v1/devices").await;
        assert_eq!(devices.status, StatusCode::OK, "{id}");
        let ids: Vec<&str> = devices.json["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|device| device["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"living_room_light"), "{id}: {ids:?}");
        let dashboard = call(&mut phone, Method::GET, "/api/v1/dashboard").await;
        assert_eq!(dashboard.status, StatusCode::OK, "{id}");
        assert_eq!(dashboard.json["pages"][0]["id"], "home", "{id}");
        // So does its name, and whether it is set up.
        let home = call(&mut phone, Method::GET, "/api/v1/home").await;
        assert_eq!(home.status, StatusCode::OK, "{id}");
        assert_eq!(
            home.json,
            json!({ "name": "Test Home", "set_up": true }),
            "{id}"
        );

        // Settings are for admins. For an admin each call reaches its
        // handler (which may still say no for its own reasons).
        for (method, path, body) in settings_routes() {
            let reply = try_call(&mut phone, &method, path, body.as_ref())
                .await
                .unwrap();
            if admin {
                assert!(
                    !reply.refused() && reply.status != StatusCode::UNAUTHORIZED,
                    "{id} {method} {path}: {} {}",
                    reply.status,
                    reply.json
                );
            } else {
                assert!(
                    reply.refused(),
                    "{id} {method} {path}: {} {}",
                    reply.status,
                    reply.json
                );
            }
        }

        // What only exists for the panel on this device is not there.
        for path in [
            "/api/v1/session?code=AAAAAAAAAAAAAAAAAAAAAA",
            "/",
            "/index.html",
        ] {
            let reply = call(&mut phone, Method::GET, path).await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{id} {path}");
        }
    }

    // The loopback listener still wants a session: nothing above came
    // through a cookie.
    let loopback = hub
        .router()
        .oneshot(
            Request::get("/api/v1/devices")
                .header(HOST, "127.0.0.1:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(loopback.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn only_admins_rename_or_remove_things() {
    let (_hub, link) = home().await;
    let rename = json!({ "name": "Mine now", "room": { "kind": "new", "name": "My room" } });
    for id in [MEMBER, GUEST] {
        let mut phone = http(&link, id).await;
        let renamed = try_call(
            &mut phone,
            &Method::PATCH,
            "/api/v1/devices/living_room_light",
            Some(&rename),
        )
        .await
        .unwrap();
        assert!(
            renamed.refused(),
            "{id}: {} {}",
            renamed.status,
            renamed.json
        );
        let removed = call(&mut phone, Method::DELETE, "/api/v1/devices/garage").await;
        assert!(
            removed.refused(),
            "{id}: {} {}",
            removed.status,
            removed.json
        );

        // Nothing changed, and they still see the room names.
        let devices = call(&mut phone, Method::GET, "/api/v1/devices").await;
        let light = &devices.json["devices"][0];
        assert_eq!(light["name"], "Living Room Light", "{id}");
        assert_eq!(devices.json["devices"].as_array().unwrap().len(), 3, "{id}");
        assert_eq!(
            devices.json["rooms"],
            json!([{ "id": "living_room", "name": "Living room" }]),
            "{id}"
        );
    }

    // An admin's phone may, like the panel.
    let mut admin = http(&link, ADMIN).await;
    let renamed = try_call(
        &mut admin,
        &Method::PATCH,
        "/api/v1/devices/living_room_light",
        Some(&rename),
    )
    .await
    .unwrap();
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.json);
    assert_eq!(renamed.json["name"], "Mine now");
    let removed = call(&mut admin, Method::DELETE, "/api/v1/devices/garage").await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_stream_for_no_phone_of_this_home_is_refused() {
    let (_hub, link) = home().await;
    assert!(link.open_stream("stranger").is_none());
}

#[tokio::test]
async fn a_phone_cannot_borrow_the_panels_session() {
    let (hub, link) = home().await;
    // The panel signs in on the loopback listener...
    let code = hub.login_codes().unwrap().issue().unwrap();
    let signed_in = hub
        .router()
        .oneshot(
            Request::get(code.login_path())
                .header(HOST, "127.0.0.1:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(signed_in.status(), StatusCode::SEE_OTHER);
    let cookie = signed_in.headers()[SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // ...and a guest sending that cookie through its link is still a guest:
    // on a phone's stream the link says who is calling, nothing else.
    let mut phone = http(&link, GUEST).await;
    timeout(Duration::from_secs(5), phone.ready())
        .await
        .unwrap()
        .unwrap();
    let request = Request::get("/api/v1/phones")
        .header(HOST, "127.0.0.1:8080")
        .header(COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let response = phone.send_request(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tokio::test]
async fn everyone_switches_a_light_and_only_guests_cannot_open_doors() {
    let (_hub, link) = home().await;
    for id in [ADMIN, MEMBER, GUEST] {
        let mut socket = Socket::open(&link, id).await;
        let result = socket.command(LIGHT, on(), false).await;
        assert!(ok(&result), "{id}: {result}");
    }

    for id in [ADMIN, MEMBER] {
        let mut socket = Socket::open(&link, id).await;
        // Sensitive commands still need the person's confirmation...
        let result = socket.command(GARAGE, open_cover(), false).await;
        assert!(rejected(&result, "confirmation_required"), "{id}: {result}");
        // ...and with it they go through.
        let result = socket.command(GARAGE, open_cover(), true).await;
        assert!(ok(&result), "{id}: {result}");
        let result = socket.command(DOOR, fire(), true).await;
        assert!(ok(&result), "{id}: {result}");
    }

    // A guest never opens a door, a gate or the garage, confirmed or not.
    let mut guest = Socket::open(&link, GUEST).await;
    for confirmed in [false, true] {
        let result = guest.command(GARAGE, open_cover(), confirmed).await;
        assert!(rejected(&result, "not_allowed"), "{result}");
        let result = guest.command(DOOR, fire(), confirmed).await;
        assert!(rejected(&result, "not_allowed"), "{result}");
    }
    // Closing the garage is not sensitive.
    let close = json!({ "capability": "cover", "action": "close" });
    assert!(ok(&guest.command(GARAGE, close, false).await));
}

/// One command over HTTP, as the phone app's own code sends it after the
/// phone's prompt; `prompt` is the confirmation header's value, if any.
async fn post_command(sender: &mut SendRequest<Body>, body: &Value, prompt: Option<&str>) -> Reply {
    timeout(Duration::from_secs(5), sender.ready())
        .await
        .unwrap()
        .unwrap();
    let mut request = Request::post("/api/v1/commands")
        .header(HOST, "phone.invalid")
        .header(CONTENT_TYPE, "application/json");
    if let Some(prompt) = prompt {
        request = request.header(CONFIRMED_BY_HEADER, prompt);
    }
    let response = sender
        .send_request(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(Body::new(response.into_body()), 1 << 20)
        .await
        .unwrap();
    Reply {
        status,
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

/// The phone app's own code sends a sensitive command once the phone's
/// prompt said it is the person: through the phone's link the header
/// confirms it, with or without `"confirmed": true`. An unknown value
/// confirms nothing, a guest still never opens a door, and the panel on
/// this device saying the same counts for nothing.
#[tokio::test]
async fn the_phones_own_prompt_confirms_a_sensitive_command() {
    let (hub, link) = home().await;
    // Every device online first (the socket waits for it).
    let _socket = Socket::open(&link, MEMBER).await;
    let open = json!({
        "request_id": "c-1",
        "target": GARAGE,
        "command": open_cover(),
        "confirmed": false,
    });

    let mut member = http(&link, MEMBER).await;
    for prompt in ["biometrics", "biometrics-or-code"] {
        let reply = post_command(&mut member, &open, Some(prompt)).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(ok(&reply.json), "{prompt}: {}", reply.json);
        assert_eq!(reply.json["request_id"], "c-1");
    }
    for prompt in [None, Some("yes")] {
        let reply = post_command(&mut member, &open, prompt).await;
        assert!(
            rejected(&reply.json, "confirmation_required"),
            "{prompt:?}: {}",
            reply.json
        );
    }
    // The WebSocket's request ids: never empty, at most 64 characters.
    for request_id in [String::new(), "c".repeat(65)] {
        let mut bad = open.clone();
        bad["request_id"] = json!(request_id);
        let reply = post_command(&mut member, &bad, Some("biometrics")).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    // Everyday commands need nothing, as on the WebSocket.
    let light = json!({ "request_id": "c-2", "target": LIGHT, "command": on() });
    assert!(ok(&post_command(&mut member, &light, None).await.json));

    let mut guest = http(&link, GUEST).await;
    let reply = post_command(&mut guest, &open, Some("biometrics")).await;
    assert!(rejected(&reply.json, "not_allowed"), "{}", reply.json);

    // The panel on this device, signed in: the header is not its to give.
    let code = hub.login_codes().unwrap().issue().unwrap();
    let signed_in = hub
        .router()
        .oneshot(
            Request::get(code.login_path())
                .header(HOST, "127.0.0.1:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let cookie = signed_in.headers()[SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let response = hub
        .router()
        .oneshot(
            Request::post("/api/v1/commands")
                .header(HOST, "127.0.0.1:8080")
                .header(COOKIE, cookie)
                .header(CONTENT_TYPE, "application/json")
                .header(CONFIRMED_BY_HEADER, "biometrics")
                .body(Body::from(open.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let result: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(rejected(&result, "confirmation_required"), "{result}");
}

/// Chooses the settings PIN at the panel (it is changed only there); the
/// home starts without one in these tests.
async fn choose_pin(hub: Hub, _link: &MemoryLink) -> Hub {
    let hub = hub.with_pin_store(MemoryPinStore::cleared());
    assert_eq!(
        panel_sets_pin(&hub, &json!({ "new": "73519264" })).await,
        StatusCode::NO_CONTENT
    );
    hub
}

/// The panel, signed in on the loopback listener, sends `body` to
/// `PUT /api/v1/settings-pin`.
async fn panel_sets_pin(hub: &Hub, body: &Value) -> StatusCode {
    let code = hub.login_codes().unwrap().issue().unwrap();
    let signed_in = hub
        .router()
        .oneshot(
            Request::get(code.login_path())
                .header(HOST, "127.0.0.1:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(signed_in.status(), StatusCode::SEE_OTHER);
    let cookie = signed_in.headers()[SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let response = hub
        .router()
        .oneshot(
            Request::put("/api/v1/settings-pin")
                .header(HOST, "127.0.0.1:8080")
                .header(ORIGIN, PANEL_ORIGIN)
                .header(COOKIE, cookie)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    response.status()
}

/// Where the panel's page comes from in these tests.
const PANEL_ORIGIN: &str = "http://127.0.0.1:8080";

/// From away, a door, gate or garage opens only with the phone's own
/// prompt: a "yes" on a screen is not enough there (`phone_prompt_required`),
/// at home it still is. With "Open doors only at home" on, nothing sensitive
/// is done from away (`at_home_only`), and at home all is as before.
#[tokio::test]
async fn from_away_doors_take_the_phones_own_prompt_or_stay_shut() {
    let (hub, link) = home().await;
    link.offer_away(true);
    let hub = choose_pin(hub, &link).await;
    let mut away = Socket::open_from_away(&link, MEMBER).await;
    let mut at_home = Socket::open(&link, MEMBER).await;

    let result = away.command(GARAGE, open_cover(), true).await;
    assert!(rejected(&result, "phone_prompt_required"), "{result}");
    let result = away.command(DOOR, fire(), true).await;
    assert!(rejected(&result, "phone_prompt_required"), "{result}");
    // Everyday commands from away are as at home.
    assert!(ok(&away.command(LIGHT, on(), false).await));
    assert!(ok(&at_home.command(GARAGE, open_cover(), true).await));

    let open = json!({ "request_id": "c-1", "target": GARAGE, "command": open_cover() });
    let mut phone = http_from_away(&link, MEMBER).await;
    let reply = post_command(&mut phone, &open, Some("biometrics")).await;
    assert!(ok(&reply.json), "{}", reply.json);
    // Biometrics only (the owner's decision 7): the phone's code does not
    // count from away.
    let by_code = json!({ "request_id": "c-0", "target": GARAGE, "command": open_cover() });
    let reply = post_command(&mut phone, &by_code, Some("biometrics-or-code")).await;
    assert!(
        rejected(&reply.json, "phone_prompt_required"),
        "{}",
        reply.json
    );

    // An admin keeps doors for use at home.
    let mut admin = http(&link, ADMIN).await;
    let set = try_call(
        &mut admin,
        &Method::PUT,
        "/api/v1/away",
        Some(&json!({ "pin": "73519264", "doors_only_at_home": true })),
    )
    .await
    .unwrap();
    assert_eq!(set.status, StatusCode::OK);
    assert_eq!(set.json["doors_only_at_home"], true);
    let reply = post_command(&mut phone, &open, Some("biometrics")).await;
    assert!(rejected(&reply.json, "at_home_only"), "{}", reply.json);
    let result = away.command(GARAGE, open_cover(), true).await;
    assert!(rejected(&result, "at_home_only"), "{result}");
    assert!(ok(&at_home.command(GARAGE, open_cover(), true).await));
    drop(hub);
}

/// "Use it away from home" and "Open doors only at home": admins read them;
/// changing either takes the settings PIN; switching off reaches the link;
/// a home whose build offers no relay has nothing to switch on.
#[tokio::test]
async fn the_away_switches_are_admin_settings_with_the_pin() {
    let (hub, link) = home().await;
    let hub = choose_pin(hub, &link).await;
    let mut admin = http(&link, ADMIN).await;
    let mut member = http(&link, MEMBER).await;

    // No relay in this build: shown as not offered.
    let read = call(&mut admin, Method::GET, "/api/v1/away").await;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(
        read.json,
        json!({ "offered": false, "on": true, "doors_only_at_home": false })
    );
    let off = json!({ "pin": "73519264", "on": false });
    let refused = try_call(&mut admin, &Method::PUT, "/api/v1/away", Some(&off))
        .await
        .unwrap();
    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert_eq!(refused.error(), Some("away_not_offered"));

    link.offer_away(true);
    assert!(
        call(&mut member, Method::GET, "/api/v1/away")
            .await
            .refused()
    );
    let member_off = try_call(&mut member, &Method::PUT, "/api/v1/away", Some(&off))
        .await
        .unwrap();
    assert!(member_off.refused());
    let no_pin = json!({ "on": false });
    let refused = try_call(&mut admin, &Method::PUT, "/api/v1/away", Some(&no_pin))
        .await
        .unwrap();
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.error(), Some("pin_required"));
    assert_eq!(link.away().await, AwayState::Switched { on: true });

    let switched = try_call(&mut admin, &Method::PUT, "/api/v1/away", Some(&off))
        .await
        .unwrap();
    assert_eq!(switched.status, StatusCode::OK);
    assert_eq!(
        switched.json,
        json!({ "offered": true, "on": false, "doors_only_at_home": false })
    );
    assert_eq!(link.away().await, AwayState::Switched { on: false });
    // Switched off, no stream from away is opened at all.
    assert!(link.open_stream_from_away(MEMBER).is_none());
    drop(hub);
}

/// The switches show what the link does, not only what was saved; from
/// away, an admin's phone can make them stricter, never looser, PIN or not.
#[tokio::test]
async fn the_switches_follow_the_link_and_loosen_only_at_home() {
    let (hub, link) = home().await;
    let hub = choose_pin(hub, &link).await;
    // Saved on, but the endpoint for away could not start: shown off, and
    // "Yes" starts it.
    link.offer_away(false);
    let mut admin = http(&link, ADMIN).await;
    let read = call(&mut admin, Method::GET, "/api/v1/away").await;
    assert_eq!(
        read.json,
        json!({ "offered": true, "on": false, "doors_only_at_home": false })
    );
    let on = json!({ "pin": "73519264", "on": true });
    let switched = try_call(&mut admin, &Method::PUT, "/api/v1/away", Some(&on))
        .await
        .unwrap();
    assert_eq!(switched.status, StatusCode::OK);
    assert_eq!(switched.json["on"], true);
    assert_eq!(link.away().await, AwayState::Switched { on: true });

    let mut away = http_from_away(&link, ADMIN).await;
    for loosen in [
        json!({ "pin": "73519264", "on": false }),
        json!({ "doors_only_at_home": false }),
    ] {
        let refused = try_call(&mut away, &Method::PUT, "/api/v1/away", Some(&loosen))
            .await
            .unwrap();
        assert_eq!(refused.status, StatusCode::CONFLICT, "{loosen}");
        assert_eq!(refused.error(), Some("at_home_only"));
    }
    assert_eq!(link.away().await, AwayState::Switched { on: true });
    let tighten = json!({ "pin": "73519264", "doors_only_at_home": true });
    let done = try_call(&mut away, &Method::PUT, "/api/v1/away", Some(&tighten))
        .await
        .unwrap();
    assert_eq!(done.status, StatusCode::OK);
    assert_eq!(done.json["doors_only_at_home"], true);
    // At home, back again.
    let loosen = json!({ "pin": "73519264", "doors_only_at_home": false });
    let done = try_call(&mut admin, &Method::PUT, "/api/v1/away", Some(&loosen))
        .await
        .unwrap();
    assert_eq!(done.status, StatusCode::OK);
    assert_eq!(done.json["doors_only_at_home"], false);
    drop(hub);
}

/// A home that keeps doors for use at home does so from its first request:
/// the choice is read before any phone is served.
#[tokio::test]
async fn doors_kept_at_home_hold_from_the_first_request() {
    let dir = std::env::temp_dir().join(format!("vesta-phone-api-away-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(vesta_hub::AWAY_FILE);
    std::fs::write(
        &path,
        br#"{"schema_version":1,"on":true,"doors_only_at_home":true}"#,
    )
    .unwrap();
    let (hub, link) = home_with_away_file(path).await;
    link.offer_away(true);
    let mut phone = http_from_away(&link, MEMBER).await;
    let open = json!({ "request_id": "c-1", "target": GARAGE, "command": open_cover() });
    let reply = post_command(&mut phone, &open, Some("biometrics")).await;
    assert!(rejected(&reply.json, "at_home_only"), "{}", reply.json);
    drop(hub);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A phone asks before it ties its check to the faces and fingers set up
/// on it: a member's or an admin's, at home only; with the settings PIN
/// after a change, which admins hear about.
#[tokio::test]
async fn a_phone_sets_up_its_check_at_home_and_admins_hear_the_pin() {
    let (hub, link) = home().await;
    let hub = choose_pin(hub, &link).await;
    link.offer_away(true);
    let mut admin = Socket::open(&link, ADMIN).await;
    let ask = |pin: Option<&str>| match pin {
        Some(pin) => json!({ "pin": pin }),
        None => json!({}),
    };

    // A guest has no sensitive commands; away is not at home.
    let mut guest = http(&link, GUEST).await;
    let refused = try_call(
        &mut guest,
        &Method::POST,
        "/api/v1/phone-check",
        Some(&ask(None)),
    )
    .await
    .unwrap();
    assert!(refused.refused(), "{}", refused.json);
    let mut away = http_from_away(&link, MEMBER).await;
    let refused = try_call(
        &mut away,
        &Method::POST,
        "/api/v1/phone-check",
        Some(&ask(Some("73519264"))),
    )
    .await
    .unwrap();
    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert_eq!(refused.error(), Some("at_home_only"));

    // At home: the first tie needs nothing more.
    let mut member = http(&link, MEMBER).await;
    let first = try_call(
        &mut member,
        &Method::POST,
        "/api/v1/phone-check",
        Some(&ask(None)),
    )
    .await
    .unwrap();
    assert_eq!(first.status, StatusCode::OK);
    // After a change, the PIN: a wrong one is refused like anywhere else,
    // and the admins hear it.
    let wrong = try_call(
        &mut member,
        &Method::POST,
        "/api/v1/phone-check",
        Some(&ask(Some("11111111"))),
    )
    .await
    .unwrap();
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    assert_eq!(wrong.error(), Some("pin_wrong"));
    let news = admin.news_within(Duration::from_secs(1)).await;
    assert!(
        news.iter().any(|value| value["kind"] == "phone_check_wrong_pin"
            && value["phone"]["id"] == MEMBER),
        "{news:?}"
    );
    let again = try_call(
        &mut member,
        &Method::POST,
        "/api/v1/phone-check",
        Some(&ask(Some("73519264"))),
    )
    .await
    .unwrap();
    assert_eq!(again.status, StatusCode::OK);
    let news = admin.news_within(Duration::from_secs(1)).await;
    assert!(
        news.iter().any(|value| value["type"] == "pairing_alert"
            && value["kind"] == "phone_check_again"
            && value["phone"]["id"] == MEMBER),
        "{news:?}"
    );

    // A few wrong PINs a day per phone, then it waits, without locking the
    // household's PIN: the panel's admin still uses it.
    for _ in 0..3 {
        let wrong = try_call(
            &mut member,
            &Method::POST,
            "/api/v1/phone-check",
            Some(&ask(Some("11111111"))),
        )
        .await
        .unwrap();
        assert_eq!(wrong.error(), Some("pin_wrong"));
    }
    let locked = try_call(
        &mut member,
        &Method::POST,
        "/api/v1/phone-check",
        Some(&ask(Some("73519264"))),
    )
    .await
    .unwrap();
    assert_eq!(locked.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(locked.error(), Some("pin_locked"));
    let mut by_admin = http(&link, ADMIN).await;
    let admin_check = try_call(
        &mut by_admin,
        &Method::POST,
        "/api/v1/phone-check",
        Some(&ask(Some("73519264"))),
    )
    .await
    .unwrap();
    assert_eq!(admin_check.status, StatusCode::OK);
    drop(hub);
}

/// The admins hear when a phone first uses the home from away.
#[tokio::test]
async fn admins_hear_a_phones_first_use_from_away() {
    let (_hub, link) = home().await;
    let mut admin = Socket::open(&link, ADMIN).await;
    let member = link.phone(MEMBER).await.unwrap();
    link.tell_used_away(member.clone());
    let news = admin.news_within(Duration::from_secs(1)).await;
    assert!(
        news.iter().any(|value| value["type"] == "pairing_alert"
            && value["kind"] == "used_away"
            && value["phone"]["id"] == member.id.as_str()),
        "{news:?}"
    );
}

#[tokio::test]
async fn only_admins_hear_about_phones() {
    let (_hub, link) = home().await;
    let mut admin = Socket::open(&link, ADMIN).await;
    let mut member = Socket::open(&link, MEMBER).await;
    let mut guest = Socket::open(&link, GUEST).await;

    link.rename_phone(GUEST, "Visitor").await.unwrap();
    assert_eq!(
        admin.news_within(Duration::from_millis(500)).await,
        [json!({ "type": "phones_changed" })]
    );
    assert!(
        member
            .news_within(Duration::from_millis(200))
            .await
            .is_empty()
    );
    assert!(
        guest
            .news_within(Duration::from_millis(200))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn only_admin_phones_hear_that_the_settings_pin_changed() {
    let (hub, link) = home().await;
    let _hub = hub.with_pin_store(MemoryPinStore::cleared());
    let mut admin = Socket::open(&link, ADMIN).await;
    let mut member = Socket::open(&link, MEMBER).await;
    let mut guest = Socket::open(&link, GUEST).await;

    // Only at the panel (the owner's decision 4): from a phone, an admin's
    // included, it is refused before anything is read or counted.
    for id in [MEMBER, GUEST, ADMIN] {
        let mut phone = http(&link, id).await;
        let body = json!({ "new": "73519264" });
        let reply = try_call(
            &mut phone,
            &Method::PUT,
            "/api/v1/settings-pin",
            Some(&body),
        )
        .await
        .unwrap();
        if id == ADMIN {
            assert_eq!(reply.status, StatusCode::FORBIDDEN);
            assert_eq!(reply.json, json!({ "error": "pin_panel_only" }));
        } else {
            assert!(reply.refused(), "{id}: {} {}", reply.status, reply.json);
        }
    }
    assert_eq!(
        panel_sets_pin(&_hub, &json!({ "new": "73519264" })).await,
        StatusCode::NO_CONTENT
    );

    assert_eq!(
        admin.news_within(Duration::from_millis(500)).await,
        [json!({ "type": "pairing_alert", "kind": "pin_chosen" })]
    );
    for socket in [&mut member, &mut guest] {
        assert!(
            socket
                .news_within(Duration::from_millis(200))
                .await
                .is_empty()
        );
    }

    // A member made admin while connected hears the next one.
    link.set_role(MEMBER, PhoneRole::Admin, None).unwrap();
    let body = json!({ "current": "73519264", "new": "20481357" });
    assert_eq!(panel_sets_pin(&_hub, &body).await, StatusCode::NO_CONTENT);
    let pin_news = |news: Vec<Value>| -> Vec<Value> {
        news.into_iter()
            .filter(|message| message["type"] == "pairing_alert")
            .collect()
    };
    let changed_alert = json!({ "type": "pairing_alert", "kind": "pin_changed" });
    assert_eq!(
        pin_news(member.news_within(Duration::from_millis(500)).await),
        std::slice::from_ref(&changed_alert)
    );
    assert_eq!(
        pin_news(admin.news_within(Duration::from_millis(500)).await),
        [changed_alert]
    );
    assert!(
        guest
            .news_within(Duration::from_millis(200))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn an_admin_phone_also_needs_the_pin_to_remove_someone_who_lives_here() {
    // Today the settings PIN is asked of every caller, like for opening a
    // window: an admin phone is not trusted more than the panel yet.
    let (hub, link) = home().await;
    let _hub = hub.with_pin_store(MemoryPinStore::cleared());
    assert_eq!(
        panel_sets_pin(&_hub, &json!({ "new": "73519264" })).await,
        StatusCode::NO_CONTENT
    );
    let mut admin = http(&link, ADMIN).await;

    let path = format!("/api/v1/phones/{MEMBER}");
    let refused = call(&mut admin, Method::DELETE, &path).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.error(), Some("pin_required"));
    assert!(link.phone(MEMBER).await.is_some());

    let body = json!({ "pin": "73519264" });
    let removed = try_call(&mut admin, &Method::DELETE, &path, Some(&body))
        .await
        .unwrap();
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
    assert!(link.phone(MEMBER).await.is_none());

    // A guest's phone takes none.
    let path = format!("/api/v1/phones/{GUEST}");
    assert_eq!(
        call(&mut admin, Method::DELETE, &path).await.status,
        StatusCode::NO_CONTENT
    );
}

// ---------------------------------------------------------------------------
// A role is looked up for every request
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_new_role_counts_from_the_next_request_on_the_same_stream() {
    let (_hub, link) = home().await;
    // One kept-alive connection the whole time: the link does not close
    // it (`MemoryLink::set_role`), so only a fresh lookup can explain the
    // answers changing.
    let mut phone = http(&link, MEMBER).await;
    assert!(
        call(&mut phone, Method::GET, "/api/v1/phones")
            .await
            .refused()
    );

    link.set_role(MEMBER, PhoneRole::Admin, None).unwrap();
    let reply = call(&mut phone, Method::GET, "/api/v1/phones").await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json["phones"].as_array().unwrap().len(), 3);

    link.set_role(MEMBER, PhoneRole::Guest, Some(in_secs(3600)))
        .unwrap();
    assert!(
        call(&mut phone, Method::GET, "/api/v1/phones")
            .await
            .refused()
    );
    assert_eq!(
        call(&mut phone, Method::GET, "/api/v1/devices")
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_new_role_counts_on_an_open_websocket() {
    let (_hub, link) = home().await;
    let mut socket = Socket::open(&link, MEMBER).await;
    assert!(ok(&socket.command(GARAGE, open_cover(), true).await));

    // Demoted to guest while the socket is open: no more doors.
    link.set_role(MEMBER, PhoneRole::Guest, Some(in_secs(3600)))
        .unwrap();
    let result = socket.command(GARAGE, open_cover(), true).await;
    assert!(rejected(&result, "not_allowed"), "{result}");
    assert!(ok(&socket.command(LIGHT, on(), false).await));
    assert!(socket.phone_news.is_empty(), "{:?}", socket.phone_news);

    // Made an admin: hears about phones from now on, on the same socket.
    link.set_role(MEMBER, PhoneRole::Admin, None).unwrap();
    let news = socket.news_within(Duration::from_millis(500)).await;
    assert_eq!(news, [json!({ "type": "phones_changed" })]);
    assert!(ok(&socket.command(DOOR, fire(), true).await));

    // And back to someone who lives here: no more news about phones.
    link.set_role(MEMBER, PhoneRole::Member, None).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    link.rename_phone(GUEST, "Visitor").await.unwrap();
    assert!(
        socket
            .news_within(Duration::from_millis(500))
            .await
            .is_empty()
    );
    assert!(ok(&socket.command(DOOR, fire(), true).await));
}

// ---------------------------------------------------------------------------
// Removal and the end of a guest's time
// ---------------------------------------------------------------------------

#[tokio::test]
async fn removing_a_phone_ends_its_access_at_once() {
    let (_hub, link) = home().await;
    let mut phone = http(&link, MEMBER).await;
    assert_eq!(
        call(&mut phone, Method::GET, "/api/v1/devices")
            .await
            .status,
        StatusCode::OK
    );
    let mut socket = Socket::open(&link, MEMBER).await;
    let mut other = Socket::open(&link, ADMIN).await;

    // The in-memory link closes nothing itself: what follows is the Hub.
    link.remove_phone(MEMBER).await.unwrap();
    assert!(
        socket.closes_within(Duration::from_secs(1)).await,
        "the socket must close at once"
    );
    match try_call(&mut phone, &Method::GET, "/api/v1/devices", None).await {
        Err(_) => {}
        Ok(reply) => assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.json),
    }
    assert!(link.open_stream(MEMBER).is_none());

    // Everyone else carries on.
    assert!(ok(&other.command(LIGHT, on(), false).await));
}

#[tokio::test]
async fn a_request_from_a_phone_that_is_gone_is_refused() {
    let (_hub, link) = home().await;
    let io = link.open_stream(MEMBER).unwrap();
    link.remove_phone(MEMBER).await.unwrap();
    // Whatever gets there first: the request is refused (`401`), or the
    // stream is cut. It is never served.
    let (mut phone, connection) = http1::handshake(TokioIo::new(io)).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    match try_call(&mut phone, &Method::GET, "/api/v1/devices", None).await {
        Err(_) => {}
        Ok(reply) => {
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
            assert_eq!(reply.error(), Some("not_paired"));
        }
    }
}

#[tokio::test]
async fn a_guest_is_cut_off_when_its_time_ends() {
    let until = in_secs(2);
    let (_hub, link) = home_with(vec![
        phone(GUEST, PhoneRole::Guest, Some(until)),
        phone(ADMIN, PhoneRole::Admin, None),
    ])
    .await;
    let mut phone = http(&link, GUEST).await;
    assert_eq!(
        call(&mut phone, Method::GET, "/api/v1/devices")
            .await
            .status,
        StatusCode::OK
    );
    let mut socket = Socket::open(&link, GUEST).await;

    // Nobody announces the end of a guest's time on this link: the Hub's
    // own check (at least once a second) finds it.
    assert!(
        socket.closes_within(Duration::from_secs(5)).await,
        "the guest's socket must close when its time ends"
    );
    assert!(Timestamp::now() >= until);
    match try_call(&mut phone, &Method::GET, "/api/v1/devices", None).await {
        Err(_) => {}
        Ok(reply) => assert_eq!(reply.status, StatusCode::UNAUTHORIZED),
    }
    assert!(link.open_stream(GUEST).is_none());
}

// ---------------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------------

/// The streams one phone may have served at once (`tunnel.rs`).
const MAX_STREAMS_PER_PHONE: usize = 16;

#[tokio::test]
async fn one_phone_cannot_hold_every_stream() {
    let (_hub, link) = home().await;
    // Streams that never say anything keep their place until the header
    // timeout.
    let mut held: Vec<DuplexStream> = (0..MAX_STREAMS_PER_PHONE)
        .map(|_| link.open_stream(MEMBER).unwrap())
        .collect();

    // One more is answered "busy" and closed.
    let mut extra = link.open_stream(MEMBER).unwrap();
    let mut answer = String::new();
    timeout(Duration::from_secs(5), extra.read_to_string(&mut answer))
        .await
        .unwrap()
        .unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
        "{answer}"
    );
    assert!(answer.ends_with(r#"{"error":"busy"}"#), "{answer}");

    // Other phones are served meanwhile.
    let mut admin = http(&link, ADMIN).await;
    assert_eq!(
        call(&mut admin, Method::GET, "/api/v1/devices")
            .await
            .status,
        StatusCode::OK
    );

    // A stream that ends gives its place back.
    drop(held.pop());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let mut phone = http(&link, MEMBER).await;
        if let Ok(reply) = try_call(&mut phone, &Method::GET, "/api/v1/devices", None).await
            && reply.status == StatusCode::OK
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "no place came back");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn oversized_headers_and_bodies_are_refused() {
    let (_hub, link) = home().await;
    let mut io = link.open_stream(ADMIN).unwrap();
    let big = "x".repeat(20 * 1024);
    let request = format!("GET /api/v1/devices HTTP/1.1\r\nhost: home\r\nx-big: {big}\r\n\r\n");
    io.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let _ = timeout(Duration::from_secs(5), io.read_to_end(&mut answer)).await;
    let answer = String::from_utf8_lossy(&answer);
    assert!(
        answer.starts_with("HTTP/1.1 431 Request Header Fields Too Large"),
        "{answer}"
    );

    // A body larger than the route takes.
    let mut phone = http(&link, ADMIN).await;
    let huge = json!({ "pages": "x".repeat(300 * 1024) });
    let reply = try_call(&mut phone, &Method::PUT, "/api/v1/dashboard", Some(&huge))
        .await
        .unwrap();
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test(start_paused = true)]
async fn an_idle_stream_is_closed() {
    let (_hub, link) = home().await;
    // A phone that opens a stream and never sends a request...
    let mut silent = link.open_stream(MEMBER).unwrap();
    // ...and one that sends a request, then keeps the connection idle.
    let mut idle = link.open_stream(MEMBER).unwrap();
    idle.write_all(b"GET /api/v1/health HTTP/1.1\r\nhost: home\r\n\r\n")
        .await
        .unwrap();
    let mut head = [0u8; 15];
    idle.read_exact(&mut head).await.unwrap();
    assert_eq!(&head, b"HTTP/1.1 200 OK");

    tokio::time::sleep(Duration::from_secs(31)).await;
    let mut rest = Vec::new();
    let read = timeout(Duration::from_secs(1), silent.read_to_end(&mut rest)).await;
    assert!(read.is_ok(), "the silent stream is still open");
    let read = timeout(Duration::from_secs(1), idle.read_to_end(&mut rest)).await;
    assert!(read.is_ok(), "the idle stream is still open");
}
