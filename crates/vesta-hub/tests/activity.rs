//! The home's activity end to end (`docs/architecture/activity.md`): a
//! made-up home whose doorbell rings by itself, phones of each role on the
//! in-memory link, and the panel signed in on loopback.

// Integration-test crate: helpers outside #[test] fns may panic too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use futures_util::StreamExt;
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::io::DuplexStream;
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;
use vesta_core::{Dashboard, HubConfig, Phone, PhoneRole, Timestamp};
use vesta_hub::{Hub, HubOptions, MemoryLink, Registry};

const HOME: &str = r#"{
  "schema_version": 1,
  "home_name": "Test Home",
  "devices": [
    { "id": "front_doorbell", "name": "Front door", "driver": "sim",
      "config": { "model": "doorbell", "ring_every_sec": 1 } },
    { "id": "living_room_light", "name": "Living Room Light", "driver": "sim",
      "config": { "model": "light", "latency_ms": 10 } }
  ]
}"#;

const DASHBOARD: &str = r#"{
  "schema_version": 1,
  "theme": { "preset": "default", "auto_dark_mode": true, "touch_scale": "large" },
  "kiosk": { "screensaver_timeout_sec": 120, "wake_on": [] },
  "pages": [{ "id": "home", "title": "Home", "grid_columns": 4, "widgets": [] }]
}"#;

const PANEL_ORIGIN: &str = "http://127.0.0.1:8080";
const ADMIN: &str = "phone-admin";
const MEMBER: &str = "phone-member";
const GUEST: &str = "phone-guest";

fn phone(id: &str, role: PhoneRole) -> Phone {
    Phone {
        id: id.to_owned(),
        name: id.to_owned(),
        role,
        added_at: Timestamp::now(),
        expires_at: None,
        last_seen_at: None,
        connected: false,
        invited_by: None,
        let_in_by: None,
    }
}

struct Home {
    hub: Hub,
    link: MemoryLink,
    cookie: String,
}

async fn start(notices_file: Option<PathBuf>) -> Home {
    let link = MemoryLink::with_phones(vec![
        phone(ADMIN, PhoneRole::Admin),
        phone(MEMBER, PhoneRole::Member),
        phone(GUEST, PhoneRole::Guest),
    ]);
    let hub = Hub::start(
        &HubConfig::from_json(HOME).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &Registry::builtin(),
        HubOptions {
            phone_link: Some(std::sync::Arc::new(link.clone())),
            allowed_origins: vec![PANEL_ORIGIN.to_owned()],
            notices_file,
            ..HubOptions::default()
        },
    )
    .await
    .unwrap();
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
    Home { hub, link, cookie }
}

#[derive(Debug)]
struct Reply {
    status: StatusCode,
    json: Value,
    cache_control: Option<String>,
}

async fn reply(response: axum::response::Response) -> Reply {
    let status = response.status();
    let cache_control = response
        .headers()
        .get(axum::http::header::CACHE_CONTROL)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    Reply {
        status,
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        cache_control,
    }
}

impl Home {
    async fn panel(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, "127.0.0.1:8080")
            .header(ORIGIN, PANEL_ORIGIN)
            .header(COOKIE, &self.cookie);
        let body = match body {
            Some(value) => {
                request = request.header(CONTENT_TYPE, "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        reply(
            self.hub
                .router()
                .oneshot(request.body(body).unwrap())
                .await
                .unwrap(),
        )
        .await
    }

    async fn phone(&self, id: &str, method: Method, path: &str, body: Option<Value>) -> Reply {
        let io = self
            .link
            .open_stream(id)
            .expect("the link refused the stream");
        let (mut sender, connection): (SendRequest<Body>, _) =
            http1::handshake(TokioIo::new(io)).await.unwrap();
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, "phone.invalid");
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
        .unwrap()
        .unwrap();
        reply(response.map(Body::new)).await
    }

    /// The activity as phone `id` sees it, once it holds a ring.
    async fn ring_for(&self, id: &str) -> Value {
        for _ in 0..100 {
            let page = self.phone(id, Method::GET, "/api/v1/activity", None).await;
            assert_eq!(page.status, StatusCode::OK, "{page:?}");
            if let Some(ring) = items(&page).into_iter().find(|item| item["kind"] == "ring") {
                return ring;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no ring within 5 s");
    }
}

fn items(page: &Reply) -> Vec<Value> {
    page.json["items"].as_array().cloned().unwrap_or_default()
}

fn kinds(page: &Reply) -> Vec<String> {
    items(page)
        .iter()
        .map(|item| item["kind"].as_str().unwrap().to_owned())
        .collect()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vesta-activity-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Waits until the Hub has written `file` with `wanted` in it.
async fn written(file: &Path, wanted: impl Fn(&str) -> bool) {
    for _ in 0..200 {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        if wanted(&text) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{} was not written in time", file.display());
}

/// A ring is in the list for admins, members and the panel, named as the
/// household knows the doorbell, never with anything about the hardware;
/// a guest is refused.
#[tokio::test]
async fn a_ring_is_in_the_list() {
    let home = start(None).await;
    let ring = home.ring_for(ADMIN).await;
    assert_eq!(ring["weight"], "now");
    assert_eq!(ring["thing"]["device"], "front_doorbell");
    assert_eq!(ring["thing"]["name"], "Front door");
    let text = ring.to_string();
    assert!(!text.contains("sim"), "no driver: {text}");
    assert!(!text.contains("ring_every_sec"), "no driver config: {text}");

    home.ring_for(MEMBER).await;
    let panel = home.panel(Method::GET, "/api/v1/activity", None).await;
    assert_eq!(panel.status, StatusCode::OK);
    assert!(kinds(&panel).contains(&"ring".to_owned()));
    assert_eq!(
        panel.json["items"][0]["thing"]["name"], "Front door",
        "{panel:?}"
    );

    for path in [
        "/api/v1/activity",
        &format!("/api/v1/activity/{}", ring["id"].as_str().unwrap()),
    ] {
        let guest = home.phone(GUEST, Method::GET, path, None).await;
        assert_eq!(guest.status, StatusCode::FORBIDDEN);
        assert_eq!(guest.json["error"], "not_allowed");
    }
    let guest = home
        .phone(
            GUEST,
            Method::POST,
            "/api/v1/activity/seen",
            Some(json!({})),
        )
        .await;
    assert_eq!(guest.status, StatusCode::FORBIDDEN);

    // One item by id; one this viewer may not see is not there.
    let id = ring["id"].as_str().unwrap();
    let one = home
        .phone(MEMBER, Method::GET, &format!("/api/v1/activity/{id}"), None)
        .await;
    assert_eq!(one.status, StatusCode::OK);
    assert_eq!(one.json["kind"], "ring");
    let none = home
        .phone(MEMBER, Method::GET, "/api/v1/activity/not-an-item", None)
        .await;
    assert_eq!(
        (none.status, none.json["error"].as_str()),
        (StatusCode::NOT_FOUND, Some("unknown_item"))
    );
    let bad = home
        .phone(ADMIN, Method::GET, "/api/v1/activity?limit=0", None)
        .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);
    let marked = home
        .phone(
            MEMBER,
            Method::POST,
            "/api/v1/activity/seen",
            Some(json!({})),
        )
        .await;
    assert_eq!(marked.status, StatusCode::NO_CONTENT);
    // Every answer of these routes is nobody's cache, refusals included.
    for answer in [&panel, &one, &none, &bad, &marked] {
        assert_eq!(
            answer.cache_control.as_deref(),
            Some("no-store"),
            "{answer:?}"
        );
    }
}

/// Today's notices are in the same list, for admins only; the old route
/// answers as it always has.
#[tokio::test]
async fn notices_are_in_the_same_list_for_admins_only() {
    let home = start(None).await;
    home.link
        .tell_used_away(phone("phone-away", PhoneRole::Member));
    let mut admin = Reply {
        status: StatusCode::OK,
        json: Value::Null,
        cache_control: None,
    };
    for _ in 0..100 {
        admin = home
            .phone(ADMIN, Method::GET, "/api/v1/activity?kinds=notice", None)
            .await;
        if !items(&admin).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let notice = &items(&admin)[0];
    assert_eq!(notice["notice"]["kind"], "used_away");
    assert_eq!(notice["notice"]["phone"]["name"], "phone-away");
    assert_eq!(notice["weight"], "worth_knowing");

    let member = home
        .phone(MEMBER, Method::GET, "/api/v1/activity?kinds=notice", None)
        .await;
    assert_eq!(member.status, StatusCode::OK);
    assert!(items(&member).is_empty());
    let one = home
        .phone(
            MEMBER,
            Method::GET,
            &format!("/api/v1/activity/{}", notice["id"].as_str().unwrap()),
            None,
        )
        .await;
    assert_eq!(one.status, StatusCode::NOT_FOUND);

    // The old route: same id, same shape, admins only.
    let old = home
        .phone(ADMIN, Method::GET, "/api/v1/notices", None)
        .await;
    assert_eq!(old.status, StatusCode::OK);
    assert_eq!(old.json["notices"].as_array().unwrap().len(), 1);
    assert_eq!(old.json["notices"][0]["id"], notice["id"]);
    assert_eq!(old.json["notices"][0]["kind"], "used_away");
    assert_eq!(old.json["notices"][0]["seen"], false);
    let refused = home
        .phone(MEMBER, Method::GET, "/api/v1/notices", None)
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);

    // Marked on the old route: seen in the new list too, for that viewer.
    let seen = home
        .phone(ADMIN, Method::POST, "/api/v1/notices/seen", Some(json!({})))
        .await;
    assert_eq!(seen.status, StatusCode::NO_CONTENT);
    let admin = home
        .phone(ADMIN, Method::GET, "/api/v1/activity?kinds=notice", None)
        .await;
    assert_eq!(items(&admin)[0]["seen"], true);
    let panel = home
        .panel(Method::GET, "/api/v1/activity?kinds=notice", None)
        .await;
    assert_eq!(items(&panel)[0]["seen"], false);
}

/// A WebSocket that reads past the snapshot.
struct Socket {
    ws: WebSocketStream<DuplexStream>,
}

impl Socket {
    async fn open(link: &MemoryLink, id: &str) -> Self {
        let io = link.open_stream(id).expect("the link refused the stream");
        let (ws, _) = tokio_tungstenite::client_async("ws://phone.invalid/api/v1/ws", io)
            .await
            .unwrap();
        Self { ws }
    }

    /// Every `activity` message within `within`.
    async fn activity_within(&mut self, within: Duration) -> Vec<Value> {
        let deadline = tokio::time::Instant::now() + within;
        let mut found = Vec::new();
        while let Ok(Some(Ok(frame))) = tokio::time::timeout_at(deadline, self.ws.next()).await {
            if let Message::Text(text) = frame {
                let value: Value = serde_json::from_str(&text).unwrap();
                if value["type"] == "activity" {
                    found.push(value);
                }
            }
        }
        found
    }
}

/// Members hear of the rings live; guests hear nothing of the activity;
/// a member never hears of a notice.
#[tokio::test]
async fn the_household_hears_of_it_live() {
    let home = start(None).await;
    let mut member = Socket::open(&home.link, MEMBER).await;
    let mut guest = Socket::open(&home.link, GUEST).await;
    home.link
        .tell_used_away(phone("phone-away", PhoneRole::Member));
    let heard = member.activity_within(Duration::from_millis(2500)).await;
    assert!(!heard.is_empty());
    for message in &heard {
        let change = message["change"].as_str().unwrap();
        assert!(["added", "changed"].contains(&change), "{message}");
        assert_eq!(message["item"]["kind"], "ring", "never a notice: {message}");
        assert!(message["unseen"].as_u64().unwrap() >= 1);
    }
    assert!(
        guest
            .activity_within(Duration::from_millis(500))
            .await
            .is_empty()
    );
}

/// Kept across a restart, `0600`, with each viewer's own marks: seen for
/// the admin who marked it, not for the member. `notices.json` from an
/// earlier version is moved in.
#[tokio::test]
async fn it_survives_a_restart_with_each_viewers_marks() {
    let dir = scratch("restart");
    let notices_file = dir.join(vesta_hub::NOTICES_FILE);
    let activity_file = dir.join("activity.json");
    std::fs::write(
        &notices_file,
        json!({
            "schema_version": 1,
            "notices": [{
                "id": "from-before",
                "kind": "invitations_lost",
                "at": Timestamp::now().to_string(),
                "seen_by": [{ "viewer": "phone", "id": ADMIN }]
            }]
        })
        .to_string(),
    )
    .unwrap();
    let home = start(Some(notices_file.clone())).await;
    let ring = home.ring_for(ADMIN).await;
    let id = ring["id"].as_str().unwrap().to_owned();
    let seen = home
        .phone(
            ADMIN,
            Method::POST,
            "/api/v1/activity/seen",
            Some(json!({ "ids": [id] })),
        )
        .await;
    assert_eq!(seen.status, StatusCode::NO_CONTENT);
    // Written a moment later, and `notices.json` gone once it is.
    written(&activity_file, |text| {
        let Ok(file) = serde_json::from_str::<Value>(text) else {
            return false;
        };
        let marked = file["items"].as_array().unwrap().iter().any(|item| {
            item["id"] == id.as_str()
                && item["seen_by"] == json!([{ "viewer": "phone", "id": ADMIN }])
        });
        marked && !notices_file.exists()
    })
    .await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&activity_file)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    drop(home);

    let home = start(Some(notices_file.clone())).await;
    let at = |page: &Reply| -> Value {
        items(page)
            .into_iter()
            .find(|item| item["id"] == id.as_str())
            .expect("the ring from before")
    };
    let admin = home
        .phone(ADMIN, Method::GET, "/api/v1/activity", None)
        .await;
    assert_eq!(at(&admin)["seen"], true);
    let member = home
        .phone(MEMBER, Method::GET, "/api/v1/activity", None)
        .await;
    assert_eq!(at(&member)["seen"], false);
    let panel = home.panel(Method::GET, "/api/v1/activity", None).await;
    assert_eq!(at(&panel)["seen"], false);

    let old = home
        .phone(ADMIN, Method::GET, "/api/v1/notices", None)
        .await;
    assert_eq!(old.json["notices"][0]["id"], "from-before");
    assert_eq!(
        old.json["notices"][0]["seen"], true,
        "the admin's mark from before"
    );
    let old = home.panel(Method::GET, "/api/v1/notices", None).await;
    assert_eq!(old.json["notices"][0]["seen"], false);
    let _ = std::fs::remove_dir_all(&dir);
}
