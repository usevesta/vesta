//! "Add a phone": the list of paired phones, the pairing window and the
//! settings PIN, for admins only.
//!
//! | Route | Answer |
//! |---|---|
//! | `GET /api/v1/phones` | `PhoneList` |
//! | `PATCH /api/v1/phones/{id}` | `PhoneUpdate` → `Phone` · `404 unknown_phone` · `422 invalid_name` · the PIN's refusals |
//! | `DELETE /api/v1/phones/{id}` | optional `RemovePhone` → `204` · `404 unknown_phone` · the PIN's refusals. With `invited_too`, also every phone it invited ("Remove them too?"); the PIN if any of them is not a guest |
//! | `GET /api/v1/pairing` | `PairingStatus` |
//! | `POST /api/v1/pairing` | `PairingStatus` with the window · the PIN's refusals · `422 invalid_grant` · `503 unavailable` |
//! | `DELETE /api/v1/pairing` | `204` |
//! | `PUT /api/v1/settings-pin` | `204` · `403 pin_panel_only` (from a phone: the PIN is changed only at the panel, the owner's decision 4) · `403 pin_wrong`, `pin_unknown` · `422 pin_invalid` · `429 pin_locked` |
//!
//! The PIN's refusals: `403 pin_not_set` (none chosen yet), `pin_required`
//! (none sent), `pin_wrong`, `pin_unknown` (this Hub cannot check it, see
//! `pin.rs`) · `422 pin_invalid` (not 4 to 8 digits; not counted as a
//! guess) · `429 pin_locked` with `Retry-After` in seconds.
//!
//! Everything else is `403 not_allowed` (not an admin), `415 json_required`,
//! `400 invalid_json`, `413 too_large`, or `500` with `save_failed` /
//! `internal_error`. An id that cannot be read names no phone:
//! `404 unknown_phone`.
//!
//! The Hub only sees the link as an `Arc<dyn PhoneLink>`
//! ([`crate::HubOptions::phone_link`]). Without one, the list is empty,
//! `GET /pairing` says `available: false`, and adding, renaming and
//! removing answer `503 unavailable`.
//!
//! **What a person at the panel can do.** The panel's session is an admin,
//! and anyone in the room can touch it. Without the settings PIN that
//! person can add a guest whose access ends within
//! [`MAX_GUEST_STAY_WITHOUT_PIN`], rename and remove guests, and see the
//! list. Adding someone who lives here, or a guest who stays longer, needs
//! the PIN on every window; so does renaming or removing anyone who is not
//! a guest. The PIN travels in the JSON body, never in a URL. (Today every
//! caller is held to this, admin phones included once they reach these
//! routes.)
//!
//! A home without phones of people who live here has no PIN until someone
//! at the panel chooses one: that is the installer's first step, and every
//! admin is told when it happens (and when it changes). A home that has
//! such phones but no PIN this Hub can use fails closed (`pin_unknown`): no
//! new PIN can be chosen from the panel, see `pin.rs`.
//!
//! **Secrets.** The pairing link leaves this module only as the QR code of
//! the open window; it is never serialized as text, logged or put in an
//! error. Request bodies may hold a PIN, so parse errors never quote them
//! and answers are `Cache-Control: no-store`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Extension;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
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
    LinkError, LinkEvent, OpenPairing, PairingAlert, PairingAlertKind, PairingGrant, PairingStatus,
    PairingTicket, PairingWindow, Phone, PhoneLink, PhoneList, PhoneRole, PhoneUpdate,
    PhonesChanged, RemovePhone, ServerMessage, SetPin, Timestamp, typed_phone_name,
};

use crate::auth::{Identity, IdentityKind, Role};
use crate::dashboard::{error, is_json};
use crate::memory_link::MemoryLink;
use crate::pin::{PinError, PinState, Pins};
use crate::qr::qr_matrix;

/// Largest accepted body: these are a name, a role and a PIN. A longer one
/// is `413 too_large`.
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
    /// The home keeps phones that no link lists right now (its link could
    /// not start): see [`crate::Hub::with_unlisted_phones`].
    unlisted: AtomicBool,
    /// Admins may invite someone who isn't here
    /// ([`crate::HubOptions::invitations`]).
    invitations: AtomicBool,
    /// Wrong settings PINs each phone typed to set up its check again
    /// (`phone_check.rs`).
    pub(crate) check_tries: crate::phone_check::WrongTries,
}

impl Phones {
    pub(crate) fn new(link: Option<Arc<dyn PhoneLink>>, simulated: Option<MemoryLink>) -> Self {
        Self {
            link,
            pins: Pins::default(),
            simulated,
            unlisted: AtomicBool::new(false),
            invitations: AtomicBool::new(false),
            check_tries: crate::phone_check::WrongTries::default(),
        }
    }

    /// See [`crate::HubOptions::invitations`].
    pub(crate) fn set_invitations(&self, on: bool) {
        self.invitations.store(on, Ordering::Relaxed);
    }

    pub(crate) fn invitations_on(&self) -> bool {
        self.invitations.load(Ordering::Relaxed)
    }

    /// See [`crate::Hub::with_unlisted_phones`].
    pub(crate) fn set_unlisted(&self) {
        self.unlisted.store(true, Ordering::Relaxed);
    }

    /// What admins hear about phones; `None` without a link.
    pub(crate) fn subscribe(&self) -> Option<broadcast::Receiver<LinkEvent>> {
        self.link.as_ref().map(|link| link.subscribe())
    }

    /// What admins hear about the settings PIN (chosen, changed), with or
    /// without a link.
    pub(crate) fn pin_alerts(&self) -> broadcast::Receiver<PairingAlert> {
        self.pins.subscribe()
    }

    /// Tells every admin listening something the settings PIN was used
    /// for (`phone_check.rs`).
    pub(crate) fn announce(&self, alert: PairingAlert) {
        self.pins.announce(alert);
    }

    /// The home has phones of people who live here (anyone who is not a
    /// guest), so it must have a settings PIN. Phones nobody can list right
    /// now may be such phones.
    async fn household(&self) -> bool {
        match &self.link {
            Some(link) => link
                .phones()
                .await
                .iter()
                .any(|phone| phone.role != PhoneRole::Guest),
            None => self.unlisted.load(Ordering::Relaxed),
        }
    }

    /// A settings PIN has been chosen (or must exist and cannot be checked,
    /// which also keeps anyone at the panel from adding themselves): what
    /// finishing the first run needs.
    pub(crate) async fn pin_chosen(&self) -> bool {
        self.pins.state(self.household().await) != PinState::NotSet
    }

    async fn status(&self, window: Option<PairingWindow>) -> PairingStatus {
        let pin = self.pins.state(self.household().await);
        PairingStatus {
            window,
            pin_set: pin != PinState::NotSet,
            pin_unknown: pin == PinState::Unknown,
            pin_retry_at: self.pins.retry_at(),
            available: self.link.is_some(),
        }
    }

    /// The link to the home's phones, if there is one.
    pub(crate) fn link(&self) -> Option<&Arc<dyn PhoneLink>> {
        self.link.as_ref()
    }

    /// Passes when `pin` is the settings PIN (also for other settings that
    /// take it, such as a device's).
    pub(crate) async fn require_pin(&self, pin: Option<&str>) -> Result<(), PinRefused> {
        let household = self.household().await;
        match self.pins.state(household) {
            PinState::NotSet => Err(PinRefused::Pin(PinError::NotSet)),
            PinState::Unknown => Err(PinRefused::Pin(PinError::Unknown)),
            PinState::Set => {
                let pin = pin.ok_or(PinRefused::Required)?;
                self.pins
                    .check(pin, household)
                    .await
                    .map_err(PinRefused::Pin)
            }
        }
    }

    /// Renaming or removing `phone` takes the settings PIN unless it is a
    /// guest's.
    async fn may_change(&self, phone: &Phone, pin: Option<&str>) -> Result<(), PinRefused> {
        if phone.role == PhoneRole::Guest {
            return Ok(());
        }
        self.require_pin(pin).await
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
            invitation: None,
        }
        .into(),
        LinkEvent::WindowClosed => PairingAlert {
            kind: PairingAlertKind::WindowClosed,
            phone: None,
            invitation: None,
        }
        .into(),
        LinkEvent::UsedAway(phone) => PairingAlert {
            kind: PairingAlertKind::UsedAway,
            phone: Some(phone),
            invitation: None,
        }
        .into(),
        // Never the link: the link event carries none.
        LinkEvent::Invitation(notice) => PairingAlert {
            kind: notice.kind,
            phone: notice.phone,
            invitation: notice.invitation,
        }
        .into(),
    }
}

/// What a session that missed link events is told: reload the list.
pub(crate) fn resync_message() -> ServerMessage {
    PhonesChanged::default().into()
}

/// The next thing to tell an admin about the settings PIN. `None`, with
/// `alerts` cleared, once the Hub is gone. A session that fell behind
/// hears "changed": what it missed is a change either way.
pub(crate) async fn next_pin_alert(
    alerts: &mut Option<broadcast::Receiver<PairingAlert>>,
) -> Option<ServerMessage> {
    let alert = match alerts.as_mut()?.recv().await {
        Ok(alert) => alert,
        Err(broadcast::error::RecvError::Lagged(_)) => PairingAlert {
            kind: PairingAlertKind::PinChanged,
            phone: None,
            invitation: None,
        },
        Err(broadcast::error::RecvError::Closed) => {
            *alerts = None;
            return None;
        }
    };
    Some(alert.into())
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
            .route("/api/v1/dev/code-reused", post(dev_code_reused))
            .route(
                "/api/v1/dev/invitations/{id}/answer",
                post(dev_invitation_answered),
            );
    }
    router
        .route_layer(middleware::from_fn(admins_only))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(phones)
}

/// Phones and pairing are settings: admins only. The role comes from the
/// identity the auth layer attached to this request; without one (which
/// the auth layer never lets through) the answer is the same.
pub(crate) async fn admins_only(request: Request, next: Next) -> Response {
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

/// Why something that takes the settings PIN was refused.
#[derive(Debug)]
pub(crate) enum PinRefused {
    /// None was sent.
    Required,
    Pin(PinError),
}

impl IntoResponse for PinRefused {
    fn into_response(self) -> Response {
        match self {
            Self::Required => error(StatusCode::FORBIDDEN, "pin_required", None),
            Self::Pin(refused) => pin_error(refused),
        }
    }
}

/// A refusal that is only a status and a code: never a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Refusal(pub(crate) StatusCode, pub(crate) &'static str);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        error(self.0, self.1, None)
    }
}

/// A JSON body. Errors never carry serde's message: it can quote the
/// offending value, and that value may be a PIN. `invalid` is the route's
/// code for JSON that is not what the route takes.
pub(crate) fn body<T: DeserializeOwned>(
    headers: &HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
    invalid: &'static str,
) -> Result<T, Refusal> {
    let bytes = bytes.map_err(refused_body)?;
    if !is_json(headers) {
        return Err(Refusal(StatusCode::UNSUPPORTED_MEDIA_TYPE, "json_required"));
    }
    serde_json::from_slice(&bytes).map_err(|parse| {
        if parse.is_data() {
            Refusal(StatusCode::UNPROCESSABLE_ENTITY, invalid)
        } else {
            Refusal(StatusCode::BAD_REQUEST, "invalid_json")
        }
    })
}

/// A body that could not be read: too long, or cut short.
fn refused_body(rejection: BytesRejection) -> Refusal {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        Refusal(StatusCode::PAYLOAD_TOO_LARGE, "too_large")
    } else {
        Refusal(StatusCode::BAD_REQUEST, "invalid_json")
    }
}

/// The id in the path; one that cannot be read names no phone.
fn phone_id(id: Result<Path<String>, PathRejection>) -> Option<String> {
    id.ok()
        .map(|Path(id)| id)
        .filter(|id| !id.is_empty() && id.len() <= MAX_PHONE_ID_BYTES)
}

fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "unavailable", None)
}

fn unknown_phone() -> Response {
    error(StatusCode::NOT_FOUND, "unknown_phone", None)
}

pub(crate) fn link_error(link_error: LinkError) -> Response {
    match link_error {
        LinkError::UnknownPhone => unknown_phone(),
        LinkError::InvalidName => error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name", None),
        LinkError::InvalidGrant => error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_grant", None),
        // The link logged why.
        LinkError::Storage => error(StatusCode::INTERNAL_SERVER_ERROR, "save_failed", None),
        LinkError::Unavailable => unavailable(),
        LinkError::AwayNotOffered => error(StatusCode::CONFLICT, "away_not_offered", None),
        LinkError::UnknownInvitation => error(StatusCode::NOT_FOUND, "unknown_invitation", None),
        LinkError::TooManyInvitations => error(StatusCode::CONFLICT, "too_many_invitations", None),
        LinkError::InvitationsUnavailable => {
            error(StatusCode::CONFLICT, "invitations_unavailable", None)
        }
        LinkError::GuestsAtHomeOnly => error(StatusCode::CONFLICT, "guests_at_home_only", None),
        LinkError::NotAnswered => error(StatusCode::CONFLICT, "not_answered", None),
        LinkError::InvitationEnded => error(StatusCode::CONFLICT, "invitation_ended", None),
        LinkError::InvitationDecided => error(StatusCode::CONFLICT, "invitation_decided", None),
        LinkError::NotANumber => error(StatusCode::UNPROCESSABLE_ENTITY, "number_invalid", None),
    }
}

fn pin_error(pin_error: PinError) -> Response {
    match pin_error {
        PinError::NotSet => error(StatusCode::FORBIDDEN, "pin_not_set", None),
        PinError::Unknown => error(StatusCode::FORBIDDEN, "pin_unknown", None),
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
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Response {
    let update: PhoneUpdate = match body(&headers, bytes, "invalid_name") {
        Ok(update) => update,
        Err(refused) => return refused.into_response(),
    };
    let Some(link) = &phones.link else {
        return unavailable();
    };
    let Some(id) = phone_id(id) else {
        return unknown_phone();
    };
    let Some(phone) = link.phone(&id).await else {
        return unknown_phone();
    };
    let Some(name) = update.name else {
        // Nothing to change: answer with the phone as it is.
        return Json(phone).into_response();
    };
    // The rule the link applies to the names phones suggest: nothing
    // invisible or text-reordering, so no phone can pass for another.
    // Checked before the PIN, so a bad name never costs a guess.
    let Some(name) = typed_phone_name(&name) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name", None);
    };
    if let Err(refused) = phones.may_change(&phone, update.pin.as_deref()).await {
        return refused.into_response();
    }
    match link.rename_phone(&id, &name).await {
        Ok(phone) => Json(phone).into_response(),
        Err(refused) => link_error(refused),
    }
}

/// `DELETE /api/v1/phones/{id}`, with a `RemovePhone` body when the phone
/// is not a guest's.
async fn remove(
    State(phones): State<Arc<Phones>>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Response {
    let request: RemovePhone = match bytes {
        Ok(bytes) if bytes.is_empty() => RemovePhone::default(),
        bytes => match body(&headers, bytes, "pin_invalid") {
            Ok(request) => request,
            Err(refused) => return refused.into_response(),
        },
    };
    let Some(link) = &phones.link else {
        return unavailable();
    };
    let Some(id) = phone_id(id) else {
        return unknown_phone();
    };
    let Some(phone) = link.phone(&id).await else {
        return unknown_phone();
    };
    // "Remove them too?": the phones it invited, as listed now.
    let mut invited = Vec::new();
    if request.invited_too == Some(true) {
        for invited_id in link.invited(&id).await {
            if let Some(invited_phone) = link.phone(&invited_id).await {
                invited.push(invited_phone);
            }
        }
    }
    // The PIN if any of them is not a guest: asked once, before anything.
    let any_not_guest = std::iter::once(&phone)
        .chain(&invited)
        .any(|phone| phone.role != PhoneRole::Guest);
    if any_not_guest && let Err(refused) = phones.require_pin(request.pin.as_deref()).await {
        return refused.into_response();
    }
    let pin_checked = any_not_guest;
    // A removal that could not be saved has still happened (the link cuts
    // the phone off first): carry on, and say so at the end.
    let mut unsaved = false;
    match link.remove_phone(&id).await {
        Ok(()) => {}
        Err(LinkError::Storage) => unsaved = true,
        Err(refused) => return link_error(refused),
    }
    tracing::info!("a phone was removed from this home");
    if request.invited_too == Some(true) {
        // Looked at again now that it is gone (its open invitations end
        // with it, so nobody new can join through it): a phone it let in
        // while the PIN was being checked is removed as well. Every one of
        // them was covered by the PIN asked above, which an inviting phone
        // (an admin's) always needs.
        let mut ids: Vec<String> = invited.into_iter().map(|phone| phone.id).collect();
        for late in link.invited(&id).await {
            if ids.contains(&late) {
                continue;
            }
            // Never someone who lives here without the PIN.
            let guest = link
                .phone(&late)
                .await
                .is_some_and(|phone| phone.role == PhoneRole::Guest);
            if pin_checked || guest {
                ids.push(late);
            }
        }
        for invited_id in ids {
            match link.remove_phone(&invited_id).await {
                // Gone already (its time ended, or someone else removed it).
                Ok(()) | Err(LinkError::UnknownPhone) => {}
                Err(LinkError::Storage) => unsaved = true,
                Err(refused) => return link_error(refused),
            }
            tracing::info!("a phone it had invited or let in was removed too");
        }
    }
    if unsaved {
        return link_error(LinkError::Storage);
    }
    StatusCode::NO_CONTENT.into_response()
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
        Ok(window) => Json(phones.status(window).await).into_response(),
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
    bytes: Result<Bytes, BytesRejection>,
) -> Response {
    let request: OpenPairing = match body(&headers, bytes, "invalid_grant") {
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
    if needs_pin(&grant, now)
        && let Err(refused) = phones.require_pin(request.pin.as_deref()).await
    {
        return refused.into_response();
    }
    let ticket = match link.open_window(grant).await {
        Ok(ticket) => ticket,
        Err(refused) => return link_error(refused),
    };
    tracing::info!(role = ?grant.role, "showing a code to add a phone");
    match window_of(&ticket) {
        Ok(window) => Json(phones.status(Some(window)).await).into_response(),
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

/// `PUT /api/v1/settings-pin`. Every admin hears about it (`pin.rs`).
async fn set_pin(
    State(phones): State<Arc<Phones>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Response {
    // Changed only at the panel (the owner's decision 4): otherwise a
    // thief with an admin's phone and the PIN could change it from away,
    // and the household could no longer remove what the thief let in.
    // Refused before the body is read: nothing is checked or counted.
    if matches!(identity.kind, IdentityKind::Phone { .. }) {
        return error(StatusCode::FORBIDDEN, "pin_panel_only", None);
    }
    let request: SetPin = match body(&headers, bytes, "pin_invalid") {
        Ok(request) => request,
        Err(refused) => return refused.into_response(),
    };
    let household = phones.household().await;
    match phones
        .pins
        .set(request.current.as_deref(), &request.new, household)
        .await
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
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
async fn dev_phone_joined(
    State(phones): State<Arc<Phones>>,
    bytes: Result<Bytes, BytesRejection>,
) -> Response {
    let Some(link) = &phones.simulated else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err(rejection) => return refused_body(rejection).into_response(),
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

/// `POST /api/v1/dev/invitations/{id}/answer`: a phone answers the
/// invitation. `200 {"number": "481273"}`, the number that phone shows; or
/// `409 not_open` when it is gone, over or answered already (then the
/// admins hear that someone else tried).
async fn dev_invitation_answered(
    State(phones): State<Arc<Phones>>,
    id: Result<Path<String>, PathRejection>,
) -> Response {
    let Some(link) = &phones.simulated else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(id) = phone_id(id) else {
        return error(StatusCode::CONFLICT, "not_open", None);
    };
    match link.answer(&id) {
        Some(number) => Json(serde_json::json!({ "number": number })).into_response(),
        None => error(StatusCode::CONFLICT, "not_open", None),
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

    #[tokio::test]
    async fn pin_alerts_become_messages_until_the_hub_is_gone() {
        let (alerts, receiver) = broadcast::channel(1);
        let mut receiver = Some(receiver);
        alerts
            .send(PairingAlert {
                kind: PairingAlertKind::PinChosen,
                phone: None,
                invitation: None,
            })
            .unwrap();
        let message = next_pin_alert(&mut receiver).await.unwrap();
        assert_eq!(
            serde_json::to_value(message).unwrap(),
            serde_json::json!({ "type": "pairing_alert", "kind": "pin_chosen" })
        );
        // Missed some: what was missed is a change either way.
        alerts
            .send(PairingAlert {
                kind: PairingAlertKind::PinChosen,
                phone: None,
                invitation: None,
            })
            .unwrap();
        alerts
            .send(PairingAlert {
                kind: PairingAlertKind::PinChosen,
                phone: None,
                invitation: None,
            })
            .unwrap();
        let message = next_pin_alert(&mut receiver).await.unwrap();
        assert_eq!(
            serde_json::to_value(message).unwrap(),
            serde_json::json!({ "type": "pairing_alert", "kind": "pin_changed" })
        );
        drop(alerts);
        while next_pin_alert(&mut receiver).await.is_some() {}
        assert!(receiver.is_none());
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
