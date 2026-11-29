//! The sign-in against a mocked service on loopback. The mock answers the
//! six requests of `api.rs` with the payload shapes of Tuya's SDK, checks
//! every signed request (headers, signature, encrypted parameters) and
//! encrypts its answers the way the SDK expects to open them. Every value
//! is made up; nothing here talks to the real service.
//!
//! The mock is this crate's reading of the SDK's source, not a recording
//! of the service: these tests show that the sign-in does what that source
//! describes, not that the service accepts it. Its refusal codes are
//! invented (the SDK documents none).

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use super::*;
use crate::crypto;
use crate::discovery::Announcement;
use crate::protocol::Version;

const CLIENT_ID: &str = "fake-client-id";
const SCHEMA: &str = "fakeschema";
const USER_CODE: &str = "FakeCode1";
const QR_TOKEN: &str = "fakeqrtoken0001";
const ACCESS: &str = "fake-access-token";
const REFRESH: &str = "fake-refresh-token";
const TERMINAL: &str = "fake-terminal";
const KEY: &str = "0123456789abcdef";
const TOKENS: &str = "/v1.0/m/life/home-assistant/qrcode/tokens";

fn device_id(n: u8) -> String {
    format!("bf000000000000000000{n:02}")
}

#[derive(Default)]
struct MockState {
    base: Mutex<String>,
    scanned: AtomicBool,
    /// Not 0: every request gets this HTTP status.
    status: AtomicUsize,
    /// Answers that cannot be opened.
    garbled: AtomicBool,
    /// While the code is not scanned: refuse with another code than
    /// before.
    odd_refusal: AtomicBool,
    /// Not 0: every n-th such refusal has the other code.
    odd_every: AtomicUsize,
    /// Checks answered "not scanned" so far.
    waiting_checks: AtomicUsize,
    /// Not 0: the list of homes takes this long.
    slow_homes_ms: AtomicUsize,
    /// Not 0: signing out takes this long.
    slow_sign_out_ms: AtomicUsize,
    homes: Mutex<Value>,
    /// By home ID.
    devices: Mutex<HashMap<String, Value>>,
    /// By device ID.
    points: Mutex<HashMap<String, Value>>,
    calls: Mutex<Vec<String>>,
    signed_out: AtomicBool,
    /// What a request got wrong.
    problems: Mutex<Vec<String>>,
}

struct Mock {
    state: Arc<MockState>,
    task: JoinHandle<()>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Mock {
    async fn start() -> Self {
        let state = Arc::new(MockState::default());
        let app = Router::new()
            .fallback(handler)
            .with_state(Arc::clone(&state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        *state.base.lock().unwrap() = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { state, task }
    }

    fn base(&self) -> String {
        self.state.base.lock().unwrap().clone()
    }

    fn calls(&self) -> Vec<String> {
        self.state.calls.lock().unwrap().clone()
    }

    fn count(&self, call: &str) -> usize {
        self.calls().iter().filter(|made| *made == call).count()
    }

    fn problems(&self) -> Vec<String> {
        self.state.problems.lock().unwrap().clone()
    }

    /// A household: two homes, things of every kind.
    fn fill(&self) {
        let plug = |n: u8, name: &str| {
            json!({ "id": device_id(n), "name": name, "local_key": KEY, "category": "cz",
                    "product_id": "fakeproduct", "product_name": "Plug", "sub": false,
                    "uuid": "fake-uuid", "online": true, "ip": "198.51.100.7",
                    "time_zone": "+01:00", "active_time": 1, "create_time": 1, "update_time": 1,
                    "status": [{ "code": "switch_1", "value": true }] })
        };
        *self.state.homes.lock().unwrap() = json!([
            { "ownerId": 11, "name": "Home" },
            { "ownerId": "22", "name": "Garage" }
        ]);
        let mut devices = self.state.devices.lock().unwrap();
        devices.insert(
            "11".to_owned(),
            json!([
                plug(1, "Lámpara del salón"),
                { "id": device_id(2), "name": "Robot", "local_key": KEY, "category": "sd", "sub": false },
                { "id": device_id(3), "name": "Door sensor", "local_key": KEY, "category": "mcs", "sub": false },
                plug(4, "Far away plug"),
                plug(5, "Already here"),
            ]),
        );
        devices.insert(
            "22".to_owned(),
            json!([
                { "id": device_id(6), "name": "Behind a gateway", "local_key": KEY, "category": "cz", "sub": true },
                // The same device in a second home counts once.
                plug(1, "Lámpara del salón"),
                // Same name as a device the home already has.
                plug(7, "Car Charger"),
            ]),
        );
        let relation = |dp: u16, code: &str, kind: &str, desc: &str| {
            json!({ "dpId": dp, "statusCode": code, "valueType": kind, "valueDesc": desc,
                    "valueConvert": "default", "supportLocal": true, "enumMappingMap": {},
                    "statusFormat": format!("{{\"{code}\":\"$\"}}") })
        };
        let plug_points = json!({ "productKey": "fakeproduct", "dpStatusRelationDTOS": [
            relation(1, "switch_1", "Boolean", "{}"),
            relation(19, "cur_power", "Integer", r#"{"unit":"W","min":0,"max":50000,"scale":1,"step":1}"#)
        ] });
        let mut points = self.state.points.lock().unwrap();
        for n in [1, 4, 5, 7] {
            points.insert(device_id(n), plug_points.clone());
        }
        points.insert(
            device_id(2),
            json!({ "productKey": "fakevacuum", "dpStatusRelationDTOS": [
                relation(1, "power_go", "Boolean", "{}"),
                relation(5, "status", "Enum", r#"{"range":["standby","cleaning","charging"]}"#),
                relation(23, "electricity_left", "Integer", r#"{"unit":"%","min":0,"max":100,"scale":0,"step":1}"#)
            ] }),
        );
    }
}

fn refusal(code: u32) -> (StatusCode, String) {
    // The service's real codes are not documented; these are made up.
    let body = json!({ "success": false, "code": code, "msg": "made-up refusal", "t": 1 });
    (StatusCode::OK, body.to_string())
}

async fn handler(
    State(state): State<Arc<MockState>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    let url = reqwest::Url::parse(&format!("http://mock{uri}")).unwrap();
    let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
    let path = url.path().to_owned();
    state.calls.lock().unwrap().push(format!("{method} {path}"));
    let slow = state.slow_homes_ms.load(Ordering::SeqCst);
    if slow != 0 && path == "/v1.0/m/life/users/homes" {
        tokio::time::sleep(Duration::from_millis(u64::try_from(slow).unwrap())).await;
    }
    let slow = state.slow_sign_out_ms.load(Ordering::SeqCst);
    if slow != 0 && path == "/v1.0/m/token/terminal/expire" {
        tokio::time::sleep(Duration::from_millis(u64::try_from(slow).unwrap())).await;
    }
    let problem = |what: &str| {
        state
            .problems
            .lock()
            .unwrap()
            .push(format!("{path}: {what}"))
    };
    let status = state.status.load(Ordering::SeqCst);
    if status != 0 {
        return (
            StatusCode::from_u16(u16::try_from(status).unwrap()).unwrap(),
            String::new(),
        );
    }
    let param = |name: &str| query.get(name).cloned().unwrap_or_default();

    // The two sign-in requests: plain, no headers of ours.
    if path == TOKENS && method == Method::POST {
        if param("clientid") != CLIENT_ID || param("schema") != SCHEMA {
            problem("not this project's registration");
            return refusal(1);
        }
        if param("usercode") != USER_CODE {
            return refusal(2);
        }
        let body = json!({ "success": true, "t": 1_700_000_000_000_u64,
                           "result": { "qrcode": QR_TOKEN } });
        return (StatusCode::OK, body.to_string());
    }
    if path == format!("{TOKENS}/{QR_TOKEN}") && method == Method::GET {
        if param("clientid") != CLIENT_ID || param("usercode") != USER_CODE {
            problem("sign-in check without the client or the user code");
        }
        if !state.scanned.load(Ordering::SeqCst) {
            let nth = state.waiting_checks.fetch_add(1, Ordering::SeqCst) + 1;
            let every = state.odd_every.load(Ordering::SeqCst);
            let odd = state.odd_refusal.load(Ordering::SeqCst) || (every != 0 && nth % every == 0);
            return refusal(if odd { 9 } else { 3 });
        }
        let body = json!({ "success": true, "t": 1_700_000_000_000_u64, "result": {
            "access_token": ACCESS, "refresh_token": REFRESH, "expire_time": 7200,
            "uid": "fake-uid", "terminal_id": TERMINAL, "username": "someone",
            "endpoint": state.base.lock().unwrap().clone()
        } });
        return (StatusCode::OK, body.to_string());
    }

    // Everything else is signed and encrypted.
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    let request_id = header("X-requestId");
    let hash_key = seal::hash_key(&request_id, REFRESH);
    let secret = seal::secret(&request_id, &hash_key);
    let query_enc = param("encdata");
    let body_enc = if body.is_empty() {
        String::new()
    } else {
        serde_json::from_slice::<Value>(&body).unwrap()["encdata"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let expected = seal::sign(
        &hash_key,
        &[
            ("X-appKey", &header("X-appKey")),
            ("X-requestId", &request_id),
            ("X-sid", &header("X-sid")),
            ("X-time", &header("X-time")),
            ("X-token", &header("X-token")),
        ],
        &query_enc,
        &body_enc,
    );
    if header("X-appKey") != CLIENT_ID
        || header("X-token") != ACCESS
        || header("X-sign") != expected
        || header("X-time").parse::<u64>().is_err()
        || request_id.len() != 36
    {
        problem("not signed as the SDK signs");
        return refusal(4);
    }
    let open = |sealed: &str| -> Value {
        if sealed.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&seal::decrypt(sealed, &secret).unwrap()).unwrap()
        }
    };
    let (params, sent) = (open(&query_enc), open(&body_enc));
    let result = if method == Method::GET && path == "/v1.0/m/life/users/homes" {
        state.homes.lock().unwrap().clone()
    } else if method == Method::GET && path == "/v1.0/m/life/ha/home/devices" {
        let home = params["homeId"].as_str().unwrap_or_default().to_owned();
        match state.devices.lock().unwrap().get(&home) {
            Some(devices) => devices.clone(),
            None => return refusal(5),
        }
    } else if method == Method::GET
        && let Some(id) = path
            .strip_prefix("/v1.0/m/life/devices/")
            .and_then(|rest| rest.strip_suffix("/status"))
    {
        match state.points.lock().unwrap().get(id) {
            Some(points) => points.clone(),
            None => return refusal(6),
        }
    } else if method == Method::POST && path == "/v1.0/m/token/terminal/expire" {
        if sent != json!({ "accessToken": ACCESS, "terminalId": TERMINAL }) {
            problem("signing out of another session");
        }
        state.signed_out.store(true, Ordering::SeqCst);
        json!(true)
    } else {
        problem("a request that is not on the list");
        return (StatusCode::NOT_FOUND, String::new());
    };
    // `result`: base64(nonce ‖ ciphertext ‖ tag), as the SDK opens it.
    let nonce = *b"0123456789ab";
    let mut raw = nonce.to_vec();
    raw.extend(crypto::gcm_encrypt(&secret, &nonce, &[], result.to_string().as_bytes()).unwrap());
    let sealed = if state.garbled.load(Ordering::SeqCst) {
        BASE64.encode(b"this is not an answer the key opens")
    } else {
        BASE64.encode(raw)
    };
    let body = json!({ "success": true, "t": 1_700_000_000_000_u64, "result": sealed });
    (StatusCode::OK, body.to_string())
}

const FAST: Timing = Timing {
    request: Duration::from_secs(2),
    poll_every: Duration::from_millis(100),
    poll_timeout: Duration::from_secs(1),
    scan_for: Duration::from_secs(20),
    offline_after: 2,
    listen: Duration::from_millis(100),
    sign_out: Duration::from_secs(2),
    odd_refusals: 3,
};

fn provider(base: &str, discovery: Arc<Discovery>, timing: Timing) -> TuyaAccount {
    let registration = Registration::new(CLIENT_ID, SCHEMA).unwrap();
    TuyaAccount {
        api: Arc::new(Api::for_mock(registration, base, timing.request).unwrap()),
        discovery: Some(discovery),
        timing,
    }
}

/// The devices that announce themselves on the home network.
fn network() -> Arc<Discovery> {
    let discovery = Discovery::idle();
    for (n, last, version) in [
        (1, 61, Version::V35),
        (2, 62, Version::V33),
        (7, 67, Version::V34),
    ] {
        discovery.record(&Announcement {
            device_id: device_id(n),
            ip: Ipv4Addr::new(192, 0, 2, last),
            version: Some(version),
        });
    }
    discovery
}

/// What the home has before the sign-in.
fn home() -> Vec<DeviceConfig> {
    serde_json::from_value(json!([
        { "id": "car_charger", "name": "Car Charger", "driver": "v2c",
          "config": { "host": "192.0.2.10" } },
        { "id": "old_plug", "name": "Old plug", "driver": "tuya",
          "config": { "device_id": device_id(5), "local_key": KEY,
                      "protocol_version": "3.3", "category": "cz" } }
    ]))
    .unwrap()
}

/// Asks for the step until `done`, as the panel does.
async fn until(flow: &mut Box<dyn AccountFlow>, done: impl Fn(&FlowStep) -> bool) -> FlowStep {
    for _ in 0..600 {
        let step = flow.step().await;
        if done(&step) {
            return step;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the sign-in never got there");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_sign_in_brings_the_devices_in() {
    let mock = Mock::start().await;
    mock.fill();
    let account = provider(&mock.base(), network(), FAST);
    assert_eq!(account.info().id, "smart_life");
    let mut flow = account.begin(home()).await.unwrap();

    // 1. The user code, with instructions in both languages.
    let FlowStep::Ask {
        help, input, error, ..
    } = flow.step().await
    else {
        panic!("should ask for the user code first");
    };
    assert_eq!(error, None);
    assert_eq!(input.kind, AccountInputKind::Code);
    assert!(
        help.len() >= 3
            && help
                .iter()
                .all(|line| !line.en.is_empty() && !line.es.is_empty())
    );
    assert!(
        mock.calls().is_empty(),
        "nothing is sent before the person answers"
    );

    // Not a code: refused without asking the service.
    assert_eq!(
        flow.answer("two words").await,
        Err(AccountFailure::WrongAnswer)
    );
    assert!(mock.calls().is_empty());
    // A code the service does not know.
    assert_eq!(
        flow.answer("Mistyped1").await,
        Err(AccountFailure::WrongAnswer)
    );
    assert!(matches!(
        flow.step().await,
        FlowStep::Ask {
            error: Some(AccountFailure::WrongAnswer),
            ..
        }
    ));

    // 2. The right one: a code to scan.
    assert_eq!(flow.answer(&format!("  {USER_CODE} ")).await, Ok(()));
    let step = flow.step().await;
    let FlowStep::Scan {
        payload,
        expires_at,
        ..
    } = &step
    else {
        panic!("should show a code to scan");
    };
    assert_eq!(payload, &format!("tuyaSmart--qrLogin?token={QR_TOKEN}"));
    assert!(expires_at.is_some_and(|at| at > Timestamp::now()));
    assert!(!format!("{step:?}").contains(QR_TOKEN));
    // Answering twice is not a thing.
    assert_eq!(flow.answer(USER_CODE).await, Err(AccountFailure::Other));

    // The panel asks every second or two; the service is asked at a
    // gentler pace.
    let check = format!("GET {TOKENS}/{QR_TOKEN}");
    for _ in 0..5 {
        assert!(matches!(flow.step().await, FlowStep::Scan { .. }));
    }
    assert_eq!(mock.count(&check), 0);
    tokio::time::sleep(FAST.poll_every + Duration::from_millis(20)).await;
    for _ in 0..5 {
        assert!(matches!(flow.step().await, FlowStep::Scan { .. }));
    }
    assert_eq!(mock.count(&check), 1);

    // 3. Scanned and confirmed on the phone.
    mock.state.scanned.store(true, Ordering::SeqCst);
    let step = until(&mut flow, |step| !matches!(step, FlowStep::Scan { .. })).await;
    assert!(matches!(step, FlowStep::Working { .. }), "{step:?}");
    let FlowStep::Review { found } =
        until(&mut flow, |step| !matches!(step, FlowStep::Working { .. })).await
    else {
        panic!("should show what it found");
    };
    let shown: Vec<(&str, EndpointType, FoundStatus)> = found
        .iter()
        .map(|thing| (thing.name.as_str(), thing.kind, thing.status))
        .collect();
    assert_eq!(
        shown,
        [
            (
                "Lámpara del salón",
                EndpointType::Outlet,
                FoundStatus::Ready
            ),
            ("Robot", EndpointType::RobotVacuum, FoundStatus::Ready),
            (
                "Door sensor",
                EndpointType::Sensor,
                FoundStatus::Unsupported
            ),
            // Not heard on the network.
            ("Far away plug", EndpointType::Outlet, FoundStatus::NotFound),
            (
                "Already here",
                EndpointType::Outlet,
                FoundStatus::AlreadyAdded
            ),
            (
                "Behind a gateway",
                EndpointType::Outlet,
                FoundStatus::Unsupported
            ),
            ("Car Charger", EndpointType::Outlet, FoundStatus::Ready),
        ]
    );
    // Ids for the panel say nothing about the devices.
    assert!(found.iter().all(|thing| thing.id.starts_with("thing_")));

    // The session was ended at the service, and every request was signed
    // as the SDK signs.
    assert!(mock.state.signed_out.load(Ordering::SeqCst));
    assert_eq!(mock.problems(), Vec::<String>::new());
    let mut calls = mock.calls();
    calls.retain(|call| *call != check && *call != format!("POST {TOKENS}"));
    let points = |n: u8| format!("GET /v1.0/m/life/devices/{}/status", device_id(n));
    assert_eq!(
        calls,
        [
            "GET /v1.0/m/life/users/homes".to_owned(),
            "GET /v1.0/m/life/ha/home/devices".to_owned(),
            "GET /v1.0/m/life/ha/home/devices".to_owned(),
            // Only for devices that could be added.
            points(1),
            points(2),
            points(4),
            points(7),
            "POST /v1.0/m/token/terminal/expire".to_owned(),
        ]
    );

    // 4. Everything is chosen; only what is ready comes.
    let chosen: Vec<String> = found.iter().map(|thing| thing.id.clone()).collect();
    let configs = flow.finish(&chosen).await.unwrap();
    let ids: Vec<String> = configs.iter().map(|config| config.id.to_string()).collect();
    // `car_charger` was taken.
    assert_eq!(ids, ["lampara_del_salon", "robot", "car_charger_2"]);
    assert!(configs.iter().all(|config| config.driver == "tuya"));
    assert_eq!(configs[0].name, "Lámpara del salón");
    assert_eq!(
        configs[0].config,
        json!({
            "device_id": device_id(1),
            "local_key": KEY,
            "protocol_version": "3.5",
            "host": "192.0.2.61",
            "category": "cz",
            "mapping": {
                "1": { "code": "switch_1", "type": "Boolean", "values": {} },
                "19": { "code": "cur_power", "type": "Integer",
                        "values": { "unit": "W", "min": 0, "max": 50000, "scale": 1, "step": 1 } }
            },
            "read_only": false
        })
    );
    assert_eq!(configs[1].config["protocol_version"], json!("3.3"));
    assert_eq!(configs[2].config["host"], json!("192.0.2.67"));
    // The driver takes every entry as it is.
    for config in &configs {
        assert!(crate::TuyaConfig::from_value(&config.config).is_ok());
    }
    assert!(!format!("{configs:?}").contains(KEY));

    // Handed over once.
    assert!(matches!(
        flow.step().await,
        FlowStep::Failed {
            reason: AccountFailure::Gone
        }
    ));
    assert_eq!(
        flow.finish(&chosen).await.unwrap_err(),
        AccountFailure::Gone
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_what_was_chosen_is_added() {
    let mock = Mock::start().await;
    mock.fill();
    mock.state.scanned.store(true, Ordering::SeqCst);
    let account = provider(&mock.base(), network(), FAST);
    let mut flow = account.begin(Vec::new()).await.unwrap();
    // Before there is anything to choose from.
    assert_eq!(flow.finish(&[]).await.unwrap_err(), AccountFailure::Gone);
    let mut flow = account.begin(Vec::new()).await.unwrap();
    flow.answer(USER_CODE).await.unwrap();
    let FlowStep::Review { found } =
        until(&mut flow, |step| matches!(step, FlowStep::Review { .. })).await
    else {
        unreachable!();
    };
    // With an empty home, the plug that was "already here" is new too,
    // but nobody heard it on the network.
    assert_eq!(found[4].status, FoundStatus::NotFound);
    let robot = found.iter().find(|thing| thing.name == "Robot").unwrap();
    // Choosing something that is not ready, or not there, adds nothing.
    let chosen = [robot.id.clone(), found[2].id.clone(), "thing_99".to_owned()];
    let configs = flow.finish(&chosen).await.unwrap();
    assert_eq!(configs.len(), 1);
    assert_eq!(configs[0].id.to_string(), "robot");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_code_nobody_scans_expires() {
    let mock = Mock::start().await;
    let timing = Timing {
        scan_for: Duration::from_millis(750),
        ..FAST
    };
    let account = provider(&mock.base(), Discovery::idle(), timing);
    let mut flow = account.begin(Vec::new()).await.unwrap();
    flow.answer(USER_CODE).await.unwrap();
    assert!(matches!(flow.step().await, FlowStep::Scan { .. }));
    let step = until(&mut flow, |step| !matches!(step, FlowStep::Scan { .. })).await;
    assert!(
        matches!(
            step,
            FlowStep::Failed {
                reason: AccountFailure::Expired
            }
        ),
        "{step:?}"
    );
    // It stays that way, and nothing more is asked.
    let asked = mock.calls().len();
    assert!(matches!(flow.step().await, FlowStep::Failed { .. }));
    assert_eq!(mock.calls().len(), asked);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_internet_is_said_so() {
    // Nothing listens here.
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        SocketAddr::from(([127, 0, 0, 1], listener.local_addr().unwrap().port()))
    };
    let account = provider(&format!("http://{closed}"), Discovery::idle(), FAST);
    let mut flow = account.begin(Vec::new()).await.unwrap();
    assert_eq!(flow.answer(USER_CODE).await, Err(AccountFailure::Offline));
    assert!(matches!(
        flow.step().await,
        FlowStep::Ask {
            error: Some(AccountFailure::Offline),
            ..
        }
    ));

    // The service stops answering while the code is on screen.
    let mock = Mock::start().await;
    let account = provider(&mock.base(), Discovery::idle(), FAST);
    let mut flow = account.begin(Vec::new()).await.unwrap();
    flow.answer(USER_CODE).await.unwrap();
    mock.state.status.store(503, Ordering::SeqCst);
    let step = until(&mut flow, |step| !matches!(step, FlowStep::Scan { .. })).await;
    assert!(
        matches!(
            step,
            FlowStep::Failed {
                reason: AccountFailure::Offline
            }
        ),
        "{step:?}"
    );
    // One hiccup is not enough to give up: it took `offline_after` checks.
    assert_eq!(
        mock.count(&format!("GET {TOKENS}/{QR_TOKEN}")),
        usize::try_from(FAST.offline_after).unwrap()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_with_nothing_and_answers_that_do_not_open() {
    // Homes, but no devices.
    let mock = Mock::start().await;
    *mock.state.homes.lock().unwrap() = json!([{ "ownerId": 11, "name": "Home" }]);
    mock.state
        .devices
        .lock()
        .unwrap()
        .insert("11".to_owned(), json!([]));
    mock.state.scanned.store(true, Ordering::SeqCst);
    let account = provider(&mock.base(), Discovery::idle(), FAST);
    let mut flow = account.begin(Vec::new()).await.unwrap();
    flow.answer(USER_CODE).await.unwrap();
    let step = until(&mut flow, |step| matches!(step, FlowStep::Failed { .. })).await;
    assert!(
        matches!(
            step,
            FlowStep::Failed {
                reason: AccountFailure::NothingFound
            }
        ),
        "{step:?}"
    );
    assert!(mock.state.signed_out.load(Ordering::SeqCst));
    assert_eq!(mock.problems(), Vec::<String>::new());

    // An answer the request's key does not open is not trusted.
    let mock = Mock::start().await;
    mock.fill();
    mock.state.scanned.store(true, Ordering::SeqCst);
    mock.state.garbled.store(true, Ordering::SeqCst);
    let account = provider(&mock.base(), network(), FAST);
    let mut flow = account.begin(Vec::new()).await.unwrap();
    flow.answer(USER_CODE).await.unwrap();
    let step = until(&mut flow, |step| matches!(step, FlowStep::Failed { .. })).await;
    assert!(
        matches!(
            step,
            FlowStep::Failed {
                reason: AccountFailure::Other
            }
        ),
        "{step:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_sign_in_stops_reading_the_account() {
    let mock = Mock::start().await;
    mock.fill();
    mock.state.scanned.store(true, Ordering::SeqCst);
    mock.state.slow_homes_ms.store(300, Ordering::SeqCst);
    let account = provider(&mock.base(), network(), FAST);
    let mut flow = account.begin(Vec::new()).await.unwrap();
    flow.answer(USER_CODE).await.unwrap();
    until(&mut flow, |step| matches!(step, FlowStep::Working { .. })).await;
    for _ in 0..100 {
        if mock.count("GET /v1.0/m/life/users/homes") == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(mock.count("GET /v1.0/m/life/users/homes"), 1);
    assert!(!mock.state.signed_out.load(Ordering::SeqCst));
    // The person closes the sign-in (or it sits idle and the Hub drops it)
    // while the account is being read: reading stops, and the session is
    // ended at the service all the same.
    drop(flow);
    for _ in 0..200 {
        if mock.state.signed_out.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        mock.state.signed_out.load(Ordering::SeqCst),
        "the service was asked to end the session"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(mock.count("POST /v1.0/m/token/terminal/expire"), 1);
    assert_eq!(mock.count("GET /v1.0/m/life/ha/home/devices"), 0);
    assert!(
        mock.calls().iter().all(|call| !call.contains("/devices/")),
        "no device is asked about after the sign-in is gone"
    );
    assert_eq!(mock.problems(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_that_does_not_answer_the_sign_out_is_not_waited_for() {
    // Signing out is bounded: a service that goes quiet right after the
    // account was read does not keep the sign-in (or the task) hanging.
    let mock = Mock::start().await;
    mock.fill();
    mock.state.scanned.store(true, Ordering::SeqCst);
    mock.state.slow_sign_out_ms.store(5_000, Ordering::SeqCst);
    let timing = Timing {
        sign_out: Duration::from_millis(150),
        ..FAST
    };
    let account = provider(&mock.base(), network(), timing);
    let mut flow = account.begin(Vec::new()).await.unwrap();
    flow.answer(USER_CODE).await.unwrap();
    let started = std::time::Instant::now();
    let step = until(&mut flow, |step| matches!(step, FlowStep::Review { .. })).await;
    assert!(matches!(step, FlowStep::Review { .. }));
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(mock.count("POST /v1.0/m/token/terminal/expire"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_that_is_not_the_waiting_one_ends_the_sign_in_early() {
    let mock = Mock::start().await;
    let account = provider(&mock.base(), Discovery::idle(), FAST);
    let mut flow = account.begin(Vec::new()).await.unwrap();
    flow.answer(USER_CODE).await.unwrap();
    let check = format!("GET {TOKENS}/{QR_TOKEN}");
    // Waiting: the same refusal every time is just "not yet", however
    // often it comes.
    for _ in 0..200 {
        assert!(matches!(flow.step().await, FlowStep::Scan { .. }));
        if mock.count(&check) >= 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let waited = mock.count(&check);
    assert!(waited >= 5);
    // Then the service starts refusing with another code (what it means is
    // not documented: expired, declined, ...). After a few of those in a
    // row the sign-in stops, long before its own time limit, without
    // claiming to know why.
    mock.state.odd_refusal.store(true, Ordering::SeqCst);
    let step = until(&mut flow, |step| !matches!(step, FlowStep::Scan { .. })).await;
    assert!(
        matches!(
            step,
            FlowStep::Failed {
                reason: AccountFailure::Other
            }
        ),
        "{step:?}"
    );
    assert_eq!(
        mock.count(&check),
        waited + usize::try_from(FAST.odd_refusals).unwrap()
    );

    // A stray odd answer between waiting ones changes nothing: only a run
    // of them does. Here every second check is refused the odd way, until
    // the code's own time is up.
    let mock = Mock::start().await;
    mock.state.odd_every.store(2, Ordering::SeqCst);
    let timing = Timing {
        scan_for: Duration::from_millis(900),
        ..FAST
    };
    let account = provider(&mock.base(), Discovery::idle(), timing);
    let mut flow = account.begin(Vec::new()).await.unwrap();
    flow.answer(USER_CODE).await.unwrap();
    let step = until(&mut flow, |step| !matches!(step, FlowStep::Scan { .. })).await;
    assert!(
        matches!(
            step,
            FlowStep::Failed {
                reason: AccountFailure::Expired
            }
        ),
        "{step:?}"
    );
    assert!(mock.count(&check) >= 4);
}

#[tokio::test]
async fn nothing_secret_is_printed() {
    let account = provider("http://127.0.0.1:9", Discovery::idle(), FAST);
    let shown = format!("{account:?}");
    assert!(
        !shown.contains(CLIENT_ID) && !shown.contains(SCHEMA),
        "{shown}"
    );
    let shown = format!("{:?}", account.api);
    assert!(
        !shown.contains(CLIENT_ID) && !shown.contains(SCHEMA),
        "{shown}"
    );
}

#[test]
fn user_codes_are_short_and_plain() {
    assert!(valid_user_code("aB3xY7z"));
    for bad in ["", "two words", "tab\there", "ñandú", &"x".repeat(33)] {
        assert!(!valid_user_code(bad), "{bad}");
    }
}

#[test]
fn categories_get_an_icon_even_when_they_cannot_be_added() {
    assert_eq!(kind_of_category("dj"), EndpointType::Light);
    assert_eq!(kind_of_category("cl"), EndpointType::WindowCovering);
    assert_eq!(kind_of_category("something_new"), EndpointType::Sensor);
}
