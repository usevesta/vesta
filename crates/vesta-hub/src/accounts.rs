//! "Connect an app": the household signs in to an app it already uses,
//! on the wall panel, and its things are added to the home.
//!
//! | Route | Answer |
//! |---|---|
//! | `GET /api/v1/accounts` | `AccountProviders` (an empty list: nothing to offer) |
//! | `POST /api/v1/accounts/{provider}/sessions` | `AccountSession`, or `404 unknown_provider` |
//! | `GET /api/v1/account-sessions/{id}` | `AccountSession` (asks the sign-in what to show now), or `404 gone` |
//! | `POST /api/v1/account-sessions/{id}/answer` | `AccountSession`: an `ask` step with `error` if refused |
//! | `POST /api/v1/account-sessions/{id}/skip` | `AccountSession`: the next step, going on without an answer the `ask` marked optional · `422 nothing_to_skip` |
//! | `POST /api/v1/account-sessions/{id}/add` | `AccountSession`: `done { added }` or `failed`, or an `ask` about what was chosen |
//! | `DELETE /api/v1/account-sessions/{id}` | `204` |
//!
//! Admin-only (`403 not_allowed`). Other refusals: `422 invalid_request` (a
//! body that is not the expected JSON), `422 nothing_chosen` and
//! `422 unknown_thing` (`add` with ids the last list did not offer as
//! ready), `409 busy` (a request for this sign-in is running and another
//! is already waiting); the sign-in stays as it was.
//!
//! This module is brand-free: an app is an `Arc<dyn AccountProvider>` the
//! embedder passes in, and its name and instructions are data.
//!
//! - A sign-in ([`AccountFlow`]) is used by one request at a time; requests
//!   run in a task of their own, so a panel that goes away mid-request
//!   never leaves a sign-in (or an addition) half-way.
//! - At most [`MAX_ACCOUNT_SESSIONS`] sign-ins exist (a new one drops the
//!   oldest); one nobody touched for [`ACCOUNT_SESSION_IDLE_SECS`] is
//!   dropped. Whatever a sign-in learned from the app's service dies with
//!   it: when it finishes, fails, is cancelled or expires.
//! - `add` adds every chosen device and saves it, or adds nothing
//!   (`Runtime::add_devices`). A sign-in may first ask something about
//!   what was chosen (`AccountFlow::more_to_ask`, an optional key say):
//!   `add` then answers with that `ask`, and the devices are added once it
//!   is answered or skipped. What a sign-in hands over holds device
//!   secrets: it goes to the runtime and the store, never into a response
//!   or a log.
//! - One sign-in hands over its devices at a time, and a device that is
//!   already in the home is not added again: two sign-ins that found the
//!   same lamp add it once, and `done { added }` says what was really
//!   added.
//! - A sign-in that was dropped (cancelled, idle, made room for a newer
//!   one) adds nothing, even if its `add` was already running: that
//!   request answers `404 gone`.
//! - [`MAX_REFUSED_ANSWERS`] refused answers end a sign-in.
//! - Apps that bring in real devices are only offered while the home's
//!   config store is durable; made-up ones (development) always are.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;
use subtle::ConstantTimeEq;
use tokio::time::{Instant, sleep_until, timeout};
use vesta_core::{
    ACCOUNT_SESSION_IDLE_SECS, AccountAnswer, AccountChoice, AccountFailure, AccountFlow,
    AccountProvider, AccountProviderInfo, AccountProviders, AccountSession, AccountStep, FlowStep,
    FoundStatus, MAX_ACCOUNT_ANSWER_CHARS, MAX_ACCOUNT_SESSIONS,
};

use crate::auth::{Identity, Role};
use crate::qr;
use crate::runtime::{AddError, Runtime};

const SESSION_ID_BYTES: usize = 32;
const IDLE: Duration = Duration::from_secs(ACCOUNT_SESSION_IDLE_SECS);
/// Bodies here are an answer or a list of ids.
const MAX_BODY_BYTES: usize = 16 * 1024;
/// A sign-in that does not answer in time is treated as "the app's service
/// could not be reached", so one stuck request never blocks the panel.
const STEP_TIMEOUT: Duration = Duration::from_secs(20);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
const FINISH_TIMEOUT: Duration = Duration::from_secs(90);
/// Refused answers a sign-in takes before it fails.
const MAX_REFUSED_ANSWERS: u8 = 5;

/// The apps on offer and the sign-ins in progress.
pub(crate) struct Accounts {
    runtime: Arc<Runtime>,
    /// Apps that bring in real devices. Set by the embedder before serving;
    /// offered only while the home's config store is durable.
    providers: RwLock<Vec<Arc<dyn AccountProvider>>>,
    /// Made-up apps (development): always offered.
    demo_providers: RwLock<Vec<Arc<dyn AccountProvider>>>,
    /// Never held across an `.await`.
    sessions: Mutex<Sessions>,
    /// One sign-in hands over its devices at a time (`finish`, then adding
    /// them), so the second of two that found the same device finds it in
    /// the home already.
    adding: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Default)]
struct Sessions {
    /// Oldest first.
    list: Vec<Session>,
    /// A task is waiting to drop idle sign-ins.
    reaping: bool,
}

struct Session {
    id: String,
    provider: AccountProviderInfo,
    touched: Instant,
    /// Held for a whole request: a sign-in does one thing at a time.
    state: Arc<tokio::sync::Mutex<SignIn>>,
    /// A request is already waiting for the one that is running.
    waiting: Arc<AtomicBool>,
    /// Set when the sign-in is dropped, however that happens, so a request
    /// that is still running adds nothing.
    dropped: Arc<AtomicBool>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

enum SignIn {
    Open {
        flow: Box<dyn AccountFlow>,
        /// The things the last list offered as ready.
        offered: Vec<String>,
        /// What the person chose, while the sign-in asks something about
        /// it before handing it over.
        chosen: Option<Vec<String>>,
        /// Answers refused so far.
        refused: u8,
    },
    /// Finished or failed. The sign-in itself is gone; the panel can still
    /// read how it ended.
    Ended(AccountStep),
}

/// What a request asks of a sign-in. No `Debug`: an answer may be a secret.
enum Ask {
    Show,
    Answer(String),
    Skip,
    Add(Vec<String>),
}

/// A request that changed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refused {
    UnknownProvider,
    Gone,
    NothingChosen,
    UnknownThing,
    NothingToSkip,
    Busy,
    Unavailable,
}

/// What a request needs besides the sign-in itself.
struct Work {
    runtime: Arc<Runtime>,
    adding: Arc<tokio::sync::Mutex<()>>,
    dropped: Arc<AtomicBool>,
}

impl Work {
    fn dropped(&self) -> bool {
        self.dropped.load(Ordering::Acquire)
    }
}

impl Accounts {
    pub(crate) fn new(runtime: Arc<Runtime>) -> Self {
        Self {
            runtime,
            providers: RwLock::new(Vec::new()),
            demo_providers: RwLock::new(Vec::new()),
            sessions: Mutex::new(Sessions::default()),
            adding: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub(crate) fn set_demo_providers(&self, providers: Vec<Arc<dyn AccountProvider>>) {
        *self
            .demo_providers
            .write()
            .unwrap_or_else(PoisonError::into_inner) = providers;
    }

    /// The apps on offer right now. Real ones only while what they add is
    /// saved for good: "done" must never be followed by devices that are
    /// gone after a restart.
    fn offered(&self) -> Vec<Arc<dyn AccountProvider>> {
        let mut offered = Vec::new();
        if self.runtime.saves_durably() {
            offered.extend(
                self.providers
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .cloned(),
            );
        }
        offered.extend(
            self.demo_providers
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .cloned(),
        );
        offered
    }

    pub(crate) fn set_providers(&self, providers: Vec<Arc<dyn AccountProvider>>) {
        *self
            .providers
            .write()
            .unwrap_or_else(PoisonError::into_inner) = providers;
    }

    fn providers(&self) -> AccountProviders {
        AccountProviders {
            providers: self
                .offered()
                .iter()
                .map(|provider| provider.info())
                .collect(),
        }
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, Sessions> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a sign-in with `provider_id` and answers its first step.
    async fn begin(self: &Arc<Self>, provider_id: &str) -> Result<AccountSession, Refused> {
        let provider = self
            .offered()
            .into_iter()
            .find(|provider| provider.info().id == provider_id)
            .ok_or(Refused::UnknownProvider)?;
        let id = new_session_id()?;
        let state = match provider.begin(self.runtime.device_configs()).await {
            Ok(flow) => SignIn::Open {
                flow,
                offered: Vec::new(),
                chosen: None,
                refused: 0,
            },
            Err(reason) => SignIn::Ended(AccountStep::Failed { reason }),
        };
        {
            let mut sessions = self.sessions();
            sessions.prune();
            while sessions.list.len() >= MAX_ACCOUNT_SESSIONS {
                sessions.list.remove(0);
            }
            sessions.list.push(Session {
                id: id.clone(),
                provider: provider.info(),
                touched: Instant::now(),
                state: Arc::new(tokio::sync::Mutex::new(state)),
                waiting: Arc::new(AtomicBool::new(false)),
                dropped: Arc::new(AtomicBool::new(false)),
            });
            if !sessions.reaping {
                sessions.reaping = true;
                tokio::spawn(reap(Arc::downgrade(self)));
            }
        }
        self.ask(&id, Ask::Show).await
    }

    /// Runs one request against a sign-in, after the request already
    /// running on it, if any. Only one may wait: more are refused
    /// (`busy`) rather than queued without limit.
    async fn ask(&self, id: &str, ask: Ask) -> Result<AccountSession, Refused> {
        let (provider, state, waiting, dropped) = {
            let mut sessions = self.sessions();
            sessions.prune();
            let session = sessions
                .list
                .iter_mut()
                .find(|session| bool::from(session.id.as_bytes().ct_eq(id.as_bytes())))
                .ok_or(Refused::Gone)?;
            session.touched = Instant::now();
            (
                session.provider.clone(),
                Arc::clone(&session.state),
                Arc::clone(&session.waiting),
                Arc::clone(&session.dropped),
            )
        };
        let running = match Arc::clone(&state).try_lock_owned() {
            Ok(guard) => Some(guard),
            Err(_) if waiting.swap(true, Ordering::AcqRel) => return Err(Refused::Busy),
            Err(_) => None,
        };
        let work = Work {
            runtime: Arc::clone(&self.runtime),
            adding: Arc::clone(&self.adding),
            dropped,
        };
        // In a task of its own: it runs to the end even if the panel goes
        // away, so devices are never saved without going live.
        let step = tokio::spawn(async move {
            let mut state = match running {
                Some(guard) => guard,
                None => {
                    let guard = state.lock_owned().await;
                    waiting.store(false, Ordering::Release);
                    guard
                }
            };
            answer(&work, &mut state, ask).await
        })
        .await
        .map_err(|error| {
            tracing::error!(%error, "a sign-in request failed");
            Refused::Unavailable
        })??;
        Ok(AccountSession {
            id: id.to_owned(),
            provider,
            step,
        })
    }

    /// Drops a sign-in (and what it learned). Unknown ids are fine.
    fn cancel(&self, id: &str) {
        self.sessions()
            .list
            .retain(|session| !bool::from(session.id.as_bytes().ct_eq(id.as_bytes())));
    }
}

impl Sessions {
    /// Drops idle sign-ins. Returns when the next one goes idle.
    fn prune(&mut self) -> Option<Instant> {
        let now = Instant::now();
        self.list.retain(|session| session.touched + IDLE > now);
        self.list.iter().map(|session| session.touched + IDLE).min()
    }
}

/// Drops idle sign-ins when their time comes, not only when someone next
/// uses the API. Ends when there are none left.
async fn reap(accounts: std::sync::Weak<Accounts>) {
    loop {
        let next = {
            let Some(accounts) = accounts.upgrade() else {
                return;
            };
            let mut sessions = accounts.sessions();
            match sessions.prune() {
                Some(next) => next,
                None => {
                    sessions.reaping = false;
                    return;
                }
            }
        };
        sleep_until(next).await;
    }
}

fn new_session_id() -> Result<String, Refused> {
    let mut bytes = [0_u8; SESSION_ID_BYTES];
    getrandom::fill(&mut bytes).map_err(|error| {
        tracing::error!(%error, "no randomness for a sign-in id");
        Refused::Unavailable
    })?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

async fn answer(work: &Work, state: &mut SignIn, ask: Ask) -> Result<AccountStep, Refused> {
    match ask {
        Ask::Show => Ok(show(state).await),
        Ask::Answer(value) => {
            let SignIn::Open {
                flow,
                refused: refusals,
                ..
            } = state
            else {
                return Ok(show(state).await);
            };
            let refused = if value.chars().count() > MAX_ACCOUNT_ANSWER_CHARS {
                Some(AccountFailure::WrongAnswer)
            } else {
                match timeout(ANSWER_TIMEOUT, flow.answer(&value)).await {
                    Ok(Ok(())) => None,
                    Ok(Err(reason)) => Some(reason),
                    Err(_) => Some(AccountFailure::Offline),
                }
            };
            if let Some(reason) = refused {
                *refusals += 1;
                if *refusals >= MAX_REFUSED_ANSWERS {
                    // Enough guesses: the sign-in is over.
                    let step = failed(reason);
                    *state = SignIn::Ended(step.clone());
                    return Ok(step);
                }
            }
            if refused.is_none()
                && matches!(
                    state,
                    SignIn::Open {
                        chosen: Some(_),
                        ..
                    }
                )
            {
                // The answer a choice was waiting for: go on with it.
                return proceed(work, state).await;
            }
            let mut step = show(state).await;
            if let (Some(reason), AccountStep::Ask { error, .. }) = (refused, &mut step) {
                error.get_or_insert(reason);
            }
            Ok(step)
        }
        Ask::Skip => {
            let SignIn::Open { flow, .. } = state else {
                return Ok(show(state).await);
            };
            match timeout(ANSWER_TIMEOUT, flow.skip()).await {
                Ok(Ok(())) => {}
                // The step offers no way to go on without an answer: the
                // sign-in stays as it was.
                Ok(Err(_)) => return Err(Refused::NothingToSkip),
                Err(_) => {
                    let step = failed(AccountFailure::Offline);
                    *state = SignIn::Ended(step.clone());
                    return Ok(step);
                }
            }
            if matches!(
                state,
                SignIn::Open {
                    chosen: Some(_),
                    ..
                }
            ) {
                return proceed(work, state).await;
            }
            Ok(show(state).await)
        }
        Ask::Add(things) => {
            let SignIn::Open {
                offered, chosen, ..
            } = state
            else {
                return Ok(show(state).await);
            };
            if things.is_empty() {
                return Err(Refused::NothingChosen);
            }
            if things.iter().any(|thing| !offered.contains(thing)) {
                return Err(Refused::UnknownThing);
            }
            *chosen = Some(things);
            proceed(work, state).await
        }
    }
}

/// Goes on with what the person chose: asks what the sign-in still wants to
/// know about it, else hands it over.
async fn proceed(work: &Work, state: &mut SignIn) -> Result<AccountStep, Refused> {
    let SignIn::Open {
        flow,
        chosen: Some(things),
        ..
    } = state
    else {
        return Ok(show(state).await);
    };
    let things = things.clone();
    match timeout(ANSWER_TIMEOUT, flow.more_to_ask(&things)).await {
        Ok(Ok(true)) => return Ok(show(state).await),
        Ok(Ok(false)) => {}
        Ok(Err(reason)) => {
            let step = failed(reason);
            *state = SignIn::Ended(step.clone());
            return Ok(step);
        }
        Err(_) => {
            let step = failed(AccountFailure::Offline);
            *state = SignIn::Ended(step.clone());
            return Ok(step);
        }
    }
    hand_over(work, state, &things).await
}

/// Asks the sign-in for the chosen devices' entries and adds them. The
/// sign-in is over afterwards, however it went.
async fn hand_over(
    work: &Work,
    state: &mut SignIn,
    things: &[String],
) -> Result<AccountStep, Refused> {
    let SignIn::Open { flow, .. } = state else {
        return Ok(show(state).await);
    };
    // One sign-in at a time from here to the end.
    let _adding = work.adding.lock().await;
    if work.dropped() {
        *state = SignIn::Ended(failed(AccountFailure::Gone));
        return Err(Refused::Gone);
    }
    let finished = timeout(FINISH_TIMEOUT, flow.finish(things)).await;
    // Dropped while the app's service was answering: add nothing.
    if work.dropped() {
        *state = SignIn::Ended(failed(AccountFailure::Gone));
        return Err(Refused::Gone);
    }
    let step = match finished {
        Err(_) => failed(AccountFailure::Offline),
        Ok(Err(reason)) => failed(reason),
        Ok(Ok(devices)) if devices.is_empty() => failed(AccountFailure::NothingFound),
        Ok(Ok(devices)) => match work.runtime.add_devices(devices).await {
            Ok(added) => AccountStep::Done {
                added: u32::try_from(added).unwrap_or(u32::MAX),
            },
            Err(AddError::Store(error)) => {
                tracing::error!("could not save the new devices: {error:#}");
                failed(AccountFailure::SaveFailed)
            }
            Err(AddError::Build(error)) => {
                tracing::error!(%error, "a sign-in handed over a device that cannot be built");
                failed(AccountFailure::Other)
            }
            Err(AddError::NoFreeId) => {
                tracing::error!("no free id for a new device");
                failed(AccountFailure::Other)
            }
        },
    };
    // Either way the sign-in is over: drop it and what it learned.
    *state = SignIn::Ended(step.clone());
    Ok(step)
}

const fn failed(reason: AccountFailure) -> AccountStep {
    AccountStep::Failed { reason }
}

/// Asks the sign-in what to show now. A sign-in that failed is dropped.
async fn show(state: &mut SignIn) -> AccountStep {
    let (flow, offered) = match state {
        SignIn::Open { flow, offered, .. } => (flow, offered),
        SignIn::Ended(step) => return step.clone(),
    };
    let step = match timeout(STEP_TIMEOUT, flow.step()).await {
        Ok(FlowStep::Ask {
            title,
            help,
            input,
            error,
        }) => AccountStep::Ask {
            title,
            help,
            input,
            error,
        },
        Ok(FlowStep::Scan {
            title,
            help,
            payload,
            expires_at,
        }) => match qr::qr_matrix(&payload) {
            Ok(qr) => AccountStep::Scan {
                title,
                help,
                qr,
                expires_at,
            },
            // Never log the payload: whoever scans it signs in.
            Err(_) => {
                tracing::error!("a sign-in's code does not fit in a QR code");
                failed(AccountFailure::Other)
            }
        },
        Ok(FlowStep::Working { title }) => AccountStep::Working { title },
        Ok(FlowStep::Review { found }) => {
            *offered = found
                .iter()
                .filter(|thing| thing.status == FoundStatus::Ready)
                .map(|thing| thing.id.clone())
                .collect();
            AccountStep::Review { found }
        }
        Ok(FlowStep::Failed { reason }) => failed(reason),
        Err(_) => failed(AccountFailure::Offline),
    };
    if matches!(step, AccountStep::Failed { .. }) {
        *state = SignIn::Ended(step.clone());
    }
    step
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub(crate) fn routes<S>(accounts: Arc<Accounts>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/v1/accounts", get(list))
        .route("/api/v1/accounts/{provider}/sessions", post(begin))
        .route("/api/v1/account-sessions/{id}", get(session).delete(cancel))
        .route("/api/v1/account-sessions/{id}/answer", post(give_answer))
        .route("/api/v1/account-sessions/{id}/skip", post(skip))
        .route("/api/v1/account-sessions/{id}/add", post(add))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .route_layer(middleware::from_fn(admin_only))
        .with_state(accounts)
}

/// Error body, the same shape as the rest of the API.
#[derive(Serialize)]
struct ApiError {
    error: &'static str,
}

fn refuse(status: StatusCode, error: &'static str) -> Response {
    (status, no_store(), Json(ApiError { error })).into_response()
}

/// A sign-in's steps (a code to scan, what the app knows) are never cached.
fn no_store() -> [(axum::http::HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        match self {
            Self::UnknownProvider => refuse(StatusCode::NOT_FOUND, "unknown_provider"),
            Self::Gone => refuse(StatusCode::NOT_FOUND, "gone"),
            Self::NothingChosen => refuse(StatusCode::UNPROCESSABLE_ENTITY, "nothing_chosen"),
            Self::UnknownThing => refuse(StatusCode::UNPROCESSABLE_ENTITY, "unknown_thing"),
            Self::NothingToSkip => refuse(StatusCode::UNPROCESSABLE_ENTITY, "nothing_to_skip"),
            Self::Busy => refuse(StatusCode::CONFLICT, "busy"),
            Self::Unavailable => refuse(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
        }
    }
}

fn respond(result: Result<AccountSession, Refused>) -> Response {
    match result {
        Ok(session) => (no_store(), Json(session)).into_response(),
        Err(refused) => refused.into_response(),
    }
}

/// Bringing devices into the home is for admins. The identity comes from
/// the API's session layer; without one nothing here is reachable.
async fn admin_only(request: Request, next: Next) -> Response {
    let admin = request
        .extensions()
        .get::<Identity>()
        .is_some_and(|identity| identity.role == Role::Admin);
    if admin {
        next.run(request).await
    } else {
        refuse(StatusCode::FORBIDDEN, "not_allowed")
    }
}

async fn list(State(accounts): State<Arc<Accounts>>) -> Response {
    (no_store(), Json(accounts.providers())).into_response()
}

async fn begin(State(accounts): State<Arc<Accounts>>, Path(provider): Path<String>) -> Response {
    respond(accounts.begin(&provider).await)
}

async fn session(State(accounts): State<Arc<Accounts>>, Path(id): Path<String>) -> Response {
    respond(accounts.ask(&id, Ask::Show).await)
}

async fn give_answer(
    State(accounts): State<Arc<Accounts>>,
    Path(id): Path<String>,
    body: Result<Json<AccountAnswer>, JsonRejection>,
) -> Response {
    let Ok(Json(AccountAnswer { value })) = body else {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request");
    };
    respond(accounts.ask(&id, Ask::Answer(value)).await)
}

async fn skip(State(accounts): State<Arc<Accounts>>, Path(id): Path<String>) -> Response {
    respond(accounts.ask(&id, Ask::Skip).await)
}

async fn add(
    State(accounts): State<Arc<Accounts>>,
    Path(id): Path<String>,
    body: Result<Json<AccountChoice>, JsonRejection>,
) -> Response {
    let Ok(Json(AccountChoice { things })) = body else {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request");
    };
    respond(accounts.ask(&id, Ask::Add(things)).await)
}

async fn cancel(State(accounts): State<Arc<Accounts>>, Path(id): Path<String>) -> StatusCode {
    accounts.cancel(&id);
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use axum::Extension;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use tokio::task::JoinSet;
    use tower::ServiceExt;
    use vesta_core::HubConfig;
    use vesta_drivers::Registry;

    use super::*;
    use crate::HubOptions;
    use crate::auth::IdentityKind;

    const HOME: &str = r#"{ "schema_version": 1, "home_name": "Test Home", "devices": [] }"#;

    fn accounts(tasks: &mut JoinSet<()>) -> Arc<Accounts> {
        let runtime = Runtime::start(
            &HubConfig::from_json(HOME).unwrap(),
            &Registry::builtin(),
            &HubOptions::default(),
            tasks,
        );
        let accounts = Arc::new(Accounts::new(runtime));
        accounts.set_demo_providers(vesta_drivers::demo_account_providers());
        accounts
    }

    async fn status_as(router: &Router, role: Option<Role>, method: &str, uri: &str) -> StatusCode {
        let mut router = router.clone();
        if let Some(role) = role {
            router = router.layer(Extension(Identity {
                kind: IdentityKind::Dev,
                role,
            }));
        }
        let request = HttpRequest::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        router.oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn only_admins_get_in() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        let router: Router = routes(Arc::clone(&accounts));
        let calls = [
            ("GET", "/api/v1/accounts"),
            ("POST", "/api/v1/accounts/demo_app/sessions"),
            ("GET", "/api/v1/account-sessions/x"),
            ("POST", "/api/v1/account-sessions/x/answer"),
            ("POST", "/api/v1/account-sessions/x/add"),
            ("DELETE", "/api/v1/account-sessions/x"),
        ];
        for role in [Some(Role::Member), Some(Role::Guest), None] {
            for (method, uri) in calls {
                assert_eq!(
                    status_as(&router, role, method, uri).await,
                    StatusCode::FORBIDDEN,
                    "{role:?} {method} {uri}"
                );
            }
        }
        assert!(accounts.sessions().list.is_empty(), "nothing was started");

        assert_eq!(
            status_as(&router, Some(Role::Admin), "GET", "/api/v1/accounts").await,
            StatusCode::OK
        );
        assert_eq!(
            status_as(
                &router,
                Some(Role::Admin),
                "POST",
                "/api/v1/accounts/demo_app/sessions"
            )
            .await,
            StatusCode::OK
        );
    }

    #[tokio::test(start_paused = true)]
    async fn keeps_few_sessions_and_drops_idle_ones() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        let mut ids = Vec::new();
        for _ in 0..=MAX_ACCOUNT_SESSIONS {
            ids.push(accounts.begin("demo_app").await.unwrap().id);
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        assert_eq!(accounts.sessions().list.len(), MAX_ACCOUNT_SESSIONS);
        assert_eq!(
            accounts.ask(&ids[0], Ask::Show).await.err(),
            Some(Refused::Gone),
            "the oldest made room"
        );
        assert!(ids.iter().all(|id| id.len() >= 43), "256 random bits");

        // Using one keeps it; the rest go idle and are dropped without
        // anyone asking for them.
        tokio::time::advance(IDLE - Duration::from_secs(30)).await;
        accounts.ask(&ids[1], Ask::Show).await.unwrap();
        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::task::yield_now().await;
        assert_eq!(accounts.sessions().list.len(), 1);
        accounts.ask(&ids[1], Ask::Show).await.unwrap();

        tokio::time::advance(IDLE + Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        let sessions = accounts.sessions();
        assert!(sessions.list.is_empty());
        assert!(!sessions.reaping);
    }

    #[tokio::test]
    async fn cancelling_drops_the_sign_in() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        let id = accounts.begin("demo_app").await.unwrap().id;
        let state = Arc::downgrade(&accounts.sessions().list[0].state);
        accounts.cancel(&id);
        accounts.cancel("unknown");
        assert!(state.upgrade().is_none(), "the sign-in itself is gone");
        assert_eq!(
            accounts.ask(&id, Ask::Show).await.err(),
            Some(Refused::Gone)
        );
        assert_eq!(
            accounts.begin("nope").await.err(),
            Some(Refused::UnknownProvider)
        );
    }
}
