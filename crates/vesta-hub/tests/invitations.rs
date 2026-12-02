//! Invitations and notices through the Hub (`docs/architecture/invitations.md`,
//! step 2), against the simulated link: every role against every route,
//! the settings PIN before the number, the link only in the answer to the
//! admin who made it, the notices each viewer keeps, and "Remove them
//! too?". The real link's own side is tested in `vesta-link`.
//!
//! Callers: admin phones (two of them), a member and a guest through the
//! link, and the panel signed in on the loopback listener.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use futures_util::StreamExt;
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;
use vesta_core::{Dashboard, HubConfig, Phone, PhoneRole, Timestamp};
use vesta_hub::{Hub, HubOptions, MemoryLink, MemoryPinStore, Registry};

const HOME: &str = r#"{ "schema_version": 1, "home_name": "Test Home", "devices": [] }"#;
const DASHBOARD: &str = r#"{
  "schema_version": 1,
  "theme": { "preset": "default", "auto_dark_mode": true, "touch_scale": "large" },
  "kiosk": { "screensaver_timeout_sec": 120, "wake_on": [] },
  "pages": [{ "id": "home", "title": "Home", "grid_columns": 4, "widgets": [] }]
}"#;

const ADMIN: &str = "phone-admin";
const ADMIN2: &str = "phone-admin-2";
const MEMBER: &str = "phone-member";
const GUEST: &str = "phone-guest";
const PIN: &str = "73519264";
const PANEL_ORIGIN: &str = "http://127.0.0.1:8080";

fn phone(id: &str, role: PhoneRole) -> Phone {
    Phone {
        id: id.to_owned(),
        name: id.to_owned(),
        role,
        added_at: Timestamp::now(),
        expires_at: (role == PhoneRole::Guest).then(|| in_hours(1)),
        last_seen_at: None,
        connected: false,
        invited_by: None,
        let_in_by: None,
    }
}

fn in_hours(hours: u64) -> Timestamp {
    Timestamp::now()
        .checked_add(Duration::from_secs(hours * 3600))
        .unwrap()
}

struct Home {
    hub: Hub,
    link: MemoryLink,
    cookie: String,
}

/// A home that can be used away from home, with a settings PIN chosen at
/// the panel; invitations on unless `invitations` is false.
async fn home(invitations: bool, notices_file: Option<std::path::PathBuf>) -> Home {
    let link = MemoryLink::with_phones(vec![
        phone(ADMIN, PhoneRole::Admin),
        phone(ADMIN2, PhoneRole::Admin),
        phone(MEMBER, PhoneRole::Member),
        phone(GUEST, PhoneRole::Guest),
    ]);
    link.offer_away(true);
    let options = HubOptions {
        phone_link: Some(std::sync::Arc::new(link.clone())),
        allowed_origins: vec![PANEL_ORIGIN.to_owned()],
        invitations,
        notices_file,
        ..HubOptions::default()
    };
    let hub = Hub::start(
        &HubConfig::from_json(HOME).unwrap(),
        Dashboard::from_json(DASHBOARD).unwrap(),
        &Registry::builtin(),
        options,
    )
    .await
    .unwrap()
    .with_pin_store(MemoryPinStore::cleared());
    let cookie = panel_cookie(&hub).await;
    let home = Home { hub, link, cookie };
    let chosen = home
        .panel(
            Method::PUT,
            "/api/v1/settings-pin",
            Some(json!({ "new": PIN })),
        )
        .await;
    assert_eq!(chosen.status, StatusCode::NO_CONTENT);
    home
}

async fn panel_cookie(hub: &Hub) -> String {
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
    signed_in.headers()[SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

#[derive(Debug)]
struct Reply {
    status: StatusCode,
    json: Value,
}

impl Reply {
    fn error(&self) -> &str {
        self.json["error"].as_str().unwrap_or("")
    }
}

impl Home {
    /// A request from the panel, signed in on the loopback listener.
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
        let response = self
            .hub
            .router()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        reply(response.status(), response.into_body()).await
    }

    /// A request from the phone `id`, through its link.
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
        timeout(Duration::from_secs(5), sender.ready())
            .await
            .unwrap()
            .unwrap();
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
        reply(response.status(), Body::new(response.into_body())).await
    }

    /// Makes an invitation for a member from the phone `by`.
    async fn invite_from(&self, by: &str) -> Value {
        let made = self
            .phone(
                by,
                Method::POST,
                "/api/v1/invitations",
                Some(json!({ "name": "Sam", "role": "member", "pin": PIN })),
            )
            .await;
        assert_eq!(made.status, StatusCode::CREATED, "{made:?}");
        made.json
    }
}

async fn reply(status: StatusCode, body: Body) -> Reply {
    let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    Reply {
        status,
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

fn wrong_number(right: &str) -> String {
    let wrong = (right.parse::<u32>().unwrap() + 1) % 1_000_000;
    format!("{wrong:06}")
}

/// Until the household may use them (the step that changes rule 8), every
/// invitation route answers that they are off, whoever asks; the notices
/// are there either way.
#[tokio::test]
async fn invitations_are_off_until_turned_on() {
    let home = home(false, None).await;
    for (method, path) in [
        (Method::GET, "/api/v1/invitations"),
        (Method::POST, "/api/v1/invitations"),
        (Method::DELETE, "/api/v1/invitations/invitation-1"),
        (Method::POST, "/api/v1/invitations/invitation-1/let-in"),
        (Method::POST, "/api/v1/invitations/invitation-1/refuse"),
    ] {
        let body = Some(json!({ "name": "Sam", "role": "member", "pin": PIN, "number": "123456" }));
        let from_phone = home.phone(ADMIN, method.clone(), path, body.clone()).await;
        assert_eq!(from_phone.status, StatusCode::NOT_FOUND, "{method} {path}");
        assert_eq!(from_phone.error(), "invitations_off");
        let at_panel = home.panel(method.clone(), path, body).await;
        assert_eq!(at_panel.error(), "invitations_off", "{method} {path}");
    }
    let notices = home.panel(Method::GET, "/api/v1/notices", None).await;
    assert_eq!(notices.status, StatusCode::OK);
    assert!(
        home.link.answer("invitation-1").is_none(),
        "nothing was made"
    );
}

/// Members and guests reach none of it.
#[tokio::test]
async fn only_admins_reach_invitations_and_notices() {
    let home = home(true, None).await;
    for id in [MEMBER, GUEST] {
        for (method, path) in [
            (Method::GET, "/api/v1/invitations"),
            (Method::POST, "/api/v1/invitations"),
            (Method::DELETE, "/api/v1/invitations/x"),
            (Method::POST, "/api/v1/invitations/x/let-in"),
            (Method::POST, "/api/v1/invitations/x/refuse"),
            (Method::GET, "/api/v1/notices"),
            (Method::POST, "/api/v1/notices/seen"),
        ] {
            let reply = home
                .phone(id, method.clone(), path, Some(json!({ "pin": PIN })))
                .await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{id} {method} {path}");
            assert_eq!(reply.error(), "not_allowed", "{id} {method} {path}");
        }
    }
}

/// Making an invitation takes the settings PIN, always (a short guest
/// too), on the panel and on a phone. What can be refused without it is
/// refused first and never costs a guess. The link is in the answer to the
/// admin who made it and nowhere else.
#[tokio::test]
async fn making_an_invitation_takes_the_pin_always() {
    let home = home(true, None).await;
    let post = |body: Value| home.phone(ADMIN, Method::POST, "/api/v1/invitations", Some(body));

    // No PIN, a wrong one: refused, and a wrong one counts as a guess.
    let none = post(json!({ "name": "Sam", "role": "member" })).await;
    assert_eq!(
        (none.status, none.error()),
        (StatusCode::FORBIDDEN, "pin_required")
    );
    let guest_tonight = json!({ "name": "Sam", "role": "guest", "guest_until": in_hours(3) });
    let short_guest = post(guest_tonight.clone()).await;
    assert_eq!(short_guest.error(), "pin_required", "a short guest too");
    let wrong = post(json!({ "name": "Sam", "role": "member", "pin": "11112222" })).await;
    assert_eq!(wrong.error(), "pin_wrong");

    // Refused before the PIN: never an admin, a guest for at most 31 days,
    // a name that can be shown. Many of them, a wrong PIN each time, and
    // the PIN still works at once: none was counted.
    for (body, code) in [
        (json!({ "name": "Sam", "role": "admin" }), "invalid_grant"),
        (json!({ "name": "Sam", "role": "guest" }), "invalid_grant"),
        (
            json!({ "name": "Sam", "role": "guest", "guest_until": in_hours(32 * 24) }),
            "invalid_grant",
        ),
        (
            json!({ "name": "\u{200b}", "role": "member" }),
            "invalid_name",
        ),
    ] {
        for _ in 0..3 {
            let mut body = body.clone();
            body["pin"] = json!("11112222");
            let refused = post(body).await;
            assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(refused.error(), code);
        }
    }

    // With the PIN, from a phone: the link once, in this answer.
    let made = home.invite_from(ADMIN).await;
    let link = made["link"].as_str().unwrap().to_owned();
    assert!(link.starts_with("https://"));
    assert_eq!(
        made["invitation"]["by"],
        json!({ "by": "phone", "id": ADMIN })
    );
    assert_eq!(made["invitation"]["state"], json!({ "state": "open" }));
    // At the panel too, and a guest.
    let mut body = guest_tonight;
    body["pin"] = json!(PIN);
    let at_panel = home
        .panel(Method::POST, "/api/v1/invitations", Some(body))
        .await;
    assert_eq!(at_panel.status, StatusCode::CREATED, "{at_panel:?}");
    assert_eq!(at_panel.json["invitation"]["by"], json!({ "by": "panel" }));

    // Nowhere else: not in the list, not in the notices.
    for reply in [
        home.panel(Method::GET, "/api/v1/invitations", None).await,
        home.panel(Method::GET, "/api/v1/notices", None).await,
        home.phone(ADMIN2, Method::GET, "/api/v1/notices", None)
            .await,
    ] {
        assert!(!reply.json.to_string().contains(&link), "{reply:?}");
    }
    let list = home.panel(Method::GET, "/api/v1/invitations", None).await;
    assert_eq!(list.json["invitations"].as_array().unwrap().len(), 2);
}

/// Letting a phone in: the PIN first, then the number. A wrong PIN never
/// reaches the number, a number that is not six digits never costs a
/// guess, three wrong numbers end it, and the right one lets that phone in
/// as one of the home's, invited from the admin's phone.
#[tokio::test]
async fn letting_in_takes_the_pin_then_the_number() {
    let home = home(true, None).await;
    let made = home.invite_from(ADMIN).await;
    let id = made["invitation"]["id"].as_str().unwrap().to_owned();
    let path = format!("/api/v1/invitations/{id}/let-in");
    let let_in = |pin: &str, number: &str| {
        home.phone(
            ADMIN2,
            Method::POST,
            &path,
            Some(json!({ "pin": pin, "number": number })),
        )
    };

    // Nobody answered yet: nothing to let in, no PIN asked.
    let early = let_in("11112222", "123456").await;
    assert_eq!(
        (early.status, early.error()),
        (StatusCode::CONFLICT, "not_answered")
    );

    let number = home.link.answer(&id).unwrap();
    // Not a number: refused before the PIN, never counted, as often as
    // anyone likes.
    for _ in 0..8 {
        let bad = let_in("11112222", "12-34").await;
        assert_eq!(bad.error(), "number_invalid");
    }
    // A wrong PIN: refused, and the number is never looked at.
    for _ in 0..3 {
        let wrong_pin = let_in("11112222", &wrong_number(&number)).await;
        assert_eq!(wrong_pin.error(), "pin_wrong");
    }
    // The PIN, then two wrong numbers.
    for left in [2, 1] {
        let wrong = let_in(PIN, &wrong_number(&number)).await;
        assert_eq!(
            wrong.json,
            json!({ "result": "wrong_number", "tries_left": left })
        );
    }
    // The right one, spaced as it is read out.
    let spaced = format!("{} {}", &number[..3], &number[3..]);
    let right = let_in(PIN, &spaced).await;
    assert_eq!(right.json["result"], "let_in", "{right:?}");
    let phone_id = right.json["phone"]["id"].as_str().unwrap().to_owned();
    assert_eq!(right.json["phone"]["role"], "member");
    assert_eq!(
        right.json["phone"]["invited_by"],
        json!({ "by": "phone", "id": ADMIN })
    );
    // Decided: nothing more to type.
    let again = let_in(PIN, &number).await;
    assert_eq!(again.error(), "invitation_decided");
    // In the list of phones, invited from the admin's phone.
    let phones = home.panel(Method::GET, "/api/v1/phones", None).await;
    let listed = phones.json["phones"]
        .as_array()
        .unwrap()
        .iter()
        .find(|phone| phone["id"] == phone_id.as_str())
        .unwrap()
        .clone();
    assert_eq!(listed["invited_by"], json!({ "by": "phone", "id": ADMIN }));
}

/// Three wrong numbers and that phone is not let in; refusing and
/// cancelling need no PIN.
#[tokio::test]
async fn three_wrong_numbers_and_refusing_and_cancelling() {
    let home = home(true, None).await;
    let made = home.invite_from(ADMIN).await;
    let id = made["invitation"]["id"].as_str().unwrap().to_owned();
    let number = home.link.answer(&id).unwrap();
    let path = format!("/api/v1/invitations/{id}/let-in");
    let body = json!({ "pin": PIN, "number": wrong_number(&number) });
    for expected in [
        json!({ "result": "wrong_number", "tries_left": 2 }),
        json!({ "result": "wrong_number", "tries_left": 1 }),
        json!({ "result": "not_let_in" }),
    ] {
        let reply = home.panel(Method::POST, &path, Some(body.clone())).await;
        assert_eq!(reply.json, expected);
    }
    let late = home
        .panel(
            Method::POST,
            &path,
            Some(json!({ "pin": PIN, "number": number })),
        )
        .await;
    assert_eq!(late.error(), "invitation_decided");

    // Refused without a PIN.
    let made = home.invite_from(ADMIN).await;
    let id = made["invitation"]["id"].as_str().unwrap().to_owned();
    home.link.answer(&id).unwrap();
    let refused = home
        .phone(
            ADMIN2,
            Method::POST,
            &format!("/api/v1/invitations/{id}/refuse"),
            None,
        )
        .await;
    assert_eq!(refused.status, StatusCode::NO_CONTENT);
    // Cancelled without a PIN; then gone.
    let made = home.invite_from(ADMIN).await;
    let id = made["invitation"]["id"].as_str().unwrap().to_owned();
    let cancel = format!("/api/v1/invitations/{id}");
    assert_eq!(
        home.phone(ADMIN2, Method::DELETE, &cancel, None)
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    let gone = home.phone(ADMIN2, Method::DELETE, &cancel, None).await;
    assert_eq!(
        (gone.status, gone.error()),
        (StatusCode::NOT_FOUND, "unknown_invitation")
    );
}

/// Each viewer has its own "seen": an admin phone marking everything seen
/// (a thief's, say) hides nothing from the panel or another admin phone,
/// and no route removes a notice. Kept in `activity.json` across a restart.
#[tokio::test]
async fn a_notice_stays_until_each_viewer_has_seen_it() {
    let dir = std::env::temp_dir().join(format!("vesta-notices-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(vesta_hub::NOTICES_FILE);
    let _ = std::fs::remove_file(&file);
    let home = home(true, Some(file.clone())).await;
    let made = home.invite_from(ADMIN).await;
    let id = made["invitation"]["id"].as_str().unwrap().to_owned();
    let number = home.link.answer(&id).unwrap();
    assert!(home.link.answer(&id).is_none(), "a second phone tries");
    home.panel(
        Method::POST,
        &format!("/api/v1/invitations/{id}/let-in"),
        Some(json!({ "pin": PIN, "number": number })),
    )
    .await;

    let kinds = |reply: &Reply| -> Vec<String> {
        reply.json["notices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|notice| notice["kind"].as_str().unwrap().to_owned())
            .collect()
    };
    let unseen = |reply: &Reply| -> usize {
        reply.json["notices"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|notice| notice["seen"] == false)
            .count()
    };
    // Kept by a task of the Hub's as the link tells it: a moment later.
    let mut at_panel = home.panel(Method::GET, "/api/v1/notices", None).await;
    for _ in 0..50 {
        if kinds(&at_panel).len() == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        at_panel = home.panel(Method::GET, "/api/v1/notices", None).await;
    }
    assert_eq!(
        kinds(&at_panel),
        [
            "invitation_let_in",
            "invitation_tried_again",
            "invitation_answered",
            "invitation_made"
        ]
    );
    assert_eq!(
        at_panel.json["notices"][3]["by"],
        json!({ "by": "phone", "id": ADMIN })
    );
    assert_eq!(at_panel.json["notices"][0]["invitation"]["name"], "Sam");

    // The thief's phone clears its own.
    let cleared = home
        .phone(ADMIN, Method::POST, "/api/v1/notices/seen", None)
        .await;
    assert_eq!(cleared.status, StatusCode::NO_CONTENT);
    assert_eq!(
        unseen(
            &home
                .phone(ADMIN, Method::GET, "/api/v1/notices", None)
                .await
        ),
        0
    );
    // Nobody else's.
    assert_eq!(
        unseen(
            &home
                .phone(ADMIN2, Method::GET, "/api/v1/notices", None)
                .await
        ),
        4
    );
    assert_eq!(
        unseen(&home.panel(Method::GET, "/api/v1/notices", None).await),
        4
    );
    // The panel marks one; the rest stay unseen there.
    let first = at_panel.json["notices"][0]["id"].clone();
    home.panel(
        Method::POST,
        "/api/v1/notices/seen",
        Some(json!({ "ids": [first] })),
    )
    .await;
    assert_eq!(
        unseen(&home.panel(Method::GET, "/api/v1/notices", None).await),
        3
    );
    // No route removes one.
    let delete = home.panel(Method::DELETE, "/api/v1/notices", None).await;
    assert_eq!(delete.status, StatusCode::METHOD_NOT_ALLOWED);

    // Across a restart, with each viewer's marks: written by the Hub a
    // moment after each change.
    let activity = dir.join("activity.json");
    for _ in 0..100 {
        let text = std::fs::read_to_string(&activity).unwrap_or_default();
        if text.matches(r#""viewer":"panel""#).count() == 1
            && text.matches(r#""viewer":"phone""#).count() == 4
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(home);
    let home = Home {
        hub: Hub::start(
            &HubConfig::from_json(HOME).unwrap(),
            Dashboard::from_json(DASHBOARD).unwrap(),
            &Registry::builtin(),
            HubOptions {
                phone_link: Some(std::sync::Arc::new(MemoryLink::new())),
                allowed_origins: vec![PANEL_ORIGIN.to_owned()],
                notices_file: Some(file.clone()),
                ..HubOptions::default()
            },
        )
        .await
        .unwrap(),
        link: MemoryLink::new(),
        cookie: String::new(),
    };
    let cookie = panel_cookie(&home.hub).await;
    let home = Home { cookie, ..home };
    assert_eq!(
        unseen(&home.panel(Method::GET, "/api/v1/notices", None).await),
        3
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Admins hear about an invitation live, as a `pairing_alert` naming it;
/// members and guests do not.
#[tokio::test]
async fn admins_hear_about_invitations_live() {
    let home = home(true, None).await;
    let mut admin = Socket::open(&home.link, ADMIN2).await;
    let mut member = Socket::open(&home.link, MEMBER).await;
    let made = home.invite_from(ADMIN).await;
    let id = made["invitation"]["id"].as_str().unwrap().to_owned();
    home.link.answer(&id).unwrap();
    let alerts = admin.alerts_within(Duration::from_millis(700)).await;
    let kinds: Vec<&str> = alerts.iter().map(|a| a["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["invitation_made", "invitation_answered"]);
    assert_eq!(alerts[1]["invitation"], json!({ "id": id, "name": "Sam" }));
    assert!(!alerts.iter().any(|a| a.to_string().contains("https://")));
    assert!(
        member
            .alerts_within(Duration::from_millis(300))
            .await
            .is_empty()
    );
}

/// "Remove them too?": removing a phone that invited others removes them
/// as well when asked, with the PIN since one of them lives here; its
/// open invitations end with it either way.
#[tokio::test]
async fn removing_a_phone_can_remove_those_it_invited() {
    let home = home(true, None).await;
    let made = home.invite_from(ADMIN).await;
    let id = made["invitation"]["id"].as_str().unwrap().to_owned();
    let number = home.link.answer(&id).unwrap();
    let right = home
        .panel(
            Method::POST,
            &format!("/api/v1/invitations/{id}/let-in"),
            Some(json!({ "pin": PIN, "number": number })),
        )
        .await;
    let invited = right.json["phone"]["id"].as_str().unwrap().to_owned();
    let still_open = home.invite_from(ADMIN).await;
    let still_open = still_open["invitation"]["id"].as_str().unwrap().to_owned();

    let path = format!("/api/v1/phones/{ADMIN}");
    let without_pin = home
        .panel(Method::DELETE, &path, Some(json!({ "invited_too": true })))
        .await;
    assert_eq!(without_pin.error(), "pin_required");
    let removed = home
        .panel(
            Method::DELETE,
            &path,
            Some(json!({ "invited_too": true, "pin": PIN })),
        )
        .await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{removed:?}");
    let phones = home.panel(Method::GET, "/api/v1/phones", None).await;
    let ids: Vec<&str> = phones.json["phones"]
        .as_array()
        .unwrap()
        .iter()
        .map(|phone| phone["id"].as_str().unwrap())
        .collect();
    assert!(
        !ids.contains(&ADMIN) && !ids.contains(&invited.as_str()),
        "{ids:?}"
    );
    let list = home.panel(Method::GET, "/api/v1/invitations", None).await;
    assert!(
        !list.json.to_string().contains(&still_open),
        "cancelled with it"
    );
}

/// A WebSocket from a phone, through its link.
struct Socket {
    ws: tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
}

impl Socket {
    async fn open(link: &MemoryLink, id: &str) -> Self {
        let io = link.open_stream(id).expect("the link refused the stream");
        let (ws, response) = tokio_tungstenite::client_async("ws://phone.invalid/api/v1/ws", io)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        Self { ws }
    }

    /// The `pairing_alert`s that arrive within `wait`.
    async fn alerts_within(&mut self, wait: Duration) -> Vec<Value> {
        let mut alerts = Vec::new();
        let until = tokio::time::Instant::now() + wait;
        while let Ok(Some(Ok(frame))) = tokio::time::timeout_at(until, self.ws.next()).await {
            if let Message::Text(text) = frame {
                let value: Value = serde_json::from_str(&text).unwrap();
                if value["type"] == "pairing_alert" {
                    alerts.push(value);
                }
            }
        }
        alerts
    }
}

/// Who acted is kept: who let a phone in (on the phone and in the
/// notice), who refused, who cancelled. "Remove them too?" also takes the
/// phones a phone let in, not only those it invited.
#[tokio::test]
async fn who_acted_is_kept() {
    let home = home(true, None).await;
    let made = home
        .panel(
            Method::POST,
            "/api/v1/invitations",
            Some(json!({ "name": "Sam", "role": "member", "pin": PIN })),
        )
        .await;
    let id = made.json["invitation"]["id"].as_str().unwrap().to_owned();
    let number = home.link.answer(&id).unwrap();
    let right = home
        .phone(
            ADMIN,
            Method::POST,
            &format!("/api/v1/invitations/{id}/let-in"),
            Some(json!({ "pin": PIN, "number": number })),
        )
        .await;
    let phone_id = right.json["phone"]["id"].as_str().unwrap().to_owned();
    assert_eq!(right.json["phone"]["invited_by"], json!({ "by": "panel" }));
    assert_eq!(
        right.json["phone"]["let_in_by"],
        json!({ "by": "phone", "id": ADMIN })
    );

    let refused = home.invite_from(ADMIN2).await;
    let refused = refused["invitation"]["id"].as_str().unwrap().to_owned();
    home.link.answer(&refused).unwrap();
    home.phone(
        ADMIN,
        Method::POST,
        &format!("/api/v1/invitations/{refused}/refuse"),
        None,
    )
    .await;
    let cancelled = home.invite_from(ADMIN2).await;
    let cancelled = cancelled["invitation"]["id"].as_str().unwrap().to_owned();
    home.phone(
        ADMIN,
        Method::DELETE,
        &format!("/api/v1/invitations/{cancelled}"),
        None,
    )
    .await;

    let by_admin = json!({ "by": "phone", "id": ADMIN });
    let mut notices = Value::Null;
    for _ in 0..50 {
        notices = home.panel(Method::GET, "/api/v1/notices", None).await.json;
        if notices["notices"].as_array().unwrap().len() >= 7 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let by_kind = |kind: &str| -> Vec<Value> {
        notices["notices"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|notice| notice["kind"] == kind)
            .map(|notice| notice["by"].clone())
            .collect()
    };
    assert_eq!(
        by_kind("invitation_let_in"),
        std::slice::from_ref(&by_admin)
    );
    assert_eq!(
        by_kind("invitation_not_let_in"),
        std::slice::from_ref(&by_admin)
    );
    assert_eq!(
        by_kind("invitation_cancelled"),
        std::slice::from_ref(&by_admin)
    );

    // The phone ADMIN let in goes with ADMIN, though the panel invited it.
    let removed = home
        .panel(
            Method::DELETE,
            &format!("/api/v1/phones/{ADMIN}"),
            Some(json!({ "invited_too": true, "pin": PIN })),
        )
        .await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
    let phones = home.panel(Method::GET, "/api/v1/phones", None).await;
    assert!(!phones.json.to_string().contains(&phone_id));
}
