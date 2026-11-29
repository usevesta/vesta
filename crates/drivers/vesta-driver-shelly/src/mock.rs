//! A pretend Shelly device on loopback, for tests and the development loop
//! (feature `mock`; never part of a hub).
//!
//! It answers like the documentation says a Gen2+ device does: `POST /rpc`
//! with whole frames, the WebSocket at `/rpc` with notifications to clients
//! that sent a request with a `src`, and digest authentication when it has
//! a password (checked for real: realm, nonce, a count that goes up, the
//! response). Its starting status comes from the documentation's examples
//! (`fixtures/`), with placeholder ids. It records every request, can stop
//! answering and come back, and can change state by itself (someone
//! pressed its button).
//!
//! Nothing here talks to real hardware.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

use crate::digest;

fn object(text: &str) -> Map<String, Value> {
    match serde_json::from_str(text) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn part(text: &str, id: u8) -> Value {
    let mut part = object(text);
    part.insert("id".to_owned(), id.into());
    Value::Object(part)
}

const SWITCH: &str = include_str!("../fixtures/switch-status.json");
const LIGHT: &str = include_str!("../fixtures/light-status.json");
const COVER: &str = include_str!("../fixtures/cover-status.json");
const EM: &str = include_str!("../fixtures/em-status.json");
const EMDATA: &str = include_str!("../fixtures/emdata-status.json");
const EM1: &str = include_str!("../fixtures/em1-status.json");
const EM1DATA: &str = include_str!("../fixtures/em1data-status.json");
const PM1: &str = include_str!("../fixtures/pm1-status.json");
const PRO4PM: &str = include_str!("../fixtures/pro4pm-status.json");

/// What a pretend device is.
#[derive(Debug, Clone)]
pub struct MockDevice {
    id: String,
    app: String,
    model: String,
    status: Map<String, Value>,
    config: Map<String, Value>,
    password: Option<String>,
    /// Power a relay's load draws while on, in W.
    load_w: f64,
}

impl MockDevice {
    fn new(id: &str, app: &str, model: &str, status: Map<String, Value>) -> Self {
        let mut config = Map::new();
        for key in status.keys() {
            if let Some((_, id)) = key.split_once(':')
                && let Ok(id) = id.parse::<u8>()
            {
                config.insert(key.clone(), json!({ "id": id, "name": null }));
            }
        }
        config.insert("sys".to_owned(), json!({ "device": { "name": null } }));
        Self {
            id: id.to_owned(),
            app: app.to_owned(),
            model: model.to_owned(),
            status,
            config,
            password: None,
            load_w: 42.5,
        }
    }

    /// A plug that measures power (a Plus Plug S), off.
    pub fn plug() -> Self {
        let mut status = Map::new();
        let mut switch = object(SWITCH);
        switch.insert("source".to_owned(), "init".into());
        switch.remove("ret_aenergy");
        switch.remove("counts");
        status.insert("switch:0".to_owned(), Value::Object(switch));
        status.insert(
            "sys".to_owned(),
            json!({ "mac": "000000000001", "uptime": 100 }),
        );
        Self::new(
            "shellyplusplugs-000000000001",
            "PlusPlugS",
            "SNPL-00112EU",
            status,
        )
    }

    /// Four metered relays (a Pro 4PM), as in the documentation's
    /// `Shelly.GetStatus` example.
    pub fn pro_4pm() -> Self {
        Self::new(
            "shellypro4pm-000000000001",
            "FourPro",
            "SPSW-004PE16EU",
            object(PRO4PM),
        )
    }

    /// A dimmer (a Plus Wall Dimmer), as in the `Light.GetStatus` example.
    pub fn dimmer() -> Self {
        let mut status = Map::new();
        status.insert("light:0".to_owned(), part(LIGHT, 0));
        Self::new(
            "shellypluswd-000000000001",
            "PlusWallDimmer",
            "SNDM-0013US",
            status,
        )
    }

    /// A shutter motor (a Plus 2PM in cover mode), as in the
    /// `Cover.GetStatus` example; `calibrated: false` takes its positions
    /// away.
    pub fn shutter(calibrated: bool) -> Self {
        let mut cover = object(COVER);
        if !calibrated {
            cover.insert("pos_control".to_owned(), false.into());
            cover.remove("current_pos");
        }
        let mut status = Map::new();
        status.insert("cover:0".to_owned(), Value::Object(cover));
        Self::new(
            "shellyplus2pm-000000000001",
            "Plus2PM",
            "SNSW-102P16EU",
            status,
        )
    }

    /// A three-phase energy meter (a Pro 3EM), as in the `EM.GetStatus` and
    /// `EMData.GetStatus` examples.
    pub fn pro_3em() -> Self {
        let mut status = Map::new();
        status.insert("em:0".to_owned(), part(EM, 0));
        status.insert("emdata:0".to_owned(), part(EMDATA, 0));
        Self::new(
            "shellypro3em-000000000001",
            "Pro3EM",
            "SPEM-003CEBEU",
            status,
        )
    }

    /// A two-channel energy meter with a relay (a Pro EM), from the `EM1`
    /// and `EM1Data` examples.
    pub fn pro_em() -> Self {
        let mut status = Map::new();
        status.insert(
            "switch:0".to_owned(),
            json!({ "id": 0, "source": "init", "output": false }),
        );
        for id in 0..2 {
            status.insert(format!("em1:{id}"), part(EM1, id));
            status.insert(format!("em1data:{id}"), part(EM1DATA, id));
        }
        Self::new(
            "shellyproem50-000000000001",
            "ProEM",
            "SPEM-002CEBEU50",
            status,
        )
    }

    /// A power meter (a Plus PM Mini), from the `PM1.GetStatus` example,
    /// without its errors.
    pub fn pm_mini() -> Self {
        let mut pm1 = object(PM1);
        pm1.insert("errors".to_owned(), json!([]));
        pm1.insert("apower".to_owned(), 115.3.into());
        let mut status = Map::new();
        status.insert("pm1:0".to_owned(), Value::Object(pm1));
        Self::new(
            "shellypluspmmini-000000000001",
            "PlusPMMini",
            "SNPM-001PCEU16",
            status,
        )
    }

    /// A sensor on batteries (nothing this driver shows).
    pub fn sensor() -> Self {
        let mut status = Map::new();
        status.insert(
            "temperature:0".to_owned(),
            json!({ "id": 0, "tC": 20.0, "tF": 68.0 }),
        );
        status.insert("humidity:0".to_owned(), json!({ "id": 0, "rh": 50.0 }));
        Self::new("shellyplusht-000000000001", "PlusHT", "SNSN-0013A", status)
    }

    /// Protected with `password`.
    #[must_use]
    pub fn with_password(mut self, password: &str) -> Self {
        self.password = Some(password.to_owned());
        self
    }

    /// Named `name` in the Shelly app.
    #[must_use]
    pub fn with_name(mut self, name: &str) -> Self {
        self.config
            .insert("sys".to_owned(), json!({ "device": { "name": name } }));
        self
    }

    /// Part `key` (`switch:1`) named `name` in the Shelly app.
    #[must_use]
    pub fn with_part_name(mut self, key: &str, name: &str) -> Self {
        if let Some(Value::Object(part)) = self.config.get_mut(key) {
            part.insert("name".to_owned(), name.into());
        }
        self
    }

    /// With this device id (`shellyplusplugs-000000000002`).
    #[must_use]
    pub fn with_id(mut self, id: &str) -> Self {
        id.clone_into(&mut self.id);
        self
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

/// One request the device received.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// `http` or `ws`.
    pub channel: &'static str,
    pub method: String,
    pub params: Value,
    /// It carried a proof the device accepted.
    pub authenticated: bool,
}

struct Inner {
    device: MockDevice,
    /// Nonces given out in challenges, each with the highest count seen
    /// (replay protection). A new one with every challenge, as the
    /// "Authentication" page describes.
    nonces: HashMap<String, u64>,
    /// Nonces that expired: a right proof with one gets `stale=true`.
    expired: Vec<String>,
    calls: Vec<Call>,
    away: bool,
    push: bool,
    refused_passwords: u32,
}

struct Shared {
    inner: Mutex<Inner>,
    notify: broadcast::Sender<Map<String, Value>>,
    /// Bumped when the device goes away: its WebSockets close.
    generation: watch::Sender<u64>,
    nonces: AtomicU64,
    /// WebSockets open right now.
    open_channels: AtomicU64,
}

/// Counts a WebSocket as open while it lives.
struct Open<'a>(&'a AtomicU64);

impl<'a> Open<'a> {
    fn new(count: &'a AtomicU64) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn new_nonce(&self) -> String {
        format!(
            "AAAAAAB{}bm9uY2U",
            self.nonces.fetch_add(1, Ordering::Relaxed)
        )
    }
}

/// A running pretend device. Stops when dropped.
pub struct MockShelly {
    addr: SocketAddr,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl Drop for MockShelly {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockShelly {
    /// On a free port of 127.0.0.1.
    pub async fn start(device: MockDevice) -> std::io::Result<Self> {
        Self::start_on(SocketAddr::from(([127, 0, 0, 1], 0)), device).await
    }

    /// On `addr`.
    pub async fn start_on(addr: SocketAddr, device: MockDevice) -> std::io::Result<Self> {
        let (notify, _) = broadcast::channel(64);
        let (generation, _) = watch::channel(0);
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                device,
                nonces: HashMap::new(),
                expired: Vec::new(),
                calls: Vec::new(),
                away: false,
                push: true,
                refused_passwords: 0,
            }),
            notify,
            generation,
            nonces: AtomicU64::new(1),
            open_channels: AtomicU64::new(0),
        });
        let app = Router::new()
            .route("/rpc", get(websocket).post(http_rpc))
            .with_state(Arc::clone(&shared));
        let listener = tokio::net::TcpListener::bind(addr).await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self { addr, shared, task })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `127.0.0.1:<port>`, as a device entry's `host`.
    pub fn host(&self) -> String {
        self.addr.to_string()
    }

    pub fn id(&self) -> String {
        self.shared.lock().device.id.clone()
    }

    /// Every request received so far.
    pub fn calls(&self) -> Vec<Call> {
        self.shared.lock().calls.clone()
    }

    /// The methods received so far, in order.
    pub fn methods(&self) -> Vec<String> {
        self.calls().into_iter().map(|call| call.method).collect()
    }

    /// Push channels (WebSockets) open right now: a client that stopped
    /// has closed its own.
    pub fn open_channels(&self) -> u64 {
        self.shared.open_channels.load(Ordering::SeqCst)
    }

    /// Proofs refused (wrong password).
    pub fn refused_passwords(&self) -> u32 {
        self.shared.lock().refused_passwords
    }

    /// The status of part `key` now.
    pub fn part(&self, key: &str) -> Value {
        self.shared
            .lock()
            .device
            .status
            .get(key)
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// Changes part `key` (only the fields given) and tells the clients
    /// that listen, like a press of the device's own button.
    pub fn change(&self, key: &str, fields: Value) {
        let mut patch = Map::new();
        patch.insert(key.to_owned(), fields);
        let mut inner = self.shared.lock();
        crate::model::overlay(&mut inner.device.status, &patch);
        drop(inner);
        let _ = self.shared.notify.send(patch);
    }

    /// Changes part `key` without telling anyone (only a fresh reading
    /// sees it).
    pub fn change_quietly(&self, key: &str, fields: Value) {
        let mut patch = Map::new();
        patch.insert(key.to_owned(), fields);
        crate::model::overlay(&mut self.shared.lock().device.status, &patch);
    }

    /// Unplugged (`true`): stops answering, closes its push channel.
    /// Plugged in again (`false`).
    pub fn set_away(&self, away: bool) {
        self.shared.lock().away = away;
        if away {
            self.shared
                .generation
                .send_modify(|generation| *generation += 1);
        }
    }

    /// Without a push channel (`false`): its WebSocket is refused.
    pub fn set_push(&self, push: bool) {
        self.shared.lock().push = push;
        if !push {
            self.shared
                .generation
                .send_modify(|generation| *generation += 1);
        }
    }

    /// Another device takes this address (a new id).
    pub fn replace_with(&self, id: &str) {
        id.clone_into(&mut self.shared.lock().device.id);
    }

    /// Every nonce given out expires: the next proof with one gets
    /// `stale=true`.
    pub fn expire_nonce(&self) {
        let mut inner = self.shared.lock();
        let expired: Vec<String> = inner.nonces.drain().map(|(nonce, _)| nonce).collect();
        inner.expired.extend(expired);
    }

    /// A moving cover reaches where it was going.
    pub fn finish_moving(&self, key: &str) {
        let part = self.part(key);
        let target = part.get("target_pos").and_then(Value::as_u64);
        let state = part
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("stopped");
        let (state, position) = match (state, target) {
            (_, Some(100)) | ("opening", None) => ("open", 100),
            (_, Some(0)) | ("closing", None) => ("closed", 0),
            (_, Some(other)) => ("stopped", other),
            (other, None) => (
                other,
                part.get("current_pos").and_then(Value::as_u64).unwrap_or(0),
            ),
        };
        let mut fields = json!({ "state": state, "target_pos": null });
        if part.get("pos_control").and_then(Value::as_bool) == Some(true) {
            fields["current_pos"] = position.into();
        }
        self.change(key, fields);
    }
}

/// What a request asked, and who asks.
struct Asked {
    id: Value,
    src: Option<String>,
    method: String,
    params: Value,
}

fn asked(frame: &Value) -> Option<Asked> {
    Some(Asked {
        id: frame.get("id").cloned().unwrap_or(Value::Null),
        src: frame.get("src").and_then(Value::as_str).map(str::to_owned),
        method: frame.get("method")?.as_str()?.to_owned(),
        params: frame.get("params").cloned().unwrap_or(Value::Null),
    })
}

/// A new nonce for a challenge.
fn challenge_nonce(inner: &mut Inner, shared: &Shared) -> String {
    let nonce = shared.new_nonce();
    inner.nonces.insert(nonce.clone(), 0);
    nonce
}

/// The device's challenge text for its WebSocket (the "Authentication"
/// page's error frame).
fn ws_challenge(inner: &mut Inner, shared: &Shared) -> String {
    let nonce = challenge_nonce(inner, shared);
    json!({
        "auth_type": "digest",
        "nonce": nonce,
        "realm": inner.device.id,
        "algorithm": "SHA-256",
    })
    .to_string()
}

/// Checks a proof: the nonce is the current one, its count goes up, the
/// response is right. `Err(stale)` when it is not accepted.
fn check(
    inner: &mut Inner,
    nonce: &str,
    nc: &str,
    cnonce: &str,
    response: &str,
    method: &str,
    uri: &str,
) -> Result<(), bool> {
    let Some(password) = inner.device.password.clone() else {
        return Ok(());
    };
    let expected = digest::response(
        &digest::ha1(digest::USER, &inner.device.id, &password),
        nonce,
        nc,
        cnonce,
        method,
        uri,
    );
    if expected != response {
        inner.refused_passwords += 1;
        return Err(false);
    }
    if inner.expired.iter().any(|old| old == nonce) {
        return Err(true);
    }
    let count = u64::from_str_radix(nc, 16).map_err(|_| false)?;
    let Some(last) = inner.nonces.get_mut(nonce) else {
        return Err(false);
    };
    if count <= *last {
        return Err(false);
    }
    *last = count;
    Ok(())
}

fn status_frame(device: &MockDevice) -> Value {
    Value::Object(device.status.clone())
}

/// Runs one request on the device. `Err((code, message))` like the
/// documented error frames.
fn run(
    inner: &mut Inner,
    shared: &Shared,
    method: &str,
    params: &Value,
) -> Result<Value, (i64, String)> {
    let id = params.get("id").and_then(Value::as_u64).unwrap_or(0);
    let key_of = |kind: &str| format!("{kind}:{id}");
    let bad_id = || (-105, format!("Bad id={id}"));
    let device = &mut inner.device;
    let mut patch = Map::new();
    let result = match method {
        "Shelly.GetDeviceInfo" => json!({
            "id": device.id,
            "mac": "000000000001",
            "model": device.model,
            "gen": 2,
            "fw_id": "20241011-114455/1.4.4-g6d2a586",
            "ver": "1.4.4",
            "app": device.app,
            "auth_en": device.password.is_some(),
            "auth_domain": device.password.as_ref().map(|_| device.id.clone()),
        }),
        "Shelly.GetStatus" => status_frame(device),
        "Shelly.GetConfig" => Value::Object(device.config.clone()),
        "Switch.Set" | "Switch.Toggle" => {
            let key = key_of("switch");
            let part = device.status.get(&key).ok_or_else(bad_id)?;
            let was_on = part.get("output").and_then(Value::as_bool).unwrap_or(false);
            let on = if method == "Switch.Toggle" {
                !was_on
            } else {
                params
                    .get("on")
                    .and_then(Value::as_bool)
                    .ok_or((-103, "Missing argument 'on'".to_owned()))?
            };
            let mut fields = json!({ "output": on, "source": "http" });
            if part.get("apower").is_some() {
                fields["apower"] = if on { device.load_w } else { 0.0 }.into();
            }
            patch.insert(key, fields);
            json!({ "was_on": was_on })
        }
        "Light.Set" | "Light.Toggle" => {
            let key = key_of("light");
            let part = device.status.get(&key).ok_or_else(bad_id)?;
            let was_on = part.get("output").and_then(Value::as_bool).unwrap_or(false);
            let mut fields = json!({ "source": "http" });
            if method == "Light.Toggle" {
                fields["output"] = (!was_on).into();
            } else {
                if let Some(on) = params.get("on").and_then(Value::as_bool) {
                    fields["output"] = on.into();
                }
                if let Some(brightness) = params.get("brightness").and_then(Value::as_u64) {
                    if brightness > 100 {
                        return Err((-103, "Invalid argument 'brightness'".to_owned()));
                    }
                    fields["brightness"] = brightness.into();
                }
            }
            patch.insert(key, fields);
            Value::Null
        }
        "Cover.Open" | "Cover.Close" | "Cover.Stop" | "Cover.GoToPosition" => {
            let key = key_of("cover");
            let part = device.status.get(&key).ok_or_else(bad_id)?;
            let calibrated = part.get("pos_control").and_then(Value::as_bool) == Some(true);
            let current = part.get("current_pos").and_then(Value::as_u64).unwrap_or(0);
            let fields = match method {
                "Cover.Open" => {
                    json!({ "state": "opening", "source": "http", "last_direction": "open" })
                }
                "Cover.Close" => {
                    json!({ "state": "closing", "source": "http", "last_direction": "close" })
                }
                "Cover.Stop" => json!({ "state": "stopped", "source": "http", "target_pos": null }),
                _ => {
                    if !calibrated {
                        return Err((-103, "Cover not calibrated".to_owned()));
                    }
                    let pos = params
                        .get("pos")
                        .and_then(Value::as_u64)
                        .filter(|pos| *pos <= 100)
                        .ok_or((-103, "Invalid argument 'pos'".to_owned()))?;
                    let state = if pos >= current { "opening" } else { "closing" };
                    json!({ "state": state, "source": "http", "target_pos": pos })
                }
            };
            patch.insert(key, fields);
            Value::Null
        }
        other => return Err((-114, format!("Method {other} not found"))),
    };
    if !patch.is_empty() {
        crate::model::overlay(&mut device.status, &patch);
        let _ = shared.notify.send(patch);
    }
    Ok(result)
}

fn answer(inner: &Inner, asked: &Asked, result: Result<Value, (i64, String)>) -> Value {
    let mut frame = json!({ "id": asked.id, "src": inner.device.id });
    if let Some(src) = &asked.src {
        frame["dst"] = src.clone().into();
    }
    match result {
        Ok(result) => frame["result"] = result,
        Err((code, message)) => frame["error"] = json!({ "code": code, "message": message }),
    }
    frame
}

async fn http_rpc(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    if shared.lock().away {
        std::future::pending::<()>().await;
    }
    let Some(asked) = serde_json::from_slice::<Value>(&body)
        .ok()
        .as_ref()
        .and_then(asked)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut inner = shared.lock();
    let protected = inner.device.password.is_some() && asked.method != "Shelly.GetDeviceInfo";
    let mut authenticated = false;
    if protected {
        let fields = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(digest::header_fields);
        let verdict = match &fields {
            None => Err(false),
            Some(fields) => {
                let field = |name: &str| fields.get(name).map(String::as_str).unwrap_or("");
                if field("username") != digest::USER
                    || field("realm") != inner.device.id
                    || field("qop") != "auth"
                {
                    Err(false)
                } else {
                    let (nonce, nc, cnonce, response, uri) = (
                        field("nonce").to_owned(),
                        field("nc").to_owned(),
                        field("cnonce").to_owned(),
                        field("response").to_owned(),
                        field("uri").to_owned(),
                    );
                    check(&mut inner, &nonce, &nc, &cnonce, &response, "POST", &uri)
                }
            }
        };
        match verdict {
            Ok(()) => authenticated = true,
            Err(stale) => {
                inner.calls.push(Call {
                    channel: "http",
                    method: asked.method.clone(),
                    params: asked.params.clone(),
                    authenticated: false,
                });
                let nonce = challenge_nonce(&mut inner, &shared);
                let mut challenge = format!(
                    "Digest qop=\"auth\", realm=\"{}\", nonce=\"{nonce}\", algorithm=SHA-256",
                    inner.device.id
                );
                if stale {
                    challenge.push_str(", stale=true");
                }
                return (
                    StatusCode::UNAUTHORIZED,
                    [(header::WWW_AUTHENTICATE, challenge)],
                )
                    .into_response();
            }
        }
    }
    inner.calls.push(Call {
        channel: "http",
        method: asked.method.clone(),
        params: asked.params.clone(),
        authenticated,
    });
    let result = run(&mut inner, &shared, &asked.method, &asked.params);
    let frame = answer(&inner, &asked, result);
    drop(inner);
    (
        [(header::CONTENT_TYPE, "application/json")],
        frame.to_string(),
    )
        .into_response()
}

async fn websocket(State(shared): State<Arc<Shared>>, upgrade: WebSocketUpgrade) -> Response {
    let (away, push) = {
        let inner = shared.lock();
        (inner.away, inner.push)
    };
    if away {
        std::future::pending::<()>().await;
    }
    if !push {
        return StatusCode::NOT_FOUND.into_response();
    }
    upgrade.on_upgrade(move |socket| channel(socket, shared))
}

/// Checks the `auth` object of a WebSocket frame.
fn ws_verdict(inner: &mut Inner, frame: &Value) -> Result<(), bool> {
    let Some(auth) = frame.get("auth") else {
        return Err(false);
    };
    let text = |name: &str| match auth.get(name) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    };
    if text("username") != digest::USER
        || text("realm") != inner.device.id
        || text("algorithm") != "SHA-256"
    {
        return Err(false);
    }
    check(
        inner,
        &text("nonce"),
        &text("nc"),
        &text("cnonce"),
        &text("response"),
        "dummy_method",
        "dummy_uri",
    )
}

async fn channel(socket: WebSocket, shared: Arc<Shared>) {
    let _open = Open::new(&shared.open_channels);
    let (mut tx, mut rx) = socket.split();
    let mut notifications = shared.notify.subscribe();
    let mut generation = shared.generation.subscribe();
    // Notifications go to the `src` of the first request.
    let mut listener: Option<String> = None;
    loop {
        tokio::select! {
            message = rx.next() => {
                let text = match message {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                    Some(Ok(_)) => continue,
                };
                let Ok(frame) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                let Some(asked) = asked(&frame) else { continue };
                let reply = {
                    let mut inner = shared.lock();
                    let protected =
                        inner.device.password.is_some() && asked.method != "Shelly.GetDeviceInfo";
                    let verdict = if protected { ws_verdict(&mut inner, &frame) } else { Ok(()) };
                    inner.calls.push(Call {
                        channel: "ws",
                        method: asked.method.clone(),
                        params: asked.params.clone(),
                        authenticated: protected && verdict.is_ok(),
                    });
                    match verdict {
                        Ok(()) => {
                            if listener.is_none() {
                                listener.clone_from(&asked.src);
                            }
                            let result = run(&mut inner, &shared, &asked.method, &asked.params);
                            answer(&inner, &asked, result)
                        }
                        Err(_) => {
                            let message = ws_challenge(&mut inner, &shared);
                            answer(&inner, &asked, Err((401, message)))
                        }
                    }
                };
                if tx.send(Message::Text(reply.to_string().into())).await.is_err() {
                    return;
                }
            }
            patch = notifications.recv() => {
                let Ok(mut patch) = patch else { continue };
                let Some(dst) = listener.clone() else { continue };
                patch.insert("ts".to_owned(), 1_631_186_545.04.into());
                let src = shared.lock().device.id.clone();
                let frame = json!({ "src": src, "dst": dst, "method": "NotifyStatus", "params": patch });
                if tx.send(Message::Text(frame.to_string().into())).await.is_err() {
                    return;
                }
            }
            changed = generation.changed() => {
                if changed.is_err() { return; }
                let _ = tx.close().await;
                return;
            }
        }
    }
}
