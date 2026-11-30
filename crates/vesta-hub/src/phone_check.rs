//! `POST /api/v1/phone-check`: whether a phone may tie its check before a
//! sensitive command to the faces and fingers set up on it now
//! (`docs/architecture/away-from-home.md`, section 3, "The fix: the check
//! tied to the faces and fingers set up at joining").
//!
//! The phone's app asks, from its own code, before it makes a tie: when it
//! joins, the first time for a phone that joined before this version, and
//! after a face or finger changed, when it sends the settings PIN too.
//!
//! - A member's or an admin's phone only: guests have no sensitive
//!   commands (`not_allowed`; `access.rs` says so too).
//! - At home only: on the home's own endpoint, which takes phones only on
//!   the home network (`at_home_only` from away).
//! - With the settings PIN when one is sent, checked like every other
//!   (wrong tries count, a lockout holds). Admins hear each time it is
//!   used for this: "The settings PIN was typed on <phone> so it can open
//!   doors again" (`phone_check_again`), and each wrong one: "A wrong
//!   settings PIN was typed on <phone>" (`phone_check_wrong_pin`).
//! - **Each phone gets [`WRONG_PER_DAY`] wrong PINs a day here**, fewer
//!   than the household's free ones (`pin::FREE_ATTEMPTS`): a member's
//!   stolen phone can neither guess for long nor lock the household out of
//!   its own settings (removing that very phone takes the PIN). Past them
//!   the phone is answered `pin_locked` without anything being checked. In
//!   memory: a restart of the home (on its panel) gives them back.
//!
//! The tie itself is the phone's (`ConfirmTie.kt`, `PanelPlugin.swift`):
//! still the app's word, like the prompt. A copied key skips all of it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header::RETRY_AFTER;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use serde::Deserialize;
use vesta_core::{PairingAlert, PairingAlertKind};

use crate::auth::{Identity, IdentityKind, Role};
use crate::dashboard::{error, is_json};
use crate::phones::{Phones, PinRefused};
use crate::pin::{FREE_ATTEMPTS, PinError};

/// A PIN, at most.
const MAX_BODY_BYTES: usize = 1024;

/// Wrong PINs one phone may type here in [`TRIES_WINDOW`].
pub(crate) const WRONG_PER_DAY: u32 = 3;
const TRIES_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);
const _: () = assert!(WRONG_PER_DAY < FREE_ATTEMPTS);

/// The wrong PINs each phone typed here, since when.
#[derive(Default)]
pub(crate) struct WrongTries(Mutex<HashMap<String, (u32, Instant)>>);

impl WrongTries {
    /// How long `phone` must wait before it may type a PIN here again;
    /// `None` when it may now.
    fn wait(&self, phone: &str, now: Instant) -> Option<Duration> {
        let mut tries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (count, since) = *tries.get(phone)?;
        let over = since + TRIES_WINDOW;
        if now >= over {
            tries.remove(phone);
            return None;
        }
        (count >= WRONG_PER_DAY).then(|| over - now)
    }

    fn wrong(&self, phone: &str, now: Instant) {
        let mut tries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = tries.entry(phone.to_owned()).or_insert((0, now));
        entry.0 += 1;
    }

    fn right(&self, phone: &str) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(phone);
    }
}

/// The body: the settings PIN, after a face or finger changed. No
/// `Debug`: it holds the PIN.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asked {
    #[serde(default)]
    pin: Option<String>,
}

pub(crate) fn routes<S>(phones: Arc<Phones>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/v1/phone-check", post(check))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(phones)
}

async fn check(
    State(phones): State<Arc<Phones>>,
    identity: Option<Extension<Identity>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let Some(Extension(identity)) = identity else {
        return error(StatusCode::FORBIDDEN, "not_allowed", None);
    };
    // Only a phone has a check to tie, and never a guest's.
    let IdentityKind::Phone { id, away } = identity.kind else {
        return error(StatusCode::FORBIDDEN, "not_allowed", None);
    };
    if identity.role == Role::Guest {
        return error(StatusCode::FORBIDDEN, "not_allowed", None);
    }
    if away {
        return error(StatusCode::CONFLICT, "at_home_only", None);
    }
    if !is_json(&headers) {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "json_required", None);
    }
    // Serde's message may quote the body (the PIN): it never reaches the
    // answer.
    let asked: Asked = match serde_json::from_slice(&bytes) {
        Ok(asked) => asked,
        Err(parse) if parse.is_data() => {
            return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_check", None);
        }
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid_json", None),
    };
    let Some(pin) = asked.pin else {
        return Json(serde_json::json!({})).into_response();
    };
    // Runs to its end even if the caller goes away halfway: a PIN checked
    // is announced.
    match tokio::spawn(with_pin(phones, id, pin)).await {
        Ok(response) => response,
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "failed", None),
    }
}

async fn with_pin(phones: Arc<Phones>, id: String, pin: String) -> Response {
    if let Some(wait) = phones.check_tries.wait(&id, Instant::now()) {
        return locked(wait);
    }
    match phones.require_pin(Some(&pin)).await {
        Ok(()) => {
            phones.check_tries.right(&id);
            tracing::info!("the settings PIN was typed on a phone so it can open doors again");
            announce(&phones, &id, PairingAlertKind::PhoneCheckAgain).await;
            Json(serde_json::json!({})).into_response()
        }
        Err(refused) => {
            if matches!(refused, PinRefused::Pin(PinError::Wrong)) {
                phones.check_tries.wrong(&id, Instant::now());
                announce(&phones, &id, PairingAlertKind::PhoneCheckWrongPin).await;
            }
            refused.into_response()
        }
    }
}

/// Tells every admin listening, naming the phone.
async fn announce(phones: &Phones, id: &str, kind: PairingAlertKind) {
    let phone = match phones.link() {
        Some(link) => link.phones().await.into_iter().find(|phone| phone.id == id),
        None => None,
    };
    phones.announce(PairingAlert {
        kind,
        phone,
        invitation: None,
    });
}

/// This phone's wrong PINs are used up: `pin_locked`, with when to try
/// again, like the household's own lock.
fn locked(wait: Duration) -> Response {
    let mut response = error(StatusCode::TOO_MANY_REQUESTS, "pin_locked", None);
    let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from(seconds));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three wrong PINs a day per phone, then a wait; a right one starts
    /// over; another phone has its own.
    #[test]
    fn each_phone_gets_a_few_wrong_pins_a_day() {
        let tries = WrongTries::default();
        let start = Instant::now();
        for _ in 0..WRONG_PER_DAY {
            assert_eq!(tries.wait("kitchen", start), None);
            tries.wrong("kitchen", start);
        }
        let later = start + Duration::from_secs(60);
        assert_eq!(
            tries.wait("kitchen", later),
            Some(TRIES_WINDOW - Duration::from_secs(60))
        );
        assert_eq!(tries.wait("hall", later), None);
        assert_eq!(tries.wait("kitchen", start + TRIES_WINDOW), None);
        tries.wrong("hall", later);
        tries.right("hall");
        assert_eq!(tries.wait("hall", later), None);
    }
}
