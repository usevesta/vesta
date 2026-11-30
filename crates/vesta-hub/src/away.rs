//! The household's two switches for away from home
//! (`docs/architecture/away-from-home.md`, sections 2 and 3):
//!
//! - **"Use it away from home"**, on by default (the owner's decision 2):
//!   the link runs its second endpoint, the one phones reach through the
//!   home's relays. Off: phones connected from away are told and let go,
//!   and nothing leaves the home network.
//! - **"Open doors only at home"**, off by default (decision 4): sensitive
//!   commands from away are refused (`Runtime::execute`).
//!
//! Kept in the home's folder (`away.json`), changed by admins with the
//! settings PIN (`GET`/`PUT /api/v1/away`). A file this version cannot read
//! counts as the stricter choice of each (off, doors only at home), and the
//! log says why: a damaged file never opens the home to the internet.
//!
//! From away, an admin's phone can only make them stricter: switching use
//! away from home off, or doors from away back on, is for the wall panel or
//! a phone at home (`at_home_only`).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use vesta_core::{AwayState, UseAway, UseAwayChange};

use crate::auth::{Identity, Role};
use crate::dashboard::{error, is_json, write_private};
use crate::phones::Phones;
use crate::runtime::Runtime;
use crate::ws::from_away;

/// The file in the home's folder.
pub const AWAY_FILE: &str = "away.json";
const AWAY_SCHEMA_VERSION: u32 = 1;
/// A PIN and two switches.
const MAX_BODY_BYTES: usize = 1024;

/// What the household chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AwayChoice {
    /// "Use it away from home".
    pub on: bool,
    /// "Open doors only at home".
    pub doors_only_at_home: bool,
}

impl Default for AwayChoice {
    /// On by default; doors from away too, with the phone's own prompt.
    fn default() -> Self {
        Self {
            on: true,
            doors_only_at_home: false,
        }
    }
}

impl AwayChoice {
    /// What a file this version cannot read counts as: the stricter of each.
    pub const UNREADABLE: Self = Self {
        on: false,
        doors_only_at_home: true,
    };
}

#[derive(Serialize, Deserialize)]
struct AwayFile {
    schema_version: u32,
    on: bool,
    doors_only_at_home: bool,
}

/// The household's choice in `path`: the defaults when there is no file
/// yet ([`AwayChoice::default`]); [`AwayChoice::UNREADABLE`] when it cannot
/// be read (damaged, or written by a newer version), with the log saying
/// why. Read before the link starts, so it starts as chosen.
pub fn read_away_choice(path: &Path) -> AwayChoice {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return AwayChoice::default(),
        Err(err) => {
            tracing::warn!("could not read {AWAY_FILE} ({err}): away from home stays off");
            return AwayChoice::UNREADABLE;
        }
    };
    match serde_json::from_slice::<AwayFile>(&bytes) {
        Ok(file) if file.schema_version == AWAY_SCHEMA_VERSION => AwayChoice {
            on: file.on,
            doors_only_at_home: file.doors_only_at_home,
        },
        _ => {
            tracing::warn!(
                "{AWAY_FILE} is damaged or from a newer version: away from home stays off, \
                 and doors open only at home, until an admin chooses again"
            );
            AwayChoice::UNREADABLE
        }
    }
}

fn write_away_choice(path: &Path, choice: AwayChoice) -> io::Result<()> {
    let file = AwayFile {
        schema_version: AWAY_SCHEMA_VERSION,
        on: choice.on,
        doors_only_at_home: choice.doors_only_at_home,
    };
    let json = serde_json::to_vec_pretty(&file).map_err(io::Error::other)?;
    write_private(path, &json)
}

/// The choice now and where it is kept (`None`: in memory only).
#[derive(Default)]
pub(crate) struct AwaySettings {
    state: Mutex<(AwayChoice, Option<PathBuf>)>,
    /// One change at a time: saving and switching are one step.
    changing: tokio::sync::Mutex<()>,
}

impl AwaySettings {
    pub(crate) fn choice(&self) -> AwayChoice {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).0
    }

    /// Starts from what `path` holds and keeps changes there.
    pub(crate) fn load(&self, path: PathBuf) -> AwayChoice {
        let choice = read_away_choice(&path);
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = (choice, Some(path));
        choice
    }

    fn path(&self) -> Option<PathBuf> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1
            .clone()
    }

    fn set(&self, choice: AwayChoice) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).0 = choice;
    }
}

#[derive(Clone)]
pub(crate) struct AwayRoutes {
    pub(crate) settings: Arc<AwaySettings>,
    pub(crate) runtime: Arc<Runtime>,
    pub(crate) phones: Arc<Phones>,
}

pub(crate) fn routes<S>(state: AwayRoutes) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/v1/away", get(read).put(change))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

/// Whether the link runs its endpoint for away right now; `None`: this
/// build offers no relay, or there is no link.
async fn live_on(state: &AwayRoutes) -> Option<bool> {
    match state.phones.link()?.away().await {
        AwayState::NotOffered => None,
        AwayState::Switched { on } => Some(on),
    }
}

/// What the link really does, not only what was saved: an endpoint for
/// away that could not start shows as off, and "Yes" starts it again.
async fn view(state: &AwayRoutes) -> UseAway {
    let choice = state.settings.choice();
    let live = live_on(state).await;
    UseAway {
        offered: live.is_some(),
        on: live.unwrap_or(choice.on),
        doors_only_at_home: choice.doors_only_at_home,
    }
}

fn is_admin(identity: Option<&Extension<Identity>>) -> bool {
    identity.is_some_and(|Extension(identity)| identity.role == Role::Admin)
}

/// Whether `change` loosens what the home allows from away, or cuts the
/// caller's own way in: switching use away from home off, or doors from
/// away back on. Taking either away only at home (`at_home_only`): an
/// admin's phone away would lose its own connection halfway through the
/// first, and a copied key with the PIN must not undo the second.
fn only_at_home(change: &UseAwayChange) -> bool {
    change.on == Some(false) || change.doors_only_at_home == Some(false)
}

/// `GET /api/v1/away`. A setting: admins only (`access.rs` says so too).
async fn read(State(state): State<AwayRoutes>, identity: Option<Extension<Identity>>) -> Response {
    if !is_admin(identity.as_ref()) {
        return error(StatusCode::FORBIDDEN, "not_allowed", None);
    }
    Json(view(&state).await).into_response()
}

/// `PUT /api/v1/away`: either switch, with the settings PIN. Saved, then
/// live: the link switched last, and the file put back if it cannot be.
async fn change(
    State(state): State<AwayRoutes>,
    identity: Option<Extension<Identity>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    if !is_admin(identity.as_ref()) {
        return error(StatusCode::FORBIDDEN, "not_allowed", None);
    }
    if !is_json(&headers) {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "json_required", None);
    }
    // Serde's message may quote the body (the PIN): it never reaches the
    // answer.
    let change: UseAwayChange = match serde_json::from_slice(&bytes) {
        Ok(change) => change,
        Err(parse) if parse.is_data() => {
            return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_update", None);
        }
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid_json", None),
    };
    // Before the PIN: nothing to type for a change that cannot be made
    // from here.
    let identity = identity.map(|Extension(identity)| identity);
    if identity.as_ref().is_some_and(from_away) && only_at_home(&change) {
        return error(StatusCode::CONFLICT, "at_home_only", None);
    }
    // Runs to its end even if the caller goes away halfway.
    match tokio::spawn(apply(state, change)).await {
        Ok(response) => response,
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "failed", None),
    }
}

async fn apply(state: AwayRoutes, change: UseAwayChange) -> Response {
    if let Err(refused) = state.phones.require_pin(change.pin.as_deref()).await {
        return refused.into_response();
    }
    let _one = state.settings.changing.lock().await;
    let current = state.settings.choice();
    let next = AwayChoice {
        on: change.on.unwrap_or(current.on),
        doors_only_at_home: change
            .doors_only_at_home
            .unwrap_or(current.doors_only_at_home),
    };
    let link = state.phones.link();
    // Against what the link does, not what was saved: a home whose
    // endpoint for away could not start is switched on again by "Yes".
    let switch = match (change.on, live_on(&state).await) {
        (Some(want), Some(on)) => want != on,
        (Some(want), None) if want != current.on => {
            return error(StatusCode::CONFLICT, "away_not_offered", None);
        }
        _ => false,
    };
    let path = state.settings.path();
    if let Some(path) = &path
        && let Err(err) = write_away_choice(path, next)
    {
        tracing::error!("could not save {AWAY_FILE}: {err}");
        return error(StatusCode::INTERNAL_SERVER_ERROR, "save_failed", None);
    }
    if switch
        && let Some(link) = &link
        && let Err(err) = link.switch_away(next.on).await
    {
        tracing::warn!("could not switch away from home: {err}");
        if let Some(path) = &path
            && let Err(err) = write_away_choice(path, current)
        {
            tracing::error!("could not put {AWAY_FILE} back: {err}");
        }
        return error(StatusCode::SERVICE_UNAVAILABLE, "unavailable", None);
    }
    state
        .runtime
        .set_doors_only_at_home(next.doors_only_at_home);
    state.settings.set(next);
    Json(view(&state).await).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vesta-away-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(AWAY_FILE)
    }

    /// No file: on, doors from away. A file this version cannot read: off,
    /// doors at home only, never the other way round.
    #[test]
    fn a_new_home_is_on_and_a_damaged_file_is_the_stricter_choice() {
        let path = temp_file("read");
        let _ = std::fs::remove_file(&path);
        assert_eq!(read_away_choice(&path), AwayChoice::default());
        assert!(AwayChoice::default().on);
        assert!(!AwayChoice::default().doors_only_at_home);

        let chosen = AwayChoice {
            on: false,
            doors_only_at_home: true,
        };
        write_away_choice(&path, chosen).unwrap();
        assert_eq!(read_away_choice(&path), chosen);
        let chosen = AwayChoice {
            on: true,
            doors_only_at_home: true,
        };
        write_away_choice(&path, chosen).unwrap();
        assert_eq!(read_away_choice(&path), chosen);

        for unreadable in [
            &b"{ not json"[..],
            br#"{"schema_version":2,"on":true,"doors_only_at_home":false}"#,
            br#"{"schema_version":1,"on":true}"#,
        ] {
            std::fs::write(&path, unreadable).unwrap();
            assert_eq!(read_away_choice(&path), AwayChoice::UNREADABLE);
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
