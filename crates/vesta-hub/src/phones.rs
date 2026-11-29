//! "Add a phone": the list of paired phones, the pairing window and the
//! settings PIN, for admins only.
//!
//! | Route | Answer |
//! |---|---|
//! | `GET /api/v1/phones` | `PhoneList` |
//! | `PATCH /api/v1/phones/{id}` | `Phone` · `404 unknown_phone` · `422 invalid_name` |
//! | `DELETE /api/v1/phones/{id}` | `204` · `404 unknown_phone` |
//! | `GET /api/v1/pairing` | `PairingStatus` |
//! | `POST /api/v1/pairing` | `PairingStatus` with the window · `403 pin_not_set`, `pin_required`, `pin_wrong` · `429 pin_locked` · `422 invalid_grant` · `503 unavailable` |
//! | `DELETE /api/v1/pairing` | `204` |
//! | `PUT /api/v1/settings-pin` | `204` · `403 pin_wrong` · `422 pin_invalid` · `429 pin_locked` |
//!
//! Everything else is `403 not_allowed` (not an admin), `415 json_required`,
//! `400 invalid_json`, `413`, or `500` with `save_failed` / `internal_error`.
//!
//! The Hub only sees the link as an `Arc<dyn PhoneLink>`
//! ([`crate::HubOptions::phone_link`]). Without one, the list is empty,
//! `GET /pairing` says `available: false`, and adding, renaming and
//! removing answer `503 unavailable`.
//!
//! **What a person at the panel can do.** The panel's session is an admin,
//! and anyone in the room can touch it. Without the settings PIN that
//! person can add a guest whose access ends within
//! [`MAX_GUEST_STAY_WITHOUT_PIN`], rename and remove phones, and see the
//! list. Adding someone who lives here, or a guest who stays longer, needs
//! the PIN on every window. Until a PIN has been chosen, whoever is at the
//! panel can choose it: the first-run flow should ask for it.
//!
//! **Secrets.** The pairing link leaves this module only as the QR code of
//! the open window; it is never serialized as text, logged or put in an
//! error. Request bodies may hold a PIN, so parse errors never quote them
//! and answers are `Cache-Control: no-store`.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::header::{CACHE_CONTROL, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::broadcast;
use vesta_core::{
    LinkError, LinkEvent, MAX_PHONE_NAME_CHARS, OpenPairing, PairingAlert, PairingAlertKind,
    PairingGrant, PairingStatus, PairingTicket, PairingWindow, PhoneLink, PhoneList, PhoneRole,
    PhoneUpdate, PhonesChanged, ServerMessage, SetPin, Timestamp,
};

use crate::auth::{Identity, Role};
use crate::dashboard::{error, is_json};
use crate::memory_link::MemoryLink;
use crate::pin::{PinError, Pins};
use crate::qr::qr_matrix;

/// Largest accepted body: these are a name, a role and a PIN.
const MAX_BODY_BYTES: usize = 4 * 1024;
/// Ids are opaque and short; anything longer names no phone.
const MAX_PHONE_ID_BYTES: usize = 128;
/// The longest stay someone at the panel can give a guest without the
/// settings PIN. "A visitor may add a guest" must not mean "for ever".
pub const MAX_GUEST_STAY_WITHOUT_PIN: Duration = Duration::from_secs(31 * 24 * 60 * 60);

/// What the phone routes and WebSocket sessions share.
pub(crate) struct Phones {
    link: Option<Arc<dyn PhoneLink>>,
    pub(crate) pins: Pins,
    /// Development only: the link the `/api/v1/dev/*` routes act on.
    simulated: Option<MemoryLink>,
}

impl Phones {
    pub(crate) fn new(link: Option<Arc<dyn PhoneLink>>, simulated: Option<MemoryLink>) -> Self {
        Self {
            link,
            pins: Pins::default(),
            simulated,
        }
    }

    /// What admins hear about phones; `None` without a link.
    pub(crate) fn subscribe(&self) -> Option<broadcast::Receiver<LinkEvent>> {
        self.link.as_ref().map(|link| link.subscribe())
    }

    fn status(&self, window: Option<PairingWindow>) -> PairingStatus {
        PairingStatus {
            window,
            pin_set: self.pins.is_set(),
            pin_retry_at: self.pins.retry_at(),
            available: self.link.is_some(),
        }
    }
}

/// The WebSocket message for something the link reported.
pub(crate) fn message_for(event: LinkEvent) -> ServerMessage {
    match event {
        LinkEvent::PhoneAdded(phone) => PhonesChanged { added: Some(phone) }.into(),
        LinkEvent::PhonesChanged => PhonesChanged::default().into(),
        LinkEvent::CodeReused { first } => PairingAlert {
            kind: PairingAlertKind::CodeReused,
            phone: first,
        }
        .into(),
        LinkEvent::WindowClosed => PairingAlert {
            kind: PairingAlertKind::WindowClosed,
            phone: None,
        }
        .into(),
    }
}

/// What a session that missed link events is told: reload the list.
pub(crate) fn resync_message() -> ServerMessage {
    PhonesChanged::default().into()
}

/// The routes of the module docs. With a simulated link, also the routes
/// that play a phone's part on it (see [`crate::HubOptions`]).
pub(crate) fn routes<S>(phones: Arc<Phones>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let dev = phones.simulated.is_some();
    let mut router = Router::new()
        .route("/api/v1/phones", get(list))
        .route("/api/v1/phones/{id}", patch(rename).delete(remove))
        .route(
            "/api/v1/pairing",
            get(pairing).post(open_pairing).delete(close_pairing),
        )
        .route("/api/v1/settings-pin", put(set_pin));
    if dev {
        router = router
            .route("/api/v1/dev/phone-joined", post(dev_phone_joined))
            .route("/api/v1/dev/code-reused", post(dev_code_reused));
    }
    router
        .route_layer(middleware::from_fn(admins_only))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(phones)
}

/// Phones and pairing are settings: admins only. The role comes from the
/// identity the auth layer attached to this request; without one (which
/// the auth layer never lets through) the answer is the same.
async fn admins_only(request: Request, next: Next) -> Response {
    let admin = request
        .extensions()
        .get::<Identity>()
        .is_some_and(|identity| identity.role == Role::Admin);
    if !admin {
        return error(StatusCode::FORBIDDEN, "not_allowed", None);
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A refusal that is only a status and a code: never a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Refusal(StatusCode, &'static str);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        error(self.0, self.1, None)
    }
}

/// A JSON body. Errors never carry serde's message: it can quote the
/// offending value, and that value may be a PIN. `invalid` is the route's
/// code for JSON that is not what the route takes.
fn body<T: DeserializeOwned>(
    headers: &HeaderMap,
    bytes: &[u8],
    invalid: &'static str,
) -> Result<T, Refusal> {
    if !is_json(headers) {
        return Err(Refusal(StatusCode::UNSUPPORTED_MEDIA_TYPE, "json_required"));
    }
    serde_json::from_slice(bytes).map_err(|parse| {
        if parse.is_data() {
            Refusal(StatusCode::UNPROCESSABLE_ENTITY, invalid)
        } else {
            Refusal(StatusCode::BAD_REQUEST, "invalid_json")
        }
    })
}

fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "unavailable", None)
}

fn unknown_phone() -> Response {
    error(StatusCode::NOT_FOUND, "unknown_phone", None)
}

fn link_error(link_error: LinkError) -> Response {
    match link_error {
        LinkError::UnknownPhone => unknown_phone(),
        LinkError::InvalidName => error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name", None),
        LinkError::InvalidGrant => error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_grant", None),
        // The link logged why.
        LinkError::Storage => error(StatusCode::INTERNAL_SERVER_ERROR, "save_failed", None),
        LinkError::Unavailable => unavailable(),
    }
}

fn pin_error(pin_error: PinError) -> Response {
    match pin_error {
        PinError::NotSet => error(StatusCode::FORBIDDEN, "pin_not_set", None),
        PinError::Wrong => {
            tracing::info!("a wrong settings PIN was entered");
            error(StatusCode::FORBIDDEN, "pin_wrong", None)
        }
        PinError::Locked { retry_after } => {
            let mut response = error(StatusCode::TOO_MANY_REQUESTS, "pin_locked", None);
            // Whole seconds, rounded up: never "try now" while locked.
            let seconds = retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0);
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from(seconds));
            response
        }
        PinError::Invalid => error(StatusCode::UNPROCESSABLE_ENTITY, "pin_invalid", None),
        PinError::Failed(failure) => {
            tracing::error!(error = %format!("{failure:#}"), "could not check or save the settings PIN");
            error(StatusCode::INTERNAL_SERVER_ERROR, "save_failed", None)
        }
    }
}

fn usable_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_PHONE_ID_BYTES
}

/// `GET /api/v1/phones`.
async fn list(State(phones): State<Arc<Phones>>) -> Json<PhoneList> {
    let phones = match &phones.link {
        Some(link) => link.phones().await,
        None => Vec::new(),
    };
    Json(PhoneList { phones })
}

/// `PATCH /api/v1/phones/{id}`.
async fn rename(
    State(phones): State<Arc<Phones>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let update: PhoneUpdate = match body(&headers, &bytes, "invalid_name") {
        Ok(update) => update,
        Err(refused) => return refused.into_response(),
    };
    let Some(link) = &phones.link else {
        return unavailable();
    };
    if !usable_id(&id) {
        return unknown_phone();
    }
    let Some(name) = update.name else {
        // Nothing to change: answer with the phone as it is.
        let phone = link.phones().await.into_iter().find(|phone| phone.id == id);
        return phone.map_or_else(unknown_phone, |phone| Json(phone).into_response());
    };
    let name = name.trim();
    let valid = !name.is_empty()
        && name.chars().count() <= MAX_PHONE_NAME_CHARS
        && !name.chars().any(char::is_control);
    if !valid {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name", None);
    }
    match link.rename_phone(&id, name).await {
        Ok(phone) => Json(phone).into_response(),
        Err(refused) => link_error(refused),
    }
}

/// `DELETE /api/v1/phones/{id}`.
async fn remove(State(phones): State<Arc<Phones>>, Path(id): Path<String>) -> Response {
    let Some(link) = &phones.link else {
        return unavailable();
    };
    if !usable_id(&id) {
        return unknown_phone();
    }
    match link.remove_phone(&id).await {
        Ok(()) => {
            tracing::info!("a phone was removed from this home");
            StatusCode::NO_CONTENT.into_response()
        }
        Err(refused) => link_error(refused),
    }
}

/// The window as the panel shows it. The link goes in, a QR code comes out.
fn window_of(ticket: &PairingTicket) -> Result<PairingWindow, Refusal> {
    let qr = qr_matrix(&ticket.link).map_err(|_| {
        tracing::error!("the pairing link does not fit in a QR code");
        Refusal(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
    })?;
    Ok(PairingWindow {
        role: ticket.grant.role,
        guest_until: ticket.grant.guest_until,
        qr,
        rotates_at: ticket.rotates_at,
        closes_at: ticket.closes_at,
    })
}

/// `GET /api/v1/pairing`.
async fn pairing(State(phones): State<Arc<Phones>>) -> Response {
    let ticket = match &phones.link {
        Some(link) => link.window().await,
        None => None,
    };
    match ticket.as_ref().map(window_of).transpose() {
        Ok(window) => Json(phones.status(window)).into_response(),
        Err(failed) => failed.into_response(),
    }
}

/// Whether opening a window for `grant` takes the settings PIN: always,
/// except for a guest whose stay ends soon. (Approval on an admin's own
/// phone instead of the PIN arrives with `vesta-link` v1.1.)
fn needs_pin(grant: &PairingGrant, now: Timestamp) -> bool {
    let latest = now
        .checked_add(MAX_GUEST_STAY_WITHOUT_PIN)
        .unwrap_or(Timestamp::MAX);
    match (grant.role, grant.guest_until) {
        (PhoneRole::Guest, Some(until)) => until > latest,
        _ => true,
    }
}

/// `POST /api/v1/pairing`.
async fn open_pairing(
    State(phones): State<Arc<Phones>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let request: OpenPairing = match body(&headers, &bytes, "invalid_grant") {
        Ok(request) => request,
        Err(refused) => return refused.into_response(),
    };
    let Some(link) = &phones.link else {
        return unavailable();
    };
    let now = Timestamp::now();
    let grant = match (request.role, request.guest_until) {
        (PhoneRole::Guest, Some(until)) if until > now => request.grant(),
        (PhoneRole::Guest, _) => {
            return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_grant", None);
        }
        (role, _) => PairingGrant {
            role,
            guest_until: None,
        },
    };
    if needs_pin(&grant, now) {
        if !phones.pins.is_set() {
            return error(StatusCode::FORBIDDEN, "pin_not_set", None);
        }
        let Some(pin) = request.pin.as_deref() else {
            return error(StatusCode::FORBIDDEN, "pin_required", None);
        };
        if let Err(refused) = phones.pins.check(pin).await {
            return pin_error(refused);
        }
    }
    let ticket = match link.open_window(grant).await {
        Ok(ticket) => ticket,
        Err(refused) => return link_error(refused),
    };
    tracing::info!(role = ?grant.role, "showing a code to add a phone");
    match window_of(&ticket) {
        Ok(window) => Json(phones.status(Some(window))).into_response(),
        Err(failed) => {
            // Nobody can scan a code that cannot be drawn.
            link.close_window().await;
            failed.into_response()
        }
    }
}

/// `DELETE /api/v1/pairing`: the "Add a phone" screen was left.
async fn close_pairing(State(phones): State<Arc<Phones>>) -> StatusCode {
    if let Some(link) = &phones.link {
        link.close_window().await;
    }
    StatusCode::NO_CONTENT
}

/// `PUT /api/v1/settings-pin`.
async fn set_pin(State(phones): State<Arc<Phones>>, headers: HeaderMap, bytes: Bytes) -> Response {
    let request: SetPin = match body(&headers, &bytes, "pin_invalid") {
        Ok(request) => request,
        Err(refused) => return refused.into_response(),
    };
    let pins = &phones.pins;
    let first = !pins.is_set();
    match pins.set(request.current.as_deref(), &request.new).await {
        Ok(()) => {
            if first {
                tracing::info!("a settings PIN was chosen");
            } else {
                tracing::info!("the settings PIN was changed");
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(refused) => pin_error(refused),
    }
}

/// `POST /api/v1/dev/phone-joined` body: all optional.
#[derive(Deserialize, Default)]
struct DevJoin {
    #[serde(default)]
    name: Option<String>,
}

/// `POST /api/v1/dev/phone-joined`: a phone scans the code on screen.
/// `200 Phone`, or `409 no_window` when no code is being shown.
async fn dev_phone_joined(State(phones): State<Arc<Phones>>, bytes: Bytes) -> Response {
    let Some(link) = &phones.simulated else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let join: DevJoin = if bytes.is_empty() {
        DevJoin::default()
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(join) => join,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid_json", None),
        }
    };
    match link.join(join.name.as_deref().unwrap_or("New phone")) {
        Some(phone) => Json(phone).into_response(),
        None => error(StatusCode::CONFLICT, "no_window", None),
    }
}

/// `POST /api/v1/dev/code-reused`: a second phone presents the code a
/// phone already used. `204`, or `409 no_window`.
async fn dev_code_reused(State(phones): State<Arc<Phones>>) -> Response {
    let Some(link) = &phones.simulated else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if link.reuse_code() {
        StatusCode::NO_CONTENT.into_response()
    } else {
        error(StatusCode::CONFLICT, "no_window", None)
    }
}

#[cfg(test)]
mod tests {
    use axum::Extension;
    use axum::body::Body;
    use axum::http::Method;
    use tower::ServiceExt;

    use super::*;
    use crate::auth::IdentityKind;

    #[test]
    fn only_short_guest_stays_skip_the_pin() {
        let now = Timestamp::now();
        let guest = |stay: Duration| PairingGrant {
            role: PhoneRole::Guest,
            guest_until: now.checked_add(stay).ok(),
        };
        let day = Duration::from_secs(24 * 60 * 60);
        assert!(!needs_pin(&guest(Duration::from_secs(60)), now));
        assert!(!needs_pin(&guest(7 * day), now));
        assert!(!needs_pin(&guest(31 * day), now));
        assert!(needs_pin(&guest(31 * day + Duration::from_secs(1)), now));
        assert!(needs_pin(&guest(3650 * day), now));
        for role in [PhoneRole::Member, PhoneRole::Admin] {
            let grant = PairingGrant {
                role,
                guest_until: None,
            };
            assert!(needs_pin(&grant, now), "{role:?}");
        }
        // A guest without an end is not a short stay (and is refused anyway).
        let endless = PairingGrant {
            role: PhoneRole::Guest,
            guest_until: None,
        };
        assert!(needs_pin(&endless, now));
    }

    #[test]
    fn every_link_event_has_a_message() {
        let json = |event| serde_json::to_value(message_for(event)).unwrap();
        assert_eq!(
            json(LinkEvent::PhonesChanged),
            serde_json::json!({ "type": "phones_changed" })
        );
        assert_eq!(
            json(LinkEvent::WindowClosed),
            serde_json::json!({ "type": "pairing_alert", "kind": "window_closed" })
        );
        assert_eq!(
            json(LinkEvent::CodeReused { first: None }),
            serde_json::json!({ "type": "pairing_alert", "kind": "code_reused" })
        );
        assert_eq!(
            serde_json::to_value(resync_message()).unwrap(),
            serde_json::json!({ "type": "phones_changed" })
        );
    }

    /// The phone routes as a caller with `role` reaches them. Sessions
    /// only make admins today; paired phones will bring the other roles.
    fn router_as(role: Role) -> Router {
        let link = MemoryLink::new();
        let phones = Arc::new(Phones::new(Some(Arc::new(link.clone())), Some(link)));
        routes::<()>(phones).layer(Extension(Identity {
            kind: IdentityKind::LocalPanel,
            role,
        }))
    }

    #[tokio::test]
    async fn members_and_guests_are_refused_everywhere() {
        let calls = [
            (Method::GET, "/api/v1/phones"),
            (Method::PATCH, "/api/v1/phones/phone-1"),
            (Method::DELETE, "/api/v1/phones/phone-1"),
            (Method::GET, "/api/v1/pairing"),
            (Method::POST, "/api/v1/pairing"),
            (Method::DELETE, "/api/v1/pairing"),
            (Method::PUT, "/api/v1/settings-pin"),
            (Method::POST, "/api/v1/dev/phone-joined"),
            (Method::POST, "/api/v1/dev/code-reused"),
        ];
        for role in [Role::Member, Role::Guest] {
            let router = router_as(role);
            for (method, path) in &calls {
                let request = axum::http::Request::builder()
                    .method(method)
                    .uri(*path)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{ "role": "guest", "new": "1234", "name": "x" }"#,
                    ))
                    .unwrap();
                let response = router.clone().oneshot(request).await.unwrap();
                assert_eq!(
                    response.status(),
                    StatusCode::FORBIDDEN,
                    "{role:?} {method} {path}"
                );
                let bytes = axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .unwrap();
                assert_eq!(
                    bytes.as_ref(),
                    br#"{"error":"not_allowed"}"#,
                    "{role:?} {method} {path}"
                );
            }
        }

        // The same calls reach the handlers for an admin.
        let router = router_as(Role::Admin);
        let request = axum::http::Request::builder()
            .uri("/api/v1/phones")
            .body(Body::empty())
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
    }

    #[tokio::test]
    async fn a_request_without_an_identity_is_refused() {
        let router: Router = routes(Arc::new(Phones::new(None, None)));
        let request = axum::http::Request::builder()
            .uri("/api/v1/pairing")
            .body(Body::empty())
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
}
