//! The home itself: its name, and whether it has been set up on the panel
//! (the first run, `docs/architecture/first-run.md`).
//!
//! | Route | Who | Body | Answer |
//! |---|---|---|---|
//! | `GET /api/v1/home` | anyone of the home | — | `HomeInfo` |
//! | `PATCH /api/v1/home` | admins | `HomeUpdate` | `HomeInfo` · `403 pin_not_set` · `422 invalid_update`, `invalid_name` |
//!
//! Errors are `{ "error": "<code>" }`: also `403 not_allowed` (not an
//! admin), `415 json_required`, `400 invalid_json`, `413` (a name: 4 KiB
//! at most), `500 save_failed` (nothing changed). Answers are
//! `Cache-Control: no-store`.
//!
//! - **Finishing the first run needs a settings PIN** (`set_up: true`),
//!   on every hub: otherwise the home would be handed over with a panel
//!   at which anyone can later choose the first PIN and add themselves as
//!   someone who lives here. `403 pin_not_set` changes nothing, not even a
//!   name sent in the same request.
//! - **Saved, then live** (`Runtime::update_home`): `config.json` first;
//!   then every WebSocket session is sent a fresh `snapshot`, so every
//!   screen asks again what to show, and a new name goes to the link
//!   (`PhoneLink::set_home_name`), so a phone that joins next hears it.
//!   Phones that joined before read it here when they next connect. The
//!   request runs in a task of its own.
//! - The first run cannot be started again from here (`set_up: false` is
//!   `422 invalid_update`).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::Request;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use vesta_core::HomeUpdate;

use crate::auth::{Identity, Role};
use crate::dashboard::{error, is_json};
use crate::phones::Phones;
use crate::runtime::{ChangeError, Runtime};

/// A name and a flag.
const MAX_BODY_BYTES: usize = 4 * 1024;

#[derive(Clone)]
pub(crate) struct HomeState {
    pub(crate) runtime: Arc<Runtime>,
    /// Whether a settings PIN has been chosen.
    pub(crate) phones: Arc<Phones>,
}

pub(crate) fn routes<S>(state: HomeState) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/v1/home", get(read).patch(update))
        .route_layer(middleware::from_fn(no_store))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `GET /api/v1/home`: the name and whether the home is set up. Anyone of
/// the home may read it (`access.rs`).
async fn read(State(state): State<HomeState>) -> Json<vesta_core::HomeInfo> {
    Json(state.runtime.home())
}

/// `PATCH /api/v1/home`. Changing the home is for admins, like the other
/// settings; `access.rs` says so too, this is a second lock on the same
/// door.
async fn update(
    State(state): State<HomeState>,
    identity: Option<axum::Extension<Identity>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    if !identity.is_some_and(|axum::Extension(identity)| identity.role == Role::Admin) {
        return error(StatusCode::FORBIDDEN, "not_allowed", None);
    }
    if !is_json(&headers) {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "json_required", None);
    }
    // Serde's message may quote the body: it never reaches the answer.
    let update: HomeUpdate = match serde_json::from_slice(&bytes) {
        Ok(update) => update,
        Err(parse) if parse.is_data() => {
            return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_update", None);
        }
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid_json", None),
    };
    let finish = match update.set_up {
        None => false,
        Some(true) => true,
        Some(false) => return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_update", None),
    };
    if finish && !state.runtime.home().set_up && !state.phones.pin_chosen().await {
        return error(StatusCode::FORBIDDEN, "pin_not_set", None);
    }
    let runtime = Arc::clone(&state.runtime);
    match tokio::spawn(async move { runtime.update_home(update.name, finish).await }).await {
        Ok(Ok(home)) => Json(home).into_response(),
        Ok(Err(ChangeError::InvalidName)) => {
            error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name", None)
        }
        Ok(Err(ChangeError::Store(failure))) => {
            // Details (paths, OS errors) stay in the Hub's log.
            tracing::error!(error = %format!("{failure:#}"), "could not save the home's name or setup");
            error(StatusCode::INTERNAL_SERVER_ERROR, "save_failed", None)
        }
        Ok(Err(other)) => {
            tracing::error!(?other, "unexpected refusal while changing the home");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", None)
        }
        Err(failure) => {
            tracing::error!(error = %failure, "a change to the home failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", None)
        }
    }
}
