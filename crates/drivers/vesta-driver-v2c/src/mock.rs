//! A pretend charger on loopback: a small HTTP server that answers
//! `GET /RealTimeData` like a Trydan does, takes `GET /write/<Key>=<Value>`
//! like it does, records every request, and can be made slow, failing or
//! forgetful. For this crate's tests and, with the `mock` feature, for
//! tests outside it (a charger added through a real Hub). Never part of a
//! hub; it only ever listens on `127.0.0.1`.

// A test helper: a poisoned lock or a port that cannot be bound is a
// broken test, and saying so loudly is the point.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{OriginalUri, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// A real charger's answer (fixture with made-up values: ID `ABC123`,
/// address `192.0.2.10`).
const CHARGING: &str = include_str!("../fixtures/realtime-charging.json");

/// What the pretend charger holds, and what it was asked.
#[derive(Default)]
pub struct MockChargerState {
    data: Mutex<Value>,
    /// Every request, as `METHOD /path`.
    requests: Mutex<Vec<String>>,
    writes: Mutex<Vec<String>>,
    reads: AtomicUsize,
    delay_ms: AtomicUsize,
    failing: AtomicBool,
    /// Apply `Key=Value` writes to `data`, like the charger does.
    applies_writes: AtomicBool,
    write_reply: Mutex<String>,
    /// Answers this (status, body) at `/RealTimeData` instead: something
    /// that is not a charger.
    other: Mutex<Option<(u16, String)>>,
}

impl MockChargerState {
    /// Sets one field of what `RealTimeData` answers.
    pub fn set(&self, key: &str, value: Value) {
        self.data.lock().unwrap()[key] = value;
    }
}

/// A pretend charger listening on `127.0.0.1`, stopped when dropped.
pub struct MockCharger {
    addr: SocketAddr,
    state: Arc<MockChargerState>,
    task: JoinHandle<()>,
}

impl Drop for MockCharger {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockCharger {
    /// What a real charger answers while it charges (made-up ID and
    /// address).
    pub fn sample() -> Value {
        serde_json::from_str(CHARGING).unwrap()
    }

    /// Starts one answering `data` at `RealTimeData`.
    pub async fn start(data: Value) -> Self {
        let state = Arc::new(MockChargerState {
            data: Mutex::new(data),
            write_reply: Mutex::new("OK".to_owned()),
            applies_writes: AtomicBool::new(true),
            ..MockChargerState::default()
        });
        let app = Router::new()
            .route("/RealTimeData", get(realtime))
            .route("/write/{rest}", get(write))
            .fallback(|| async { StatusCode::NOT_FOUND })
            .layer(axum::middleware::from_fn_with_state(
                Arc::clone(&state),
                record_request,
            ))
            .with_state(Arc::clone(&state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { addr, state, task }
    }

    /// Something else at the charger's path: answers `status` with `body`.
    pub async fn not_a_charger(status: u16, body: &str) -> Self {
        let mock = Self::start(Value::Null).await;
        *mock.state.other.lock().unwrap() = Some((status, body.to_owned()));
        mock
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `127.0.0.1:<port>`, as a device's `host`.
    pub fn host(&self) -> String {
        self.addr.to_string()
    }

    /// Sets one field of what `RealTimeData` answers.
    pub fn set(&self, key: &str, value: Value) {
        self.state.set(key, value);
    }

    /// One field of what it holds now.
    pub fn get(&self, key: &str) -> Value {
        self.state.data.lock().unwrap()[key].clone()
    }

    /// Its state, to change while something else holds the mock.
    pub fn shared(&self) -> Arc<MockChargerState> {
        Arc::clone(&self.state)
    }

    /// Every request it got, as `METHOD /path`.
    pub fn requests(&self) -> Vec<String> {
        self.state.requests.lock().unwrap().clone()
    }

    /// Every write it got, as `/write/<Key>=<Value>`.
    pub fn writes(&self) -> Vec<String> {
        self.state.writes.lock().unwrap().clone()
    }

    /// How often `RealTimeData` was asked.
    pub fn reads(&self) -> usize {
        self.state.reads.load(Ordering::SeqCst)
    }

    /// Waits this long before every answer.
    pub fn set_delay(&self, ms: usize) {
        self.state.delay_ms.store(ms, Ordering::SeqCst);
    }

    /// Answers `500` to everything.
    pub fn set_failing(&self, failing: bool) {
        self.state.failing.store(failing, Ordering::SeqCst);
    }

    /// What it answers to a write (`OK` when it takes it).
    pub fn set_write_reply(&self, reply: &str) {
        *self.state.write_reply.lock().unwrap() = reply.to_owned();
    }
}

async fn record_request(
    State(state): State<Arc<MockChargerState>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    state
        .requests
        .lock()
        .unwrap()
        .push(format!("{} {}", request.method(), request.uri().path()));
    next.run(request).await
}

async fn pause(state: &MockChargerState) {
    let ms = state.delay_ms.load(Ordering::SeqCst);
    if ms > 0 {
        tokio::time::sleep(Duration::from_millis(ms as u64)).await;
    }
}

async fn realtime(State(state): State<Arc<MockChargerState>>) -> Response {
    state.reads.fetch_add(1, Ordering::SeqCst);
    pause(&state).await;
    if state.failing.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if let Some((status, body)) = state.other.lock().unwrap().clone() {
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
        return (status, body).into_response();
    }
    let body = state.data.lock().unwrap().to_string();
    ([("content-type", "application/json")], body).into_response()
}

async fn write(
    State(state): State<Arc<MockChargerState>>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path().to_owned();
    state.writes.lock().unwrap().push(path.clone());
    pause(&state).await;
    if state.failing.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if state.applies_writes.load(Ordering::SeqCst)
        && let Some((key, value)) = path.trim_start_matches("/write/").split_once('=')
        && let Ok(value) = value.parse::<i64>()
    {
        state.data.lock().unwrap()[key] = json!(value);
        // Like the charger: pausing stops the power.
        if key == "Paused" && value == 1 {
            state.data.lock().unwrap()["ChargePower"] = json!(0.0);
        }
    }
    state.write_reply.lock().unwrap().clone().into_response()
}

/// A pretend V2C cloud on `127.0.0.1`, for one key and any charger (`401`
/// for any other key): `GET /device/reported` answers its timers (none set
/// at first), and `POST /device/timer` with `timerId` 0 or 1 sets one at
/// once. Records what was asked, never the key. Stopped when dropped.
pub struct MockCloud {
    addr: SocketAddr,
    state: Arc<CloudState>,
    task: JoinHandle<()>,
}

#[derive(Default)]
struct CloudState {
    key: String,
    /// Every request, as `METHOD /path?query`.
    calls: Mutex<Vec<String>>,
    /// Answer everything with this status instead (0: normal).
    status: AtomicUsize,
    /// Answer requests with one of these keys with its status instead.
    by_key: Mutex<Vec<(String, u16)>>,
    /// What `/device/reported` answers: the timers' fields.
    reported: Mutex<Value>,
}

/// Both timers not set, as V2C's cloud sends them.
fn no_timers() -> Value {
    json!({
        "programed": "0", "daysofweek_00": "8", "daysofweek_01": "8",
        "hourstart_00": "0", "minutestart_00": "0", "hourend_00": "0", "minuteend_00": "0",
        "hourstart_01": "0", "minutestart_01": "0", "hourend_01": "0", "minuteend_01": "0"
    })
}

impl Drop for MockCloud {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockCloud {
    /// Starts one that takes `key`.
    pub async fn start(key: &str) -> Self {
        let state = Arc::new(CloudState {
            key: key.to_owned(),
            reported: Mutex::new(no_timers()),
            ..CloudState::default()
        });
        let app = Router::new().fallback(cloud).with_state(Arc::clone(&state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { addr, state, task }
    }

    /// Its address, as the driver's cloud base.
    pub fn base(&self) -> String {
        format!("http://{}/kong/v2c_service", self.addr)
    }

    /// Every request, as `METHOD /path?query`.
    pub fn calls(&self) -> Vec<String> {
        self.state.calls.lock().unwrap().clone()
    }

    /// Answers every request with `key` with `status` (a key that stands
    /// for "no internet", say), whatever else it does.
    pub fn answer(&self, key: &str, status: u16) {
        self.state
            .by_key
            .lock()
            .unwrap()
            .push((key.to_owned(), status));
    }

    /// Sets these fields of what `/device/reported` answers (e.g. a timer
    /// set elsewhere: `hourstart_01`, …, `daysofweek_01`).
    pub fn set_reported(&self, fields: Value) {
        let mut reported = self.state.reported.lock().unwrap();
        if let (Some(reported), Some(fields)) = (reported.as_object_mut(), fields.as_object()) {
            for (key, value) in fields {
                reported.insert(key.clone(), value.clone());
            }
        }
    }

    /// Answers everything with `status` (0: normal again).
    pub fn set_status(&self, status: u16) {
        self.state
            .status
            .store(usize::from(status), Ordering::SeqCst);
    }
}

async fn cloud(
    State(state): State<Arc<CloudState>>,
    method: axum::http::Method,
    OriginalUri(uri): OriginalUri,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let path = uri.path().trim_start_matches("/kong/v2c_service");
    let query = uri.query().unwrap_or_default();
    state
        .calls
        .lock()
        .unwrap()
        .push(format!("{method} {path}?{query}"));
    let forced = state.status.load(Ordering::SeqCst);
    if forced != 0 {
        let status = u16::try_from(forced).unwrap_or(500);
        return StatusCode::from_u16(status)
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
            .into_response();
    }
    let key = headers.get("apikey").and_then(|key| key.to_str().ok());
    let by_key = state
        .by_key
        .lock()
        .unwrap()
        .iter()
        .find(|(known, _)| Some(known.as_str()) == key)
        .map(|(_, status)| *status);
    if let Some(status) = by_key {
        return StatusCode::from_u16(status)
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
            .into_response();
    }
    if key != Some(state.key.as_str()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match (method.as_str(), path) {
        ("GET", "/device/reported") => {
            let reported = state.reported.lock().unwrap().clone();
            ([("content-type", "application/json")], reported.to_string()).into_response()
        }
        ("POST", "/device/timer") => {
            let slot = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("timerId="))
                .and_then(|id| id.parse::<u8>().ok())
                .filter(|id| *id <= 1);
            let body: Option<Value> = serde_json::from_slice(&body).ok();
            let time = |field: &str| -> Option<(String, String)> {
                let text = body.as_ref()?.get(field)?.as_str()?;
                let (hour, minute) = text.split_once(':')?;
                Some((
                    hour.parse::<u8>().ok()?.to_string(),
                    minute.parse::<u8>().ok()?.to_string(),
                ))
            };
            let days = body
                .as_ref()
                .and_then(|body| body.get("daysOfWeek")?.as_str().map(str::to_owned));
            let (Some(slot), Some((hs, ms)), Some((he, me)), Some(days)) =
                (slot, time("timeStart"), time("timeEnd"), days)
            else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let mut reported = state.reported.lock().unwrap();
            for (name, value) in [
                ("hourstart", hs),
                ("minutestart", ms),
                ("hourend", he),
                ("minuteend", me),
                ("daysofweek", days),
            ] {
                reported[format!("{name}_0{slot}")] = json!(value);
            }
            "Command executed successfully".into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}
