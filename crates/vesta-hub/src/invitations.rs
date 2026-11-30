//! Inviting someone who isn't here (`docs/architecture/invitations.md`,
//! step 2): the Hub's routes on the link's invitations. Admins only.
//!
//! | Route | Answer |
//! |---|---|
//! | `GET /api/v1/invitations` | `InvitationList` |
//! | `POST /api/v1/invitations` | `MakeInvitation` → `201 InvitationMade` · `422 invalid_name`, `invalid_grant` · the PIN's refusals · `409 too_many_invitations`, `invitations_unavailable`, `guests_at_home_only` |
//! | `DELETE /api/v1/invitations/{id}` | `204` · `404 unknown_invitation` · `500 save_failed` (cancelled all the same) |
//! | `POST /api/v1/invitations/{id}/let-in` | `LetInRequest` → `LetInResult` · `422 number_invalid` · `404 unknown_invitation` · `409 not_answered`, `invitation_decided`, `invitation_ended` · the PIN's refusals |
//! | `POST /api/v1/invitations/{id}/refuse` | `204` · `404 unknown_invitation` · `409 not_answered`, `invitation_decided`, `invitation_ended` |
//!
//! - **The settings PIN, always**, to make an invitation and to let a
//!   phone in, on the panel and on a phone (the owner's decision 4). It is
//!   checked and counted as it always is (`pin.rs`): its own lock and count,
//!   saved before each guess. To let a phone in, the PIN comes first and
//!   the number after, so a wrong PIN never counts as a wrong number; and
//!   everything that can be answered without the PIN (a number that is not
//!   six digits, an invitation that does not exist, is not answered yet,
//!   or is decided) is answered before it, so none of it costs a guess.
//!   Three wrong numbers end the claim (the link counts them).
//! - **No PIN to cancel or refuse**: they only take access away.
//! - **The link is in the answer to the admin who made it, and nowhere
//!   else**: never in a list, a log line or a WebSocket message.
//! - **Off until the household may use them** ([`crate::HubOptions::invitations`]):
//!   every route answers `404 invitations_off`. `AGENTS.md` rule 8 still
//!   says pairing is at home only, so no hub with a real link turns them on
//!   until the step that changes it (`invitations.md`, the plan's step 5);
//!   tests do, and so does `vesta-hubd --dev` with its simulated phones
//!   (no household behind them), for building the screens.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Extension, Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use vesta_core::{
    InvitationState, InviteRequest, Inviter, LetInRequest, MakeInvitation, PhoneRole, Timestamp,
    typed_phone_name,
};

use crate::auth::{Identity, IdentityKind};
use crate::dashboard::error;
use crate::phones::{MAX_GUEST_STAY_WITHOUT_PIN, Phones, Refusal, admins_only, body, link_error};

/// Ids are opaque and short; anything longer names no invitation.
const MAX_INVITATION_ID_BYTES: usize = 128;

/// The routes of the module docs.
pub(crate) fn routes<S>(phones: Arc<Phones>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/v1/invitations", get(list).post(make))
        .route("/api/v1/invitations/{id}", delete(cancel))
        .route("/api/v1/invitations/{id}/let-in", post(let_in))
        .route("/api/v1/invitations/{id}/refuse", post(refuse))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&phones),
            switched_on,
        ))
        .route_layer(middleware::from_fn(admins_only))
        .with_state(phones)
}

/// Every route answers `404 invitations_off` until invitations are on.
async fn switched_on(State(phones): State<Arc<Phones>>, request: Request, next: Next) -> Response {
    if !phones.invitations_on() {
        return error(StatusCode::NOT_FOUND, "invitations_off", None);
    }
    next.run(request).await
}

/// Who is acting (inviting, letting in, refusing, cancelling): someone at
/// the panel, or an admin's phone.
fn inviter(identity: &Identity) -> Inviter {
    match &identity.kind {
        IdentityKind::Phone { id, .. } => Inviter::Phone { id: id.clone() },
        IdentityKind::LocalPanel | IdentityKind::Dev => Inviter::Panel,
    }
}

fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "unavailable", None)
}

fn unknown_invitation() -> Response {
    error(StatusCode::NOT_FOUND, "unknown_invitation", None)
}

/// The id in the path; one that cannot be read names no invitation.
fn invitation_id(id: Result<Path<String>, PathRejection>) -> Option<String> {
    id.ok()
        .map(|Path(id)| id)
        .filter(|id| !id.is_empty() && id.len() <= MAX_INVITATION_ID_BYTES)
}

/// Six digits, any spaces between them: the only numbers worth a PIN.
fn is_six_digits(number: &str) -> bool {
    let digits: Vec<char> = number
        .trim()
        .chars()
        .filter(|c| !matches!(c, ' ' | '\u{a0}' | '\u{202f}'))
        .collect();
    digits.len() == 6 && digits.iter().all(char::is_ascii_digit)
}

/// `GET /api/v1/invitations`.
async fn list(State(phones): State<Arc<Phones>>) -> Response {
    let Some(link) = phones.link() else {
        return unavailable();
    };
    Json(link.invitations().await).into_response()
}

/// `POST /api/v1/invitations`.
async fn make(
    State(phones): State<Arc<Phones>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Response {
    let request: MakeInvitation = match body(&headers, bytes, "invalid_grant") {
        Ok(request) => request,
        Err(refused) => return refused.into_response(),
    };
    let Some(link) = phones.link() else {
        return unavailable();
    };
    // Everything that needs no PIN first: none of it costs a guess.
    let Some(name) = typed_phone_name(&request.name) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name", None);
    };
    let now = Timestamp::now();
    let guest_until = match request.role {
        // Never an admin by invitation (the owner's decision 3).
        PhoneRole::Admin => {
            return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_grant", None);
        }
        PhoneRole::Member => None,
        PhoneRole::Guest => {
            let latest = now
                .checked_add(MAX_GUEST_STAY_WITHOUT_PIN)
                .unwrap_or(Timestamp::MAX);
            match request.guest_until {
                // At most 31 days, whatever the PIN.
                Some(until) if until > now && until <= latest => Some(until),
                _ => return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_grant", None),
            }
        }
    };
    if let Err(refused) = phones.require_pin(request.pin.as_deref()).await {
        return refused.into_response();
    }
    let by = inviter(&identity);
    match link
        .invite(InviteRequest {
            name,
            role: request.role,
            guest_until,
            by,
        })
        .await
    {
        Ok(made) => {
            tracing::info!(role = ?made.invitation.role, "an invitation was made");
            (StatusCode::CREATED, Json(made)).into_response()
        }
        Err(refused) => link_error(refused),
    }
}

/// `DELETE /api/v1/invitations/{id}`. No PIN: it only takes access away.
async fn cancel(
    State(phones): State<Arc<Phones>>,
    Extension(identity): Extension<Identity>,
    id: Result<Path<String>, PathRejection>,
) -> Response {
    let Some(link) = phones.link() else {
        return unavailable();
    };
    let Some(id) = invitation_id(id) else {
        return unknown_invitation();
    };
    match link.cancel_invitation(&id, &inviter(&identity)).await {
        Ok(()) => {
            tracing::info!("an invitation was cancelled");
            StatusCode::NO_CONTENT.into_response()
        }
        Err(refused) => link_error(refused),
    }
}

/// Whether invitation `id` can be decided now: answered, not decided,
/// not over. Answered before the PIN, so none of it costs a guess.
async fn decidable(phones: &Phones, id: &str) -> Result<(), Refusal> {
    let Some(link) = phones.link() else {
        return Err(Refusal(StatusCode::SERVICE_UNAVAILABLE, "unavailable"));
    };
    let list = link.invitations().await;
    let invitation = list
        .invitations
        .iter()
        .find(|invitation| invitation.id == id)
        .ok_or(Refusal(StatusCode::NOT_FOUND, "unknown_invitation"))?;
    match invitation.state {
        InvitationState::Answered { .. } => Ok(()),
        InvitationState::Open => Err(Refusal(StatusCode::CONFLICT, "not_answered")),
        InvitationState::LetIn { .. } | InvitationState::NotLetIn => {
            Err(Refusal(StatusCode::CONFLICT, "invitation_decided"))
        }
    }
}

/// `POST /api/v1/invitations/{id}/let-in`: the PIN, then the number.
async fn let_in(
    State(phones): State<Arc<Phones>>,
    Extension(identity): Extension<Identity>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Response {
    let request: LetInRequest = match body(&headers, bytes, "number_invalid") {
        Ok(request) => request,
        Err(refused) => return refused.into_response(),
    };
    let Some(link) = phones.link() else {
        return unavailable();
    };
    let Some(id) = invitation_id(id) else {
        return unknown_invitation();
    };
    if !is_six_digits(&request.number) {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "number_invalid", None);
    }
    if let Err(refused) = decidable(&phones, &id).await {
        return refused.into_response();
    }
    // The PIN first: a wrong PIN never reaches the number.
    if let Err(refused) = phones.require_pin(request.pin.as_deref()).await {
        return refused.into_response();
    }
    match link.let_in(&id, &request.number, &inviter(&identity)).await {
        Ok(result) => {
            tracing::info!("a number was typed for an invitation");
            Json(result).into_response()
        }
        Err(refused) => link_error(refused),
    }
}

/// `POST /api/v1/invitations/{id}/refuse`. No PIN: it only takes access
/// away.
async fn refuse(
    State(phones): State<Arc<Phones>>,
    Extension(identity): Extension<Identity>,
    id: Result<Path<String>, PathRejection>,
) -> Response {
    let Some(link) = phones.link() else {
        return unavailable();
    };
    let Some(id) = invitation_id(id) else {
        return unknown_invitation();
    };
    match link.refuse_invitation(&id, &inviter(&identity)).await {
        Ok(()) => {
            tracing::info!("a phone that answered an invitation was not let in");
            StatusCode::NO_CONTENT.into_response()
        }
        Err(refused) => link_error(refused),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_six_digits_are_a_number() {
        for number in ["481273", "481 273", " 000 000 ", "4 8 1 2 7 3"] {
            assert!(is_six_digits(number), "{number}");
        }
        for not in ["", "48127", "4812730", "481-273", "٤٨١٢٧٣", "abcdef"] {
            assert!(!is_six_digits(not), "{not}");
        }
    }
}
