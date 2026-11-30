//! `POST /api/v1/commands`: one command over HTTP, answered with its
//! [`CommandResult`]. It is how the phone app's own code sends a sensitive
//! command once the phone's prompt said it is the person
//! (`docs/architecture/away-from-home.md`, "Sensitive commands"): the page
//! asks the app, the app asks the phone, and only on success does the app
//! send the command, with [`CONFIRMED_BY_HEADER`].
//!
//! - The header counts only on a phone's link ([`IdentityKind::Phone`]):
//!   the phone's proxy removes every `vesta-` header the page sends, so on
//!   a phone only the app's own code can set it. Anywhere else it is
//!   ignored, and a command is confirmed only by `"confirmed": true`, as on
//!   the WebSocket.
//! - Everything else is the WebSocket's: the caller's role now, the same
//!   request ids, the same checks in the same order (`Runtime::execute`).
//!   The state change arrives on the WebSocket as for any command. A
//!   request this version cannot read is refused (`422`) rather than
//!   answered `unsupported`: only the phone app's own code sends here.
//! - The phone's prompt is the app's word: the home cannot verify it until
//!   a hardware-bound confirmation exists.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use vesta_core::{CONFIRMED_BY_HEADER, CommandRequest, CommandResult, Confirmation};

use crate::access::{CommandRights, Roles};
use crate::auth::{Identity, IdentityKind};
use crate::dashboard::{error, is_json};
use crate::runtime::Runtime;

/// One command, as on the WebSocket.
const MAX_BODY_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub(crate) struct CommandsState {
    pub(crate) runtime: Arc<Runtime>,
    pub(crate) roles: Roles,
}

pub(crate) fn routes<S>(state: CommandsState) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/v1/commands", post(run))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

/// How `request` was confirmed: the phone's prompt when a phone's app says
/// so, otherwise what the request itself says.
pub(crate) fn confirmation(
    identity: &Identity,
    headers: &HeaderMap,
    request: &CommandRequest,
) -> Confirmation {
    let from_phone = matches!(identity.kind, IdentityKind::Phone { .. });
    let prompt = headers
        .get(CONFIRMED_BY_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(Confirmation::from_header);
    match prompt {
        Some(prompt) if from_phone => prompt,
        _ => Confirmation::on_screen(request),
    }
}

async fn run(
    State(state): State<CommandsState>,
    identity: Option<Extension<Identity>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    // The identity layers never let a request without one this far.
    let Some(Extension(identity)) = identity else {
        return error(StatusCode::FORBIDDEN, "not_allowed", None);
    };
    if !is_json(&headers) {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "json_required", None);
    }
    // Serde's message may quote the body: it never reaches the answer.
    let request = match serde_json::from_slice::<CommandRequest>(&bytes) {
        Ok(request) if crate::ws::usable_request_id(&request.request_id) => request,
        Ok(_) => return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_command", None),
        Err(parse) if parse.is_data() => {
            return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_command", None);
        }
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid_json", None),
    };
    // The role as it is now.
    let Some(role) = state.roles.current(&identity).await else {
        return error(StatusCode::FORBIDDEN, "not_allowed", None);
    };
    let confirmation = confirmation(&identity, &headers, &request);
    let runtime = Arc::clone(&state.runtime);
    let rights = CommandRights::of(role);
    // Like the WebSocket's: a command sent runs to completion even if the
    // phone went away meanwhile.
    let request_id = request.request_id.clone();
    let away = crate::ws::from_away(&identity);
    match tokio::spawn(async move { runtime.execute(&request, rights, confirmation, away).await })
        .await
    {
        Ok(result) => Json(CommandResult::new(request_id, result)).into_response(),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "failed", None),
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;
    use serde_json::json;

    use super::*;
    use crate::auth::Role;

    fn request(confirmed: bool) -> CommandRequest {
        serde_json::from_value(json!({
            "request_id": "c-1",
            "target": "garage/door",
            "command": { "capability": "cover", "action": "open" },
            "confirmed": confirmed,
        }))
        .unwrap()
    }

    fn prompt(value: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(CONFIRMED_BY_HEADER, HeaderValue::from_static(value));
        headers
    }

    /// The phone's prompt counts only on a phone's link; the panel on this
    /// device (or anyone else) saying so changes nothing.
    #[test]
    fn the_phones_prompt_counts_only_from_a_phone() {
        let phone = Identity {
            kind: IdentityKind::Phone {
                id: "p".to_owned(),
                away: false,
            },
            role: Role::Member,
        };
        assert_eq!(
            confirmation(&phone, &prompt("biometrics"), &request(false)),
            Confirmation::PhoneBiometrics
        );
        assert_eq!(
            confirmation(&phone, &prompt("biometrics-or-code"), &request(true)),
            Confirmation::PhoneBiometricsOrCode
        );
        assert_eq!(
            confirmation(&phone, &prompt("yes"), &request(false)),
            Confirmation::None
        );
        assert_eq!(
            confirmation(&phone, &HeaderMap::new(), &request(true)),
            Confirmation::OnScreen
        );
        for other in [Identity::LOCAL_PANEL, Identity::DEV] {
            assert_eq!(
                confirmation(&other, &prompt("biometrics"), &request(false)),
                Confirmation::None
            );
            assert_eq!(
                confirmation(&other, &prompt("biometrics"), &request(true)),
                Confirmation::OnScreen
            );
        }
    }
}
