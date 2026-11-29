//! "Add a phone": the phone list, the pairing window, the settings PIN and
//! what admins hear on the WebSocket, driven like the panel does.

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::broadcast;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tower::ServiceExt;
use vesta_core::{
    Dashboard, HubConfig, LinkError, LinkEvent, PairingGrant, PairingStatus, PairingTicket, Phone,
    PhoneLink, PhoneRole, Timestamp, async_trait,
};
use vesta_hub::{
    ApiAuth, Hub, HubOptions, JsonPinFile, MemoryLink, MemoryPinStore, PinRecord, PinStore,
    Registry, bind_loopback,
};

const HOME: &str = r#"{
  "schema_version": 1,
  "home_name": "Test Home",
  "devices": [
    { "id": "living_room_light", "name": "Living Room Light", "room": "living_room",
      "driver": "sim", "config": { "model": "light", "latency_ms": 10 } }
  ]
}"#;

const DASHBOARD: &str = r#"{
  "schema_version": 1,
  "theme": { "preset": "default", "auto_dark_mode": true, "touch_scale": "large" },
  "kiosk": { "screensaver_timeout_sec": 120, "wake_on": [] },
  "pages": [{ "id": "home", "title": "Home", "grid_columns": 4, "widgets": [] }]
}"#;

/// Eight digits, so they cannot show up by chance in a log line or a
/// timestamp.
const PIN: &str = "73519264";
const WRONG_PIN: &str = "86420975";
const OTHER_PIN: &str = "20481357";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Everything the Hub logs while these tests run, at every level.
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

fn logged() -> String {
    String::from_utf8_lossy(&logs().lock().unwrap()).into_owned()
}

async fn start(options: HubOptions) -> Hub {
    logs();
    Hub::start(
        &HubConfig::from_json(HOME).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &Registry::builtin(),
        options,
    )
    .await
    .unwrap()
}

fn no_sign_in() -> HubOptions {
    HubOptions {
        auth: ApiAuth::Disabled,
        ..HubOptions::default()
    }
}

/// A Hub like `vesta-hubd --dev`: no sign-in, phones in memory.
async fn dev_hub() -> (Hub, MemoryLink) {
    let link = MemoryLink::new();
    let hub = start(no_sign_in().with_simulated_phones(link.clone())).await;
    (hub, link)
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    text: String,
    body: Value,
}

impl Reply {
    fn error(&self) -> &str {
        self.body["error"].as_str().unwrap_or("")
    }
}

async fn send(router: &Router, request: Request<Body>) -> Reply {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Reply {
        status,
        headers,
        body: serde_json::from_str(&text).unwrap_or(Value::Null),
        text,
    }
}

fn request(method: Method, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header("host", "127.0.0.1:8080")
        .header("origin", "http://localhost:5173")
}

async fn call(router: &Router, method: Method, path: &str) -> Reply {
    send(router, request(method, path).body(Body::empty()).unwrap()).await
}

async fn call_json(router: &Router, method: Method, path: &str, body: Value) -> Reply {
    let request = request(method, path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    send(router, request).await
}

async fn get(router: &Router, path: &str) -> Reply {
    call(router, Method::GET, path).await
}

async fn set_pin(router: &Router, body: Value) -> Reply {
    call_json(router, Method::PUT, "/api/v1/settings-pin", body).await
}

async fn open(router: &Router, body: Value) -> Reply {
    call_json(router, Method::POST, "/api/v1/pairing", body).await
}

fn in_an_hour() -> Timestamp {
    Timestamp::now()
        .checked_add(Duration::from_secs(3600))
        .unwrap()
}

fn guest_for_an_hour() -> Value {
    json!({ "role": "guest", "guest_until": in_an_hour() })
}

fn status(reply: &Reply) -> PairingStatus {
    serde_json::from_value(reply.body.clone()).unwrap()
}

/// What a camera reads from the code in `reply`.
fn scan(reply: &Reply) -> String {
    const QUIET: usize = 4;
    const SCALE: usize = 3;
    let qr = status(reply).window.expect("no window").qr;
    let size = usize::from(qr.size);
    assert_eq!(qr.modules.len(), size * size);
    let side = (size + 2 * QUIET) * SCALE;
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(side, side, |x, y| {
        let (x, y) = (x / SCALE, y / SCALE);
        let inside = (QUIET..QUIET + size).contains(&x) && (QUIET..QUIET + size).contains(&y);
        let dark = inside && qr.modules.as_bytes()[(y - QUIET) * size + (x - QUIET)] == b'1';
        if dark { 0 } else { 255 }
    });
    let grids = image.detect_grids();
    assert_eq!(grids.len(), 1);
    grids[0].decode().unwrap().1
}

// ---------------------------------------------------------------------------
// Phones
// ---------------------------------------------------------------------------

#[tokio::test]
async fn phones_are_listed_renamed_and_removed() {
    let (hub, link) = dev_hub().await;
    let router = hub.router();
    let empty = get(&router, "/api/v1/phones").await;
    assert_eq!(empty.status, StatusCode::OK);
    assert_eq!(empty.body, json!({ "phones": [] }));
    assert_eq!(empty.headers["cache-control"], "no-store");

    assert_eq!(
        open(&router, guest_for_an_hour()).await.status,
        StatusCode::OK
    );
    let phone = link.join("Phone").unwrap();
    let listed = get(&router, "/api/v1/phones").await;
    assert_eq!(listed.body["phones"][0]["id"], phone.id.as_str());
    assert_eq!(listed.body["phones"][0]["role"], "guest");
    assert!(listed.body["phones"][0]["expires_at"].is_string());

    let path = format!("/api/v1/phones/{}", phone.id);
    let renamed = call_json(
        &router,
        Method::PATCH,
        &path,
        json!({ "name": "  Visitor  " }),
    )
    .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.text);
    assert_eq!(renamed.body["name"], "Visitor");
    assert_eq!(renamed.body["id"], phone.id.as_str());
    // Nothing to change: the phone as it is.
    let same = call_json(&router, Method::PATCH, &path, json!({})).await;
    assert_eq!(same.status, StatusCode::OK);
    assert_eq!(same.body, renamed.body);

    let longest = "é".repeat(40);
    let ok = call_json(&router, Method::PATCH, &path, json!({ "name": longest })).await;
    assert_eq!(ok.status, StatusCode::OK);
    for bad in [
        json!(""),
        json!("   "),
        json!("x".repeat(41)),
        json!("a\nb"),
        json!(7),
        json!(null),
    ] {
        let bad_name = bad.clone();
        let reply = call_json(&router, Method::PATCH, &path, json!({ "name": bad })).await;
        if bad_name.is_null() {
            assert_eq!(reply.status, StatusCode::OK, "null is no change");
            continue;
        }
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad_name}");
        assert_eq!(reply.body, json!({ "error": "invalid_name" }), "{bad_name}");
    }

    let long_id = format!("/api/v1/phones/{}", "x".repeat(200));
    for missing in ["/api/v1/phones/nobody", long_id.as_str()] {
        let reply = call_json(&router, Method::PATCH, missing, json!({ "name": "X" })).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{missing}");
        assert_eq!(reply.body, json!({ "error": "unknown_phone" }));
        let reply = call_json(&router, Method::PATCH, missing, json!({})).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{missing}");
        let reply = call(&router, Method::DELETE, missing).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{missing}");
        assert_eq!(reply.body, json!({ "error": "unknown_phone" }));
    }

    let removed = call(&router, Method::DELETE, &path).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
    assert!(removed.text.is_empty());
    assert_eq!(
        call(&router, Method::DELETE, &path).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(&router, "/api/v1/phones").await.body,
        json!({ "phones": [] })
    );
}

#[tokio::test]
async fn bodies_must_be_small_json() {
    let (hub, _link) = dev_hub().await;
    let router = hub.router();
    for (method, path) in [
        (Method::PATCH, "/api/v1/phones/phone-1"),
        (Method::POST, "/api/v1/pairing"),
        (Method::PUT, "/api/v1/settings-pin"),
    ] {
        let plain = request(method.clone(), path)
            .header("content-type", "text/plain")
            .body(Body::from("{}"))
            .unwrap();
        let reply = send(&router, plain).await;
        assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{path}");
        assert_eq!(reply.error(), "json_required", "{path}");

        let broken = request(method.clone(), path)
            .header("content-type", "application/json")
            .body(Body::from(format!("{{ \"pin\": \"{PIN}\", ")))
            .unwrap();
        let reply = send(&router, broken).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(
            reply.body,
            json!({ "error": "invalid_json" }),
            "{path}: no details"
        );

        let huge = request(method, path)
            .header("content-type", "application/json")
            .body(Body::from(" ".repeat(8 * 1024)))
            .unwrap();
        assert_eq!(
            send(&router, huge).await.status,
            StatusCode::PAYLOAD_TOO_LARGE,
            "{path}"
        );
    }
}

// ---------------------------------------------------------------------------
// Pairing window and QR code
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_guest_window_shows_a_code_that_reads_as_the_link() {
    let (hub, link) = dev_hub().await;
    let router = hub.router();

    let closed = get(&router, "/api/v1/pairing").await;
    assert_eq!(closed.status, StatusCode::OK);
    assert_eq!(closed.body, json!({ "pin_set": false, "available": true }));
    assert_eq!(closed.headers["cache-control"], "no-store");

    let until = in_an_hour();
    let opened = open(&router, json!({ "role": "guest", "guest_until": until })).await;
    assert_eq!(opened.status, StatusCode::OK, "{}", opened.text);
    let window = status(&opened).window.unwrap();
    assert_eq!(
        (window.role, window.guest_until),
        (PhoneRole::Guest, Some(until))
    );
    assert!(window.rotates_at > Timestamp::now() && window.rotates_at < window.closes_at);
    assert!((21..=57).contains(&window.qr.size), "{}", window.qr.size);

    // The code on screen is the link, and the link is nowhere else.
    let ticket = link.window().await.unwrap();
    assert!(ticket.link.starts_with("https://") && ticket.link.contains("/p#"));
    assert_eq!(scan(&opened), ticket.link);
    let secret = ticket.link.split_once('#').unwrap().1;
    assert!(!opened.text.contains(secret) && !opened.text.contains("https://"));

    let again = get(&router, "/api/v1/pairing").await;
    assert_eq!(again.body, opened.body, "the same code until it rotates");
    assert!(!again.text.contains(secret));

    // Leaving the screen closes the window; closing twice is fine.
    for _ in 0..2 {
        let left = call(&router, Method::DELETE, "/api/v1/pairing").await;
        assert_eq!(left.status, StatusCode::NO_CONTENT);
    }
    assert!(link.window().await.is_none());
    assert!(
        status(&get(&router, "/api/v1/pairing").await)
            .window
            .is_none()
    );
}

#[tokio::test]
async fn guests_need_an_end_in_the_future() {
    let (hub, link) = dev_hub().await;
    let router = hub.router();
    let past = Timestamp::now()
        .checked_sub(Duration::from_secs(60))
        .unwrap();
    for bad in [
        json!({ "role": "guest" }),
        json!({ "role": "guest", "guest_until": past }),
        json!({ "role": "guest", "guest_until": "tomorrow" }),
        json!({ "role": "owner" }),
        json!({ "guest_until": in_an_hour() }),
        json!({ "role": "guest", "guest_until": in_an_hour(), "pin": 1234 }),
        json!([]),
    ] {
        let reply = open(&router, bad.clone()).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
        assert_eq!(reply.body, json!({ "error": "invalid_grant" }), "{bad}");
    }
    assert!(link.window().await.is_none());
}

// ---------------------------------------------------------------------------
// Settings PIN
// ---------------------------------------------------------------------------

#[tokio::test]
async fn adding_someone_who_lives_here_takes_the_pin() {
    let (hub, link) = dev_hub().await;
    let router = hub.router();

    // No PIN chosen yet: a guest is fine, a member or admin is not.
    for role in ["member", "admin"] {
        for body in [json!({ "role": role }), json!({ "role": role, "pin": PIN })] {
            let reply = open(&router, body).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{role}");
            assert_eq!(reply.body, json!({ "error": "pin_not_set" }), "{role}");
        }
    }
    assert!(link.window().await.is_none());

    let chosen = set_pin(&router, json!({ "new": PIN })).await;
    assert_eq!(chosen.status, StatusCode::NO_CONTENT, "{}", chosen.text);
    assert!(chosen.text.is_empty());
    assert_eq!(get(&router, "/api/v1/pairing").await.body["pin_set"], true);

    for role in ["member", "admin"] {
        let none = open(&router, json!({ "role": role })).await;
        assert_eq!(none.status, StatusCode::FORBIDDEN, "{role}");
        assert_eq!(none.body, json!({ "error": "pin_required" }), "{role}");

        let wrong = open(&router, json!({ "role": role, "pin": WRONG_PIN })).await;
        assert_eq!(wrong.status, StatusCode::FORBIDDEN, "{role}");
        assert_eq!(wrong.body, json!({ "error": "pin_wrong" }), "{role}");
        assert!(link.window().await.is_none(), "{role}");

        // A guest's end time does not turn a member into a guest.
        let right = open(
            &router,
            json!({ "role": role, "pin": PIN, "guest_until": in_an_hour() }),
        )
        .await;
        assert_eq!(right.status, StatusCode::OK, "{role}: {}", right.text);
        assert_eq!(right.body["window"]["role"], role);
        assert!(right.body["window"].get("guest_until").is_none());
        assert_eq!(right.body["pin_set"], true);
        assert!(!right.text.contains(PIN));
        let phone = link.join("Tablet").unwrap();
        assert_eq!(phone.expires_at, None);
        assert_eq!(serde_json::to_value(phone.role).unwrap(), role);

        // The PIN is asked for every window, not once.
        assert_eq!(
            open(&router, json!({ "role": role })).await.error(),
            "pin_required"
        );
        assert!(
            link.window().await.is_some(),
            "a refused request leaves the open window alone"
        );
        call(&router, Method::DELETE, "/api/v1/pairing").await;
    }

    // A guest who stays for long is not "a visitor's phone" any more.
    let long = |days: u64| {
        let until = Timestamp::now()
            .checked_add(Duration::from_secs(days * 24 * 60 * 60))
            .unwrap();
        json!({ "role": "guest", "guest_until": until })
    };
    assert_eq!(open(&router, long(30)).await.status, StatusCode::OK);
    assert_eq!(open(&router, long(32)).await.error(), "pin_required");
    let mut with_pin = long(32);
    with_pin["pin"] = json!(PIN);
    assert_eq!(open(&router, with_pin).await.status, StatusCode::OK);
}

#[tokio::test]
async fn the_pin_is_four_to_eight_digits_and_changing_it_takes_the_old_one() {
    let (hub, _link) = dev_hub().await;
    let router = hub.router();

    for bad in [
        json!({ "new": "123" }),
        json!({ "new": "123456789" }),
        json!({ "new": "12a4" }),
        json!({ "new": "" }),
        json!({ "new": 1234 }),
        json!({ "current": PIN }),
        json!({}),
    ] {
        let reply = set_pin(&router, bad.clone()).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
        assert_eq!(reply.body, json!({ "error": "pin_invalid" }), "{bad}");
    }
    assert_eq!(get(&router, "/api/v1/pairing").await.body["pin_set"], false);

    // The first PIN needs no current one (and ignores one that is sent).
    let first = set_pin(&router, json!({ "current": "0000", "new": "0412" })).await;
    assert_eq!(first.status, StatusCode::NO_CONTENT);

    // From now on the current one is needed.
    for body in [
        json!({ "new": PIN }),
        json!({ "current": WRONG_PIN, "new": PIN }),
    ] {
        let reply = set_pin(&router, body).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert_eq!(reply.body, json!({ "error": "pin_wrong" }));
    }
    // A new PIN that is not a PIN is refused before the current one is looked at.
    let invalid = set_pin(&router, json!({ "current": WRONG_PIN, "new": "12" })).await;
    assert_eq!(invalid.error(), "pin_invalid");

    let changed = set_pin(&router, json!({ "current": "0412", "new": PIN })).await;
    assert_eq!(changed.status, StatusCode::NO_CONTENT);
    assert_eq!(
        open(&router, json!({ "role": "member", "pin": "0412" }))
            .await
            .error(),
        "pin_wrong"
    );
    assert_eq!(
        open(&router, json!({ "role": "member", "pin": PIN }))
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test(start_paused = true)]
async fn wrong_pins_lock_the_pin_for_longer_and_longer() {
    let (hub, link) = dev_hub().await;
    let router = hub.router();
    assert_eq!(
        set_pin(&router, json!({ "new": PIN })).await.status,
        StatusCode::NO_CONTENT
    );
    let member = |pin: &str| json!({ "role": "member", "pin": pin });

    // Five wrong PINs in a row are answered; the fifth locks.
    for attempt in 1..=5 {
        let reply = open(&router, member(WRONG_PIN)).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "attempt {attempt}");
        assert_eq!(reply.error(), "pin_wrong", "attempt {attempt}");
        let locked = get(&router, "/api/v1/pairing")
            .await
            .body
            .get("pin_retry_at")
            .is_some();
        assert_eq!(locked, attempt == 5, "attempt {attempt}");
    }

    // Locked: not even the right PIN is looked at, on either route.
    let before = Timestamp::now();
    let locked = open(&router, member(PIN)).await;
    assert_eq!(locked.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(locked.body, json!({ "error": "pin_locked" }));
    assert_eq!(locked.headers["retry-after"], "30");
    let change = set_pin(&router, json!({ "current": PIN, "new": OTHER_PIN })).await;
    assert_eq!(change.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(change.error(), "pin_locked");
    assert!(link.window().await.is_none());

    let retry_at = status(&get(&router, "/api/v1/pairing").await)
        .pin_retry_at
        .unwrap();
    let wait = retry_at.duration_since(before).as_secs_f64();
    assert!((29.0..=31.0).contains(&wait), "retry in {wait} s");
    // A guest needs no PIN, locked or not.
    assert_eq!(
        open(&router, guest_for_an_hour()).await.status,
        StatusCode::OK
    );

    tokio::time::advance(Duration::from_secs(29)).await;
    assert_eq!(open(&router, member(PIN)).await.error(), "pin_locked");
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(
        status(&get(&router, "/api/v1/pairing").await)
            .pin_retry_at
            .is_none()
    );

    // One guess per lockout from here on, each twice as long: 1 min, 2 min.
    for minutes in [1, 2] {
        assert_eq!(open(&router, member(WRONG_PIN)).await.error(), "pin_wrong");
        let locked = open(&router, member(PIN)).await;
        assert_eq!(locked.error(), "pin_locked", "{minutes} min");
        assert_eq!(
            locked.headers["retry-after"],
            (minutes * 60).to_string().as_str()
        );
        tokio::time::advance(Duration::from_secs(minutes * 60 - 1)).await;
        assert_eq!(
            open(&router, member(PIN)).await.error(),
            "pin_locked",
            "{minutes} min"
        );
        tokio::time::advance(Duration::from_secs(1)).await;
    }

    // The right PIN starts over: five free attempts again.
    assert_eq!(open(&router, member(PIN)).await.status, StatusCode::OK);
    for _ in 0..4 {
        assert_eq!(open(&router, member(WRONG_PIN)).await.error(), "pin_wrong");
    }
    assert_eq!(open(&router, member(PIN)).await.status, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_guesses_count_like_sequential_ones() {
    let (hub, link) = dev_hub().await;
    let router = hub.router();
    assert_eq!(
        set_pin(&router, json!({ "new": PIN })).await.status,
        StatusCode::NO_CONTENT
    );

    // Twelve guesses at once, the right PIN among the last: only five are
    // looked at before the lock.
    let mut guesses = Vec::new();
    for guess in 0..12 {
        let router = router.clone();
        guesses.push(tokio::spawn(async move {
            let pin = format!("{:08}", 10_000_000 + guess);
            open(&router, json!({ "role": "admin", "pin": pin }))
                .await
                .status
        }));
    }
    let mut wrong = 0;
    let mut locked = 0;
    for guess in guesses {
        match guess.await.unwrap() {
            StatusCode::FORBIDDEN => wrong += 1,
            StatusCode::TOO_MANY_REQUESTS => locked += 1,
            other => panic!("unexpected {other}"),
        }
    }
    assert_eq!((wrong, locked), (5, 7));
    assert!(link.window().await.is_none());
}

#[tokio::test]
async fn the_pin_survives_a_restart_in_its_file_and_only_as_a_hash() {
    let dir = std::env::temp_dir().join(format!("vesta-hub-phones-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings-pin.json");

    let hub = start(no_sign_in().with_simulated_phones(MemoryLink::new())).await;
    let hub = hub.with_pin_store(JsonPinFile::new(&path)).unwrap();
    let router = hub.router();
    assert_eq!(get(&router, "/api/v1/pairing").await.body["pin_set"], false);
    assert_eq!(
        set_pin(&router, json!({ "new": PIN })).await.status,
        StatusCode::NO_CONTENT
    );

    let file = std::fs::read_to_string(&path).unwrap();
    assert!(!file.contains(PIN));
    let stored: Value = serde_json::from_str(&file).unwrap();
    assert_eq!(stored["schema_version"], 1);
    assert_eq!(stored["algorithm"], "argon2id");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let restarted = start(no_sign_in().with_simulated_phones(MemoryLink::new())).await;
    let restarted = restarted.with_pin_store(JsonPinFile::new(&path)).unwrap();
    let router = restarted.router();
    assert_eq!(get(&router, "/api/v1/pairing").await.body["pin_set"], true);
    assert_eq!(
        open(&router, json!({ "role": "member", "pin": WRONG_PIN }))
            .await
            .error(),
        "pin_wrong"
    );
    assert_eq!(
        open(&router, json!({ "role": "member", "pin": PIN }))
            .await
            .status,
        StatusCode::OK
    );

    // The PIN may be the first file of a new data folder.
    let fresh = dir.join("new-folder").join("settings-pin.json");
    let first_run = start(no_sign_in()).await;
    let first_run = first_run.with_pin_store(JsonPinFile::new(&fresh)).unwrap();
    assert_eq!(
        set_pin(&first_run.router(), json!({ "new": PIN }))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert!(fresh.is_file());

    // A store that cannot save changes nothing and leaks no details.
    struct Full;

    impl PinStore for Full {
        fn load(&self) -> anyhow::Result<Option<PinRecord>> {
            Ok(None)
        }

        fn save(&self, _record: &PinRecord) -> anyhow::Result<()> {
            anyhow::bail!("no space left on /data/vesta")
        }
    }

    let full = start(no_sign_in()).await.with_pin_store(Full).unwrap();
    let failed = set_pin(&full.router(), json!({ "new": PIN })).await;
    assert_eq!(failed.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(failed.body, json!({ "error": "save_failed" }));
    assert_eq!(
        get(&full.router(), "/api/v1/pairing").await.body["pin_set"],
        false
    );

    // A file this Hub cannot read stops it from starting unprotected.
    std::fs::write(&path, "{}").unwrap();
    let unreadable = start(no_sign_in())
        .await
        .with_pin_store(JsonPinFile::new(&path));
    assert!(unreadable.is_err());
    assert!(
        start(no_sign_in())
            .await
            .with_pin_store(MemoryPinStore::default())
            .is_ok()
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

// ---------------------------------------------------------------------------
// Without a link, and with one that fails
// ---------------------------------------------------------------------------

#[tokio::test]
async fn without_a_link_phones_cannot_be_added() {
    let hub = start(no_sign_in()).await;
    let router = hub.router();

    let pairing = get(&router, "/api/v1/pairing").await;
    assert_eq!(pairing.status, StatusCode::OK);
    assert_eq!(
        pairing.body,
        json!({ "pin_set": false, "available": false })
    );
    assert_eq!(
        get(&router, "/api/v1/phones").await.body,
        json!({ "phones": [] })
    );

    for reply in [
        open(&router, guest_for_an_hour()).await,
        open(&router, json!({ "role": "member", "pin": PIN })).await,
        call_json(
            &router,
            Method::PATCH,
            "/api/v1/phones/phone-1",
            json!({ "name": "X" }),
        )
        .await,
        call(&router, Method::DELETE, "/api/v1/phones/phone-1").await,
    ] {
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(reply.body, json!({ "error": "unavailable" }));
    }
    // Nothing to close, and the PIN does not depend on the link.
    assert_eq!(
        call(&router, Method::DELETE, "/api/v1/pairing")
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        set_pin(&router, json!({ "new": PIN })).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(get(&router, "/api/v1/pairing").await.body["pin_set"], true);

    // The routes that play a phone are not there.
    for path in ["/api/v1/dev/phone-joined", "/api/v1/dev/code-reused"] {
        assert_eq!(
            call(&router, Method::POST, path).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
}

/// A link that refuses everything with `error`, and says what it is told to.
struct Scripted {
    error: LinkError,
    events: broadcast::Sender<LinkEvent>,
}

impl Scripted {
    fn new(error: LinkError) -> Arc<Self> {
        Arc::new(Self {
            error,
            events: broadcast::channel(8).0,
        })
    }
}

#[async_trait]
impl PhoneLink for Scripted {
    async fn phones(&self) -> Vec<Phone> {
        Vec::new()
    }

    async fn open_window(&self, _grant: PairingGrant) -> Result<PairingTicket, LinkError> {
        Err(self.error.clone())
    }

    async fn window(&self) -> Option<PairingTicket> {
        None
    }

    async fn close_window(&self) {}

    async fn rename_phone(&self, _id: &str, _name: &str) -> Result<Phone, LinkError> {
        Err(self.error.clone())
    }

    async fn remove_phone(&self, _id: &str) -> Result<(), LinkError> {
        Err(self.error.clone())
    }

    fn subscribe(&self) -> broadcast::Receiver<LinkEvent> {
        self.events.subscribe()
    }
}

async fn hub_with(link: Arc<Scripted>) -> Hub {
    start(HubOptions {
        phone_link: Some(link),
        ..no_sign_in()
    })
    .await
}

#[tokio::test]
async fn what_the_link_refuses_becomes_a_plain_error() {
    for (error, status, code) in [
        (
            LinkError::UnknownPhone,
            StatusCode::NOT_FOUND,
            "unknown_phone",
        ),
        (
            LinkError::InvalidName,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_name",
        ),
        (
            LinkError::InvalidGrant,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_grant",
        ),
        (
            LinkError::Storage,
            StatusCode::INTERNAL_SERVER_ERROR,
            "save_failed",
        ),
        (
            LinkError::Unavailable,
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
        ),
    ] {
        let hub = hub_with(Scripted::new(error.clone())).await;
        let router = hub.router();
        assert_eq!(
            get(&router, "/api/v1/pairing").await.body["available"],
            true
        );
        for reply in [
            open(&router, guest_for_an_hour()).await,
            call_json(
                &router,
                Method::PATCH,
                "/api/v1/phones/p",
                json!({ "name": "X" }),
            )
            .await,
            call(&router, Method::DELETE, "/api/v1/phones/p").await,
        ] {
            assert_eq!(reply.status, status, "{error:?}");
            assert_eq!(reply.body, json!({ "error": code }), "{error:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// Sign-in
// ---------------------------------------------------------------------------

#[tokio::test]
async fn every_route_needs_the_session() {
    let hub = start(HubOptions {
        phone_link: Some(Arc::new(MemoryLink::new())),
        ..HubOptions::default()
    })
    .await;
    let router = hub.router();
    for (method, path) in [
        (Method::GET, "/api/v1/phones"),
        (Method::PATCH, "/api/v1/phones/phone-1"),
        (Method::DELETE, "/api/v1/phones/phone-1"),
        (Method::GET, "/api/v1/pairing"),
        (Method::POST, "/api/v1/pairing"),
        (Method::DELETE, "/api/v1/pairing"),
        (Method::PUT, "/api/v1/settings-pin"),
    ] {
        let request = Request::builder()
            .method(method.clone())
            .uri(path)
            .header("host", "127.0.0.1:8080")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "role": "guest", "new": PIN }).to_string(),
            ))
            .unwrap();
        let reply = send(&router, request).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{method} {path}");
        assert!(reply.text.is_empty(), "{method} {path}: no details");
    }

    // With the panel's session they answer.
    let code = hub.login_codes().unwrap().issue().unwrap();
    let signed_in = send(
        &router,
        Request::builder()
            .uri(code.login_path())
            .header("host", "127.0.0.1:8080")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let cookie = signed_in.headers["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap();
    let request = Request::builder()
        .uri("/api/v1/pairing")
        .header("host", "127.0.0.1:8080")
        .header("cookie", cookie)
        .body(Body::empty())
        .unwrap();
    let reply = send(&router, request).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body, json!({ "pin_set": false, "available": true }));
}

#[tokio::test]
async fn playing_a_phone_is_for_development_only() {
    // With sign-in on, a Hub refuses to start with the dev routes.
    let refused = Hub::start(
        &HubConfig::from_json(HOME).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &Registry::builtin(),
        HubOptions::default().with_simulated_phones(MemoryLink::new()),
    )
    .await;
    assert!(refused.is_err_and(|error| error.to_string().contains("development")));

    let (hub, link) = dev_hub().await;
    let router = hub.router();
    for path in ["/api/v1/dev/phone-joined", "/api/v1/dev/code-reused"] {
        let reply = call(&router, Method::POST, path).await;
        assert_eq!(reply.status, StatusCode::CONFLICT, "{path}");
        assert_eq!(reply.body, json!({ "error": "no_window" }), "{path}");
    }

    assert_eq!(
        open(&router, guest_for_an_hour()).await.status,
        StatusCode::OK
    );
    let joined = call(&router, Method::POST, "/api/v1/dev/phone-joined").await;
    assert_eq!(joined.status, StatusCode::OK, "{}", joined.text);
    assert_eq!(joined.body["name"], "New phone");
    assert_eq!(joined.body["role"], "guest");
    let named = call_json(
        &router,
        Method::POST,
        "/api/v1/dev/phone-joined",
        json!({ "name": "Sam" }),
    )
    .await;
    assert_eq!(named.body["name"], "Sam");
    assert_eq!(link.phones().await.len(), 2);
    let reused = call(&router, Method::POST, "/api/v1/dev/code-reused").await;
    assert_eq!(reused.status, StatusCode::NO_CONTENT);
}

// ---------------------------------------------------------------------------
// WebSocket
// ---------------------------------------------------------------------------

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn serve(hub: Hub) -> SocketAddr {
    let listener = bind_loopback("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(hub.serve(listener, std::future::pending()));
    addr
}

async fn connect(addr: SocketAddr) -> Ws {
    let (mut ws, _) = connect_async(format!("ws://{addr}/api/v1/ws"))
        .await
        .unwrap();
    let first = next_json(&mut ws).await;
    assert_eq!(first["type"], "snapshot");
    ws
}

async fn next_json(ws: &mut Ws) -> Value {
    loop {
        let frame = timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("no message within 5 s")
            .expect("connection closed")
            .unwrap();
        if let Message::Text(text) = frame {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

/// Skips device updates until the next message about phones.
async fn next_about_phones(ws: &mut Ws) -> Value {
    loop {
        let message = next_json(ws).await;
        if matches!(
            message["type"].as_str(),
            Some("phones_changed" | "pairing_alert")
        ) {
            return message;
        }
    }
}

#[tokio::test]
async fn admins_hear_about_phones_as_it_happens() {
    let (hub, link) = dev_hub().await;
    let router = hub.router();
    let addr = serve(hub).await;
    let mut panel = connect(addr).await;
    let mut admin_phone = connect(addr).await;

    assert_eq!(
        open(&router, guest_for_an_hour()).await.status,
        StatusCode::OK
    );
    let secret = link.window().await.unwrap().link;
    let joined = call_json(
        &router,
        Method::POST,
        "/api/v1/dev/phone-joined",
        json!({ "name": "Visitor" }),
    )
    .await;
    for ws in [&mut panel, &mut admin_phone] {
        let added = next_about_phones(ws).await;
        assert_eq!(
            added,
            json!({ "type": "phones_changed", "added": joined.body })
        );
        assert!(!added.to_string().contains(&secret));
    }

    assert_eq!(
        call(&router, Method::POST, "/api/v1/dev/code-reused")
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        next_about_phones(&mut panel).await,
        json!({ "type": "pairing_alert", "kind": "code_reused", "phone": joined.body })
    );

    let path = format!("/api/v1/phones/{}", joined.body["id"].as_str().unwrap());
    assert_eq!(
        call_json(&router, Method::PATCH, &path, json!({ "name": "Guest" }))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        next_about_phones(&mut panel).await,
        json!({ "type": "phones_changed" })
    );
    assert_eq!(
        call(&router, Method::DELETE, &path).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        next_about_phones(&mut panel).await,
        json!({ "type": "phones_changed" })
    );

    // The phone that used the code is gone: the alert names nobody.
    assert!(link.reuse_code());
    assert_eq!(
        next_about_phones(&mut panel).await,
        json!({ "type": "pairing_alert", "kind": "code_reused" })
    );
}

#[tokio::test]
async fn a_window_that_closes_by_itself_is_announced() {
    let link = Scripted::new(LinkError::Unavailable);
    let hub = hub_with(Arc::clone(&link)).await;
    let addr = serve(hub).await;
    let mut panel = connect(addr).await;
    link.events.send(LinkEvent::WindowClosed).unwrap();
    assert_eq!(
        next_about_phones(&mut panel).await,
        json!({ "type": "pairing_alert", "kind": "window_closed" })
    );
}

#[tokio::test]
async fn a_session_that_falls_behind_is_told_to_reload_the_list() {
    let (hub, link) = dev_hub().await;
    let router = hub.router();
    let addr = serve(hub).await;
    let mut panel = connect(addr).await;
    assert_eq!(
        open(&router, guest_for_an_hour()).await.status,
        StatusCode::OK
    );

    // More than the link buffers, without letting the session run.
    for n in 0..100 {
        link.join(&format!("Phone {n}")).unwrap();
    }
    let first = next_about_phones(&mut panel).await;
    assert_eq!(
        first,
        json!({ "type": "phones_changed" }),
        "a bare reload, not a missed phone"
    );
    let next = next_about_phones(&mut panel).await;
    assert!(
        next["added"]["name"]
            .as_str()
            .unwrap()
            .starts_with("Phone "),
        "{next}"
    );
}

#[tokio::test]
async fn a_hub_without_a_link_says_nothing_about_phones() {
    let hub = start(no_sign_in()).await;
    let addr = serve(hub).await;
    let mut panel = connect(addr).await;
    let quiet = timeout(Duration::from_millis(200), next_about_phones(&mut panel)).await;
    assert!(quiet.is_err());
}

// ---------------------------------------------------------------------------
// Secrets
// ---------------------------------------------------------------------------

#[tokio::test]
async fn no_answer_and_no_log_line_carries_the_link_or_a_pin() {
    let (hub, link) = dev_hub().await;
    let router = hub.router();
    let addr = serve(hub).await;
    let mut panel = connect(addr).await;
    let mut answers = Vec::new();

    answers.push(set_pin(&router, json!({ "new": PIN })).await);
    answers.push(set_pin(&router, json!({ "current": WRONG_PIN, "new": OTHER_PIN })).await);
    answers.push(set_pin(&router, json!({ "current": PIN, "new": OTHER_PIN })).await);
    answers.push(set_pin(&router, json!({ "current": OTHER_PIN, "new": PIN })).await);
    // Malformed on purpose: a parse error must not quote the PIN either.
    answers.push(set_pin(&router, json!({ "new": PIN.parse::<u64>().unwrap() })).await);
    answers.push(open(&router, json!({ "role": "member", "pin": [PIN] })).await);
    let broken = request(Method::POST, "/api/v1/pairing")
        .header("content-type", "application/json")
        .body(Body::from(format!(
            "{{ \"role\": \"member\", \"pin\": \"{PIN}\" oops"
        )))
        .unwrap();
    answers.push(send(&router, broken).await);
    for _ in 0..6 {
        answers.push(open(&router, json!({ "role": "member", "pin": WRONG_PIN })).await);
    }
    answers.push(get(&router, "/api/v1/pairing").await);
    assert_eq!(answers.last().unwrap().body["pin_set"], true);
    assert!(answers.last().unwrap().body["pin_retry_at"].is_string());

    let mut links = Vec::new();
    answers.push(open(&router, guest_for_an_hour()).await);
    links.push(link.window().await.unwrap().link);
    answers.push(get(&router, "/api/v1/pairing").await);
    answers.push(call(&router, Method::POST, "/api/v1/dev/phone-joined").await);
    answers.push(call(&router, Method::POST, "/api/v1/dev/code-reused").await);
    answers.push(get(&router, "/api/v1/phones").await);
    answers.push(call(&router, Method::DELETE, "/api/v1/pairing").await);
    answers.push(open(&router, guest_for_an_hour()).await);
    links.push(link.window().await.unwrap().link);
    let mut heard = vec![next_about_phones(&mut panel).await.to_string()];
    heard.push(next_about_phones(&mut panel).await.to_string());

    assert_ne!(links[0], links[1]);
    let mut secrets: Vec<String> = [PIN, WRONG_PIN, OTHER_PIN].map(str::to_owned).into();
    for link in &links {
        let (address, payload) = link.split_once('#').unwrap();
        secrets.push(payload.to_owned());
        secrets.push(address.to_owned());
    }
    let logged = logged();
    assert!(
        logged.contains("a wrong settings PIN was entered"),
        "the logs are captured"
    );
    assert!(logged.contains("a settings PIN was chosen") && logged.contains("showing a code"));
    for secret in &secrets {
        assert!(!logged.contains(secret.as_str()), "a secret was logged");
        for answer in &answers {
            assert!(
                !answer.text.contains(secret.as_str()),
                "{} {}",
                answer.status,
                answer.text
            );
            assert!(!format!("{:?}", answer.headers).contains(secret.as_str()));
        }
        for message in &heard {
            assert!(!message.contains(secret.as_str()), "{message}");
        }
    }
}
