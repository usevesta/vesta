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
//! | `POST /api/v1/account-sessions/{id}/add` | `AccountSession`: `done { added }` (with `new_things`) or `failed`, or an `ask` about what was chosen |
//! | `POST /api/v1/account-sessions/{id}/wifi` | `AccountSession`: the next step, after the home's Wi-Fi was given to a new device (`WifiAnswer`) · `422 not_asked`, `nothing_kept` · `403 not_confirmed`, `not_at_home` |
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
//!
//! **Something new** (`docs/architecture/new-devices.md`): a provider whose
//! way in is [`AddWay::NewNearby`], [`AddWay::Code`] or [`AddWay::Shared`]
//! is started, and given the home's Wi-Fi, only on the home network, never
//! from away (`403 not_at_home`); one [`AddWay::NewNearby`] at a time per
//! home (`409 one_at_a_time`; the same caller starting again replaces its
//! own). The Wi-Fi step is the Hub's: the password a phone typed is kept
//! in memory only, for that phone, for [`KEEP_WIFI`] after its last use,
//! and used again only when the phone says its own face or fingerprint
//! check just passed (`confirmed`); it is never in an answer or a log. A
//! flow's [`AccountFlow::saved`] work runs in a task of its own once its
//! devices are saved, whatever happens to the session; a flow dropped
//! before that is told ([`AccountFlow::cancel`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use axum::Extension;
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
use vesta_core::LocalizedText;
use vesta_core::account::{
    AddWay, AddedDevice, MAX_WIFI_NAME_BYTES, MAX_WIFI_PASSWORD_CHARS, NewStep, WifiAnswer,
    WifiCredentials, WifiPassword,
};
use vesta_core::{
    ACCOUNT_SESSION_IDLE_SECS, AccountAnswer, AccountChoice, AccountFailure, AccountFlow,
    AccountProvider, AccountProviderInfo, AccountProviders, AccountSession, AccountStep, FlowStep,
    FoundStatus, MAX_ACCOUNT_ANSWER_CHARS, MAX_ACCOUNT_SESSIONS,
};

use crate::auth::{Identity, IdentityKind, Role};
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
/// How long the Hub keeps a Wi-Fi password a phone typed, after its last
/// use (`new-devices.md`, decision 3).
pub(crate) const KEEP_WIFI: Duration = Duration::from_secs(60 * 60);
/// A flow told it was dropped has this long to undo what it can.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

/// Who started a sign-in: the Wi-Fi a phone typed is kept for that phone.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Starter {
    Dev,
    Panel,
    Phone(String),
}

impl Starter {
    fn of(identity: &Identity) -> Self {
        match &identity.kind {
            IdentityKind::Dev => Self::Dev,
            IdentityKind::LocalPanel => Self::Panel,
            IdentityKind::Phone { id, .. } => Self::Phone(id.clone()),
        }
    }
}

fn away(identity: &Identity) -> bool {
    matches!(identity.kind, IdentityKind::Phone { away: true, .. })
}

/// A Wi-Fi password a phone typed, kept in memory for its next device.
struct KeptWifi {
    starter: Starter,
    network: String,
    password: WifiPassword,
    used: Instant,
}

/// The Wi-Fi passwords kept. Never written anywhere, never in an answer.
#[derive(Default)]
pub(crate) struct Kept(Mutex<Vec<KeptWifi>>);

impl Kept {
    fn list(&self) -> std::sync::MutexGuard<'_, Vec<KeptWifi>> {
        let mut list = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        list.retain(|kept| kept.used + KEEP_WIFI > now);
        list
    }

    fn keep(&self, starter: &Starter, network: &str, password: WifiPassword) {
        let mut list = self.list();
        list.retain(|kept| !(kept.starter == *starter && kept.network == network));
        list.push(KeptWifi {
            starter: starter.clone(),
            network: network.to_owned(),
            password,
            used: Instant::now(),
        });
    }

    /// The password `starter` typed for `network`, if still kept; its use
    /// counts as a new use.
    fn take(&self, starter: &Starter, network: &str) -> Option<WifiPassword> {
        let mut list = self.list();
        let kept = list
            .iter_mut()
            .find(|kept| kept.starter == *starter && kept.network == network)?;
        kept.used = Instant::now();
        Some(kept.password.clone())
    }

    /// Which of `networks` `starter` has a password kept for.
    fn which(&self, starter: &Starter, networks: &[Option<String>]) -> Option<String> {
        let list = self.list();
        list.iter()
            .filter(|kept| kept.starter == *starter)
            .find(|kept| networks.iter().flatten().any(|name| *name == kept.network))
            .map(|kept| kept.network.clone())
    }

    fn forget(&self, starter: &Starter, network: &str) {
        self.list()
            .retain(|kept| !(kept.starter == *starter && kept.network == network));
    }
}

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
    /// Wi-Fi passwords phones typed, for their next device.
    kept: Arc<Kept>,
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
    starter: Starter,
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
        /// What the last step shown was, for what an answer means.
        showing: Showing,
        /// The network last given to the device: its kept password is
        /// forgotten when the device could not join with it.
        wifi: Option<String>,
        /// The step of something new shown last, if it was one.
        new_step: Option<NewStep>,
    },
    /// Finished or failed. The sign-in itself is gone; the panel can still
    /// read how it ended (with the step of something new it stopped at),
    /// and which things it added.
    Ended(AccountStep, Option<Vec<String>>, Option<NewStep>),
}

/// The kind of step last shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Showing {
    Other,
    Pick,
    Wifi,
}

/// What a request asks of a sign-in. No `Debug`: an answer may be a secret.
enum Ask {
    Show,
    Answer(String),
    Skip,
    Add(Vec<String>),
    Wifi(WifiAnswer),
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
    NotAtHome,
    OneAtATime,
    NotAsked,
    NothingKept,
    NotConfirmed,
    InvalidRequest,
}

/// What a request needs besides the sign-in itself.
struct Work {
    runtime: Arc<Runtime>,
    adding: Arc<tokio::sync::Mutex<()>>,
    dropped: Arc<AtomicBool>,
    kept: Arc<Kept>,
    starter: Starter,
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
            kept: Arc::new(Kept::default()),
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

    /// Starts a sign-in with `provider_id` for `identity` and answers its
    /// first step.
    async fn begin(
        self: &Arc<Self>,
        provider_id: &str,
        identity: &Identity,
    ) -> Result<AccountSession, Refused> {
        let provider = self
            .offered()
            .into_iter()
            .find(|provider| provider.info().id == provider_id)
            .ok_or(Refused::UnknownProvider)?;
        let info = provider.info();
        let starter = Starter::of(identity);
        if info.way().at_home_only() && away(identity) {
            return Err(Refused::NotAtHome);
        }
        if info.way() == AddWay::NewNearby {
            // One at a time per home; the same caller starting again
            // replaces its own.
            let mut sessions = self.sessions();
            let mut retired = Vec::new();
            let mut other = false;
            for session in &sessions.list {
                if session.provider.way() != AddWay::NewNearby || ended(session) {
                    continue;
                }
                if session.starter == starter {
                    retired.push(session.id.clone());
                } else {
                    other = true;
                }
            }
            if other {
                return Err(Refused::OneAtATime);
            }
            let dropped = sessions.take(&retired);
            drop(sessions);
            retire(dropped);
        }
        let id = new_session_id()?;
        let state = match provider.begin(self.runtime.device_configs()).await {
            Ok(flow) => SignIn::Open {
                flow,
                offered: Vec::new(),
                chosen: None,
                refused: 0,
                showing: Showing::Other,
                wifi: None,
                new_step: None,
            },
            Err(reason) => SignIn::Ended(AccountStep::Failed { reason }, None, None),
        };
        {
            let mut sessions = self.sessions();
            let mut gone = sessions.prune();
            while sessions.list.len() >= MAX_ACCOUNT_SESSIONS {
                gone.push(sessions.list.remove(0));
            }
            sessions.list.push(Session {
                id: id.clone(),
                provider: info,
                starter,
                touched: Instant::now(),
                state: Arc::new(tokio::sync::Mutex::new(state)),
                waiting: Arc::new(AtomicBool::new(false)),
                dropped: Arc::new(AtomicBool::new(false)),
            });
            if !sessions.reaping {
                sessions.reaping = true;
                tokio::spawn(reap(Arc::downgrade(self)));
            }
            drop(sessions);
            retire(gone);
        }
        self.ask(&id, Ask::Show).await
    }

    /// Runs one request against a sign-in, after the request already
    /// running on it, if any. Only one may wait: more are refused
    /// (`busy`) rather than queued without limit.
    async fn ask(&self, id: &str, ask: Ask) -> Result<AccountSession, Refused> {
        let (provider, starter, state, waiting, dropped) = {
            let mut sessions = self.sessions();
            let gone = sessions.prune();
            let session = sessions
                .list
                .iter_mut()
                .find(|session| bool::from(session.id.as_bytes().ct_eq(id.as_bytes())));
            let found = session.map(|session| {
                session.touched = Instant::now();
                (
                    session.provider.clone(),
                    session.starter.clone(),
                    Arc::clone(&session.state),
                    Arc::clone(&session.waiting),
                    Arc::clone(&session.dropped),
                )
            });
            drop(sessions);
            retire(gone);
            found.ok_or(Refused::Gone)?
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
            kept: Arc::clone(&self.kept),
            starter,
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
            let step = answer(&work, &mut state, ask).await?;
            let (new_things, new_step) = match &*state {
                SignIn::Ended(_, new_things, new_step) => (new_things.clone(), new_step.clone()),
                SignIn::Open { new_step, .. } => (None, new_step.clone()),
            };
            Ok::<_, Refused>((step, new_things, new_step))
        })
        .await
        .map_err(|error| {
            tracing::error!(%error, "a sign-in request failed");
            Refused::Unavailable
        })??;
        let (step, new_things, new_step) = step;
        Ok(AccountSession {
            id: id.to_owned(),
            provider,
            step,
            new_things,
            new_step,
        })
    }

    /// Drops a sign-in (and what it learned), telling its flow first. Unknown
    /// ids are fine.
    async fn cancel(&self, id: &str) {
        let gone = {
            let mut sessions = self.sessions();
            let ids: Vec<String> = sessions
                .list
                .iter()
                .filter(|session| bool::from(session.id.as_bytes().ct_eq(id.as_bytes())))
                .map(|session| session.id.clone())
                .collect();
            sessions.take(&ids)
        };
        for session in gone {
            let state = Arc::clone(&session.state);
            drop(session);
            tell_cancelled(state).await;
        }
    }
}

/// Whether a sign-in has ended (a running request counts as open).
fn ended(session: &Session) -> bool {
    session
        .state
        .try_lock()
        .is_ok_and(|state| matches!(*state, SignIn::Ended(..)))
}

/// Tells an open flow it was dropped before it handed anything over, so
/// it can undo what it did on a device; then drops it.
async fn tell_cancelled(state: Arc<tokio::sync::Mutex<SignIn>>) {
    let mut state = state.lock_owned().await;
    if let SignIn::Open { flow, .. } = &mut *state {
        let _ = timeout(CANCEL_TIMEOUT, flow.cancel()).await;
    }
}

/// Drops sign-ins taken out of the list, telling their flows, in a task of
/// its own (the caller may hold a lock).
fn retire(gone: Vec<Session>) {
    for session in gone {
        let state = Arc::clone(&session.state);
        drop(session);
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(tell_cancelled(state));
        }
    }
}

impl Sessions {
    /// Takes idle sign-ins out of the list and returns them.
    fn prune(&mut self) -> Vec<Session> {
        let now = Instant::now();
        let (kept, gone): (Vec<Session>, Vec<Session>) = std::mem::take(&mut self.list)
            .into_iter()
            .partition(|session| session.touched + IDLE > now);
        self.list = kept;
        gone
    }

    /// When the next sign-in goes idle.
    fn next_idle(&self) -> Option<Instant> {
        self.list.iter().map(|session| session.touched + IDLE).min()
    }

    /// Takes these sign-ins out of the list.
    fn take(&mut self, ids: &[String]) -> Vec<Session> {
        let (gone, kept): (Vec<Session>, Vec<Session>) = std::mem::take(&mut self.list)
            .into_iter()
            .partition(|session| ids.contains(&session.id));
        self.list = kept;
        gone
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
            let gone = sessions.prune();
            let next = sessions.next_idle();
            if next.is_none() {
                sessions.reaping = false;
            }
            drop(sessions);
            retire(gone);
            match next {
                Some(next) => next,
                None => return,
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
        Ask::Show => Ok(show(work, state).await),
        Ask::Answer(value) => {
            let SignIn::Open {
                flow,
                refused: refusals,
                showing,
                ..
            } = state
            else {
                return Ok(show(work, state).await);
            };
            let refused = if value.chars().count() > MAX_ACCOUNT_ANSWER_CHARS {
                Some(AccountFailure::WrongAnswer)
            } else {
                let answered = if *showing == Showing::Pick {
                    timeout(ANSWER_TIMEOUT, flow.pick(&value)).await
                } else {
                    timeout(ANSWER_TIMEOUT, flow.answer(&value)).await
                };
                match answered {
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
                    *state = SignIn::Ended(step.clone(), None, None);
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
            let mut step = show(work, state).await;
            if let (Some(reason), AccountStep::Ask { error, .. }) = (refused, &mut step) {
                error.get_or_insert(reason);
            }
            Ok(step)
        }
        Ask::Skip => {
            let SignIn::Open { flow, .. } = state else {
                return Ok(show(work, state).await);
            };
            match timeout(ANSWER_TIMEOUT, flow.skip()).await {
                Ok(Ok(())) => {}
                // The step offers no way to go on without an answer: the
                // sign-in stays as it was.
                Ok(Err(_)) => return Err(Refused::NothingToSkip),
                Err(_) => {
                    let step = failed(AccountFailure::Offline);
                    *state = SignIn::Ended(step.clone(), None, None);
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
            Ok(show(work, state).await)
        }
        Ask::Wifi(wifi) => give_wifi(work, state, wifi).await,
        Ask::Add(things) => {
            let SignIn::Open {
                offered, chosen, ..
            } = state
            else {
                return Ok(show(work, state).await);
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

/// A Wi-Fi password: exactly as typed, at most [`MAX_WIFI_PASSWORD_CHARS`],
/// nothing invisible that a person cannot have meant.
fn valid_password(password: &str) -> bool {
    !password.is_empty()
        && password.chars().count() <= MAX_WIFI_PASSWORD_CHARS
        && !password.chars().any(char::is_control)
}

fn valid_network(network: &str) -> bool {
    !network.is_empty()
        && network.len() <= MAX_WIFI_NAME_BYTES
        && !network.chars().any(char::is_control)
}

/// The home's Wi-Fi for the device: typed, or the one this phone typed
/// earlier (only with its own check). The password is kept for this phone
/// once the flow takes it, and never answered back.
async fn give_wifi(
    work: &Work,
    state: &mut SignIn,
    wifi: WifiAnswer,
) -> Result<AccountStep, Refused> {
    let SignIn::Open {
        flow,
        showing,
        refused: refusals,
        wifi: given,
        ..
    } = state
    else {
        return Ok(show(work, state).await);
    };
    if *showing != Showing::Wifi {
        return Err(Refused::NotAsked);
    }
    let WifiAnswer {
        network,
        password,
        remembered,
        confirmed,
    } = wifi;
    if !valid_network(&network) || password.as_deref().is_some_and(|p| !valid_password(p)) {
        return Err(Refused::InvalidRequest);
    }
    let (password, typed) = if remembered {
        // Only the phone's own check opens what it typed earlier; the
        // panel and other screens type it.
        match &work.starter {
            Starter::Phone(_) if confirmed => {}
            Starter::Dev => {}
            Starter::Phone(_) | Starter::Panel => return Err(Refused::NotConfirmed),
        }
        let kept = work
            .kept
            .take(&work.starter, &network)
            .ok_or(Refused::NothingKept)?;
        (Some(kept), false)
    } else {
        (password.map(WifiPassword::new), true)
    };
    let to_keep = password.clone().filter(|_| typed);
    let credentials = WifiCredentials {
        network: network.clone(),
        password,
    };
    match timeout(ANSWER_TIMEOUT, flow.wifi(credentials)).await {
        Ok(Ok(())) => {
            if let Some(password) = to_keep {
                work.kept.keep(&work.starter, &network, password);
            }
            *given = Some(network);
        }
        Ok(Err(_)) | Err(_) => {
            *refusals += 1;
            if *refusals >= MAX_REFUSED_ANSWERS {
                let step = failed(AccountFailure::WrongAnswer);
                *state = SignIn::Ended(step.clone(), None, None);
                return Ok(step);
            }
        }
    }
    Ok(show(work, state).await)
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
        return Ok(show(work, state).await);
    };
    let things = things.clone();
    match timeout(ANSWER_TIMEOUT, flow.more_to_ask(&things)).await {
        Ok(Ok(true)) => return Ok(show(work, state).await),
        Ok(Ok(false)) => {}
        Ok(Err(reason)) => {
            let step = failed(reason);
            *state = SignIn::Ended(step.clone(), None, None);
            return Ok(step);
        }
        Err(_) => {
            let step = failed(AccountFailure::Offline);
            *state = SignIn::Ended(step.clone(), None, None);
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
        return Ok(show(work, state).await);
    };
    // One sign-in at a time from here to the end.
    let _adding = work.adding.lock().await;
    if work.dropped() {
        *state = SignIn::Ended(failed(AccountFailure::Gone), None, None);
        return Err(Refused::Gone);
    }
    let finished = timeout(FINISH_TIMEOUT, flow.finish(things)).await;
    // Dropped while the app's service was answering: add nothing.
    if work.dropped() {
        *state = SignIn::Ended(failed(AccountFailure::Gone), None, None);
        return Err(Refused::Gone);
    }
    let mut new_things = None;
    let step = match finished {
        Err(_) => failed(AccountFailure::Offline),
        Ok(Err(reason)) => failed(reason),
        Ok(Ok(devices)) if devices.is_empty() => failed(AccountFailure::NothingFound),
        Ok(Ok(devices)) => match work.runtime.add_devices_named(devices).await {
            Ok(added) => {
                let added: Vec<AddedDevice> = added
                    .into_iter()
                    .map(|(asked, id)| AddedDevice { asked, id })
                    .collect();
                // Saved: what the flow must still do runs to its end in a
                // task of its own, whatever happens to this session.
                if !added.is_empty()
                    && let Ok(Some(work)) = timeout(ANSWER_TIMEOUT, flow.saved(&added)).await
                {
                    tokio::spawn(work.run());
                }
                new_things = Some(added.iter().map(|device| device.id.to_string()).collect());
                AccountStep::Done {
                    added: u32::try_from(added.len()).unwrap_or(u32::MAX),
                }
            }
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
    *state = SignIn::Ended(
        step.clone(),
        new_things.filter(|ids: &Vec<String>| !ids.is_empty()),
        None,
    );
    Ok(step)
}

const fn failed(reason: AccountFailure) -> AccountStep {
    AccountStep::Failed { reason }
}

/// The panel's words for a step of something new the Hub owns.
fn wifi_title() -> LocalizedText {
    LocalizedText::new("Which Wi-Fi should it use?", "¿Qué wifi debe usar?")
}

/// Asks the sign-in what to show now. A sign-in that failed or stopped is
/// dropped. A step of something new is kept in the sign-in (it goes out as
/// `new_step`) and answered as a step today's panel shows: `working` with
/// the same title while it goes on, `failed` when it stopped.
async fn show(work: &Work, state: &mut SignIn) -> AccountStep {
    let (flow, offered, showing, given, new_step) = match state {
        SignIn::Open {
            flow,
            offered,
            showing,
            wifi,
            new_step,
            ..
        } => (flow, offered, showing, wifi, new_step),
        SignIn::Ended(step, ..) => return step.clone(),
    };
    *showing = Showing::Other;
    *new_step = None;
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
        Ok(FlowStep::Nearby { title, help }) => {
            *new_step = Some(NewStep::Nearby {
                title: title.clone(),
                help,
            });
            AccountStep::Working { title }
        }
        Ok(FlowStep::Pick {
            title,
            help,
            options,
        }) => {
            *showing = Showing::Pick;
            *new_step = Some(NewStep::Pick {
                title: title.clone(),
                help,
                options,
            });
            AccountStep::Working { title }
        }
        Ok(FlowStep::Wait {
            title,
            help,
            now_after,
            skip,
        }) => {
            *new_step = Some(NewStep::Wait {
                title: title.clone(),
                help,
                now_after_ms: now_after
                    .map(|wait| u32::try_from(wait.as_millis()).unwrap_or(u32::MAX)),
                skip,
            });
            AccountStep::Working { title }
        }
        Ok(FlowStep::Wifi { networks, error }) => {
            *showing = Showing::Wifi;
            if error.is_some()
                && let Some(network) = given.take()
            {
                // It could not join with that password: not kept for the
                // next device.
                work.kept.forget(&work.starter, &network);
            }
            let names: Vec<Option<String>> = networks
                .iter()
                .map(|network| network.name.clone())
                .collect();
            *new_step = Some(NewStep::Wifi {
                remembered: work.kept.which(&work.starter, &names),
                networks,
                error,
            });
            AccountStep::Working {
                title: wifi_title(),
            }
        }
        Ok(FlowStep::Stopped { reason, help }) => {
            let stopped = NewStep::Stopped { reason, help };
            let step = failed(AccountFailure::Other);
            *state = SignIn::Ended(step.clone(), None, Some(stopped));
            return step;
        }
        Err(_) => failed(AccountFailure::Offline),
    };
    if matches!(step, AccountStep::Failed { .. }) {
        *state = SignIn::Ended(step.clone(), None, None);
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
        .route("/api/v1/account-sessions/{id}/wifi", post(give_wifi_route))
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
            Self::NotAtHome => refuse(StatusCode::FORBIDDEN, "not_at_home"),
            Self::OneAtATime => refuse(StatusCode::CONFLICT, "one_at_a_time"),
            Self::NotAsked => refuse(StatusCode::UNPROCESSABLE_ENTITY, "not_asked"),
            Self::NothingKept => refuse(StatusCode::UNPROCESSABLE_ENTITY, "nothing_kept"),
            Self::NotConfirmed => refuse(StatusCode::FORBIDDEN, "not_confirmed"),
            Self::InvalidRequest => refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request"),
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

async fn begin(
    State(accounts): State<Arc<Accounts>>,
    Path(provider): Path<String>,
    Extension(identity): Extension<Identity>,
) -> Response {
    respond(accounts.begin(&provider, &identity).await)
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

/// The home's Wi-Fi for a new device. Refused from away: the password
/// never travels through a relay, even encrypted.
async fn give_wifi_route(
    State(accounts): State<Arc<Accounts>>,
    Path(id): Path<String>,
    Extension(identity): Extension<Identity>,
    body: Result<Json<WifiAnswer>, JsonRejection>,
) -> Response {
    if away(&identity) {
        return Refused::NotAtHome.into_response();
    }
    let Ok(Json(wifi)) = body else {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request");
    };
    respond(accounts.ask(&id, Ask::Wifi(wifi)).await)
}

async fn cancel(State(accounts): State<Arc<Accounts>>, Path(id): Path<String>) -> StatusCode {
    accounts.cancel(&id).await;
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
            ids.push(accounts.begin("demo_app", &Identity::DEV).await.unwrap().id);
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

    // -----------------------------------------------------------------------
    // Something new
    // -----------------------------------------------------------------------

    use std::sync::atomic::AtomicUsize;

    use vesta_core::account::{AddProblem, AfterSaving, FoundThing, WifiProblem};
    use vesta_core::{DeviceConfig, EndpointType, LocalizedText};
    use vesta_drivers::DemoNewThing;

    fn phone(id: &str, away: bool) -> Identity {
        Identity {
            kind: IdentityKind::Phone {
                id: id.to_owned(),
                away,
            },
            role: Role::Admin,
        }
    }

    fn new_thing(accounts: &Accounts) {
        accounts.set_demo_providers(vec![Arc::new(DemoNewThing::with_waits(
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(1),
        ))]);
    }

    fn wifi(password: Option<&str>, remembered: bool, confirmed: bool) -> Ask {
        Ask::Wifi(WifiAnswer {
            network: DemoNewThing::HOME_WIFI.to_owned(),
            password: password.map(str::to_owned),
            remembered,
            confirmed,
        })
    }

    /// Walks a session to the Wi-Fi step.
    async fn to_wifi(accounts: &Arc<Accounts>, identity: &Identity) -> AccountSession {
        let session = accounts.begin(DemoNewThing::ID, identity).await.unwrap();
        assert!(matches!(session.step, AccountStep::Working { .. }));
        tokio::time::advance(Duration::from_secs(2)).await;
        let picked = accounts.ask(&session.id, Ask::Show).await.unwrap();
        let Some(NewStep::Pick { options, .. }) = picked.new_step else {
            panic!("expected the choice: {:?}", picked.new_step);
        };
        assert!(
            matches!(picked.step, AccountStep::Working { .. }),
            "today's panel waits"
        );
        accounts
            .ask(&session.id, Ask::Answer(options[0].id.clone()))
            .await
            .unwrap();
        tokio::time::advance(Duration::from_secs(3)).await;
        accounts.ask(&session.id, Ask::Show).await.unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn something_new_is_walked_to_done_and_names_what_it_added() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        new_thing(&accounts);
        let me = phone("phone-1", false);
        let session = to_wifi(&accounts, &me).await;
        let Some(NewStep::Wifi {
            networks,
            remembered,
            error,
        }) = &session.new_step
        else {
            panic!("expected the Wi-Fi: {:?}", session.new_step);
        };
        assert_eq!(networks.len(), 4);
        assert_eq!((remembered, error), (&None, &None));
        let id = session.id;

        // Not the Wi-Fi step: an answer for it is refused.
        let wrong = accounts
            .ask(&id, wifi(Some(DemoNewThing::WRONG_PASSWORD), false, false))
            .await
            .unwrap();
        assert!(matches!(
            wrong.new_step,
            Some(NewStep::Wifi {
                error: Some(WifiProblem::CouldNotJoin),
                ..
            })
        ));
        let joining = accounts
            .ask(&id, wifi(Some(" right password "), false, false))
            .await
            .unwrap();
        assert!(matches!(joining.step, AccountStep::Working { .. }));
        assert_eq!(joining.new_step, None);
        assert_eq!(
            accounts
                .ask(&id, wifi(Some("again"), false, false))
                .await
                .err(),
            Some(Refused::NotAsked)
        );
        tokio::time::advance(Duration::from_secs(3)).await;
        let review = accounts.ask(&id, Ask::Show).await.unwrap();
        let AccountStep::Review { found } = review.step else {
            panic!("expected the one it set up");
        };
        let done = accounts
            .ask(&id, Ask::Add(vec![found[0].id.clone()]))
            .await
            .unwrap();
        assert_eq!(done.step, AccountStep::Done { added: 1 });
        assert_eq!(done.new_things, Some(vec!["demo_light".to_owned()]));
        // Read again later: the same.
        assert_eq!(
            accounts.ask(&id, Ask::Show).await.unwrap().new_things,
            Some(vec!["demo_light".to_owned()])
        );

        // The next device: the right password is offered again, to this
        // phone only, with its own check; the wrong one was never kept.
        let next = to_wifi(&accounts, &me).await;
        assert!(matches!(
            &next.new_step,
            Some(NewStep::Wifi { remembered: Some(network), .. }) if network == DemoNewThing::HOME_WIFI
        ));
        assert_eq!(
            accounts.ask(&next.id, wifi(None, true, false)).await.err(),
            Some(Refused::NotConfirmed)
        );
        let used = accounts
            .ask(&next.id, wifi(None, true, true))
            .await
            .unwrap();
        assert!(
            matches!(used.step, AccountStep::Working { .. }),
            "{:?}",
            used.step
        );
        assert_eq!(used.new_step, None, "joining");
    }

    #[tokio::test(start_paused = true)]
    async fn a_kept_password_is_for_its_phone_and_an_hour() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        new_thing(&accounts);
        let first = to_wifi(&accounts, &phone("phone-1", false)).await;
        accounts
            .ask(&first.id, wifi(Some("right password"), false, false))
            .await
            .unwrap();
        accounts.cancel(&first.id).await;

        // Another phone: nothing kept for it, nothing offered.
        let other = to_wifi(&accounts, &phone("phone-2", false)).await;
        assert!(matches!(
            other.new_step,
            Some(NewStep::Wifi {
                remembered: None,
                ..
            })
        ));
        assert_eq!(
            accounts.ask(&other.id, wifi(None, true, true)).await.err(),
            Some(Refused::NothingKept)
        );
        accounts.cancel(&other.id).await;
        // The panel types it: no face to check.
        let panel = to_wifi(&accounts, &Identity::LOCAL_PANEL).await;
        assert_eq!(
            accounts.ask(&panel.id, wifi(None, true, true)).await.err(),
            Some(Refused::NotConfirmed)
        );
        accounts.cancel(&panel.id).await;

        // An hour after its last use, it is gone.
        tokio::time::advance(KEEP_WIFI + Duration::from_secs(1)).await;
        let later = to_wifi(&accounts, &phone("phone-1", false)).await;
        assert!(matches!(
            later.new_step,
            Some(NewStep::Wifi {
                remembered: None,
                ..
            })
        ));
        assert_eq!(
            accounts.ask(&later.id, wifi(None, true, true)).await.err(),
            Some(Refused::NothingKept)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn something_new_is_at_home_only_and_one_at_a_time() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        new_thing(&accounts);
        assert_eq!(
            accounts
                .begin(DemoNewThing::ID, &phone("phone-1", true))
                .await
                .err(),
            Some(Refused::NotAtHome)
        );
        let first = accounts
            .begin(DemoNewThing::ID, &phone("phone-1", false))
            .await
            .unwrap();
        assert_eq!(
            accounts
                .begin(DemoNewThing::ID, &phone("phone-2", false))
                .await
                .err(),
            Some(Refused::OneAtATime)
        );
        // The same phone starting again replaces its own.
        let again = accounts
            .begin(DemoNewThing::ID, &phone("phone-1", false))
            .await
            .unwrap();
        assert_eq!(
            accounts.ask(&first.id, Ask::Show).await.err(),
            Some(Refused::Gone)
        );
        // An ended one blocks nobody.
        accounts.ask(&again.id, Ask::Show).await.unwrap();
        tokio::time::advance(Duration::from_secs(2)).await;
        accounts.ask(&again.id, Ask::Show).await.unwrap();
        let stopped = accounts
            .ask(&again.id, Ask::Answer("demo_new_plug".to_owned()))
            .await
            .unwrap();
        assert!(matches!(
            stopped.new_step,
            Some(NewStep::Stopped {
                reason: AddProblem::AlreadySetUp,
                ..
            })
        ));
        assert!(
            matches!(stopped.step, AccountStep::Failed { .. }),
            "today's panel says it failed"
        );
        accounts
            .begin(DemoNewThing::ID, &phone("phone-2", false))
            .await
            .unwrap();

        // Through the routes: the Wi-Fi from away is refused before
        // anything is read.
        let router: Router = routes(Arc::clone(&accounts)).layer(Extension(phone("phone-2", true)));
        let request = HttpRequest::builder()
            .method("POST")
            .uri(format!("/api/v1/account-sessions/{}/wifi", again.id))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"network":"Home Wi-Fi","password":"x"}"#))
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test(start_paused = true)]
    async fn the_wifi_password_is_in_no_answer() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        new_thing(&accounts);
        let me = phone("phone-1", false);
        let session = to_wifi(&accounts, &me).await;
        let mut answers = Vec::new();
        answers.push(
            accounts
                .ask(&session.id, wifi(Some("hunter2-SECRET"), false, false))
                .await
                .unwrap(),
        );
        tokio::time::advance(Duration::from_secs(3)).await;
        answers.push(accounts.ask(&session.id, Ask::Show).await.unwrap());
        let next = to_wifi(&accounts, &me).await;
        answers.push(next.clone());
        answers.push(
            accounts
                .ask(&next.id, wifi(None, true, true))
                .await
                .unwrap(),
        );
        for answer in &answers {
            let json = serde_json::to_string(answer).unwrap();
            assert!(!json.contains("SECRET"), "{json}");
        }
        let typed = WifiAnswer {
            network: "Home Wi-Fi".to_owned(),
            password: Some("hunter2-SECRET".to_owned()),
            remembered: false,
            confirmed: false,
        };
        assert!(!format!("{typed:?}").contains("SECRET"));
        // Taken exactly as typed, within its limits.
        assert!(valid_password(" spaces count "));
        assert!(!valid_password(""));
        assert!(!valid_password(&"x".repeat(65)));
        assert!(!valid_password("tab\there"));
        assert!(!valid_network(&"n".repeat(33)));
    }

    /// A provider whose flow hands over one simulated light at once,
    /// leaves work after saving, and says when it is told it was dropped.
    struct Leaves {
        after: Arc<tokio::sync::Notify>,
        finished: Arc<AtomicUsize>,
        cancelled: Arc<AtomicUsize>,
    }

    struct LeavesFlow {
        after: Arc<tokio::sync::Notify>,
        finished: Arc<AtomicUsize>,
        cancelled: Arc<AtomicUsize>,
    }

    struct Work2 {
        after: Arc<tokio::sync::Notify>,
        finished: Arc<AtomicUsize>,
    }

    #[vesta_core::async_trait]
    impl AfterSaving for Work2 {
        async fn run(self: Box<Self>) {
            self.after.notified().await;
            self.finished.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[vesta_core::async_trait]
    impl AccountProvider for Leaves {
        fn info(&self) -> AccountProviderInfo {
            AccountProviderInfo {
                id: "leaves".to_owned(),
                name: "Leaves".to_owned(),
                summary: LocalizedText::new("Test", "Prueba"),
                way: Some(AddWay::NewNearby),
            }
        }

        async fn begin(
            &self,
            _existing: Vec<DeviceConfig>,
        ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
            Ok(Box::new(LeavesFlow {
                after: Arc::clone(&self.after),
                finished: Arc::clone(&self.finished),
                cancelled: Arc::clone(&self.cancelled),
            }))
        }
    }

    #[vesta_core::async_trait]
    impl AccountFlow for LeavesFlow {
        async fn step(&mut self) -> FlowStep {
            FlowStep::Review {
                found: vec![FoundThing {
                    id: "lamp".to_owned(),
                    name: "Lamp".to_owned(),
                    kind: EndpointType::Light,
                    status: FoundStatus::Ready,
                }],
            }
        }

        async fn answer(&mut self, _value: &str) -> Result<(), AccountFailure> {
            Err(AccountFailure::Other)
        }

        async fn finish(
            &mut self,
            _chosen: &[String],
        ) -> Result<Vec<DeviceConfig>, AccountFailure> {
            Ok(vec![
                serde_json::from_value(serde_json::json!({
                    "id": "lamp", "name": "Lamp", "driver": "sim",
                    "config": { "model": "light", "seed": 42 }
                }))
                .unwrap(),
            ])
        }

        async fn saved(&mut self, added: &[AddedDevice]) -> Option<Box<dyn AfterSaving>> {
            assert_eq!(added.len(), 1);
            Some(Box::new(Work2 {
                after: Arc::clone(&self.after),
                finished: Arc::clone(&self.finished),
            }))
        }

        async fn cancel(&mut self) {
            self.cancelled.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn work_after_saving_outlives_its_session_and_a_dropped_flow_is_told() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        let leaves = Leaves {
            after: Arc::new(tokio::sync::Notify::new()),
            finished: Arc::new(AtomicUsize::new(0)),
            cancelled: Arc::new(AtomicUsize::new(0)),
        };
        let (after, finished, cancelled) = (
            Arc::clone(&leaves.after),
            Arc::clone(&leaves.finished),
            Arc::clone(&leaves.cancelled),
        );
        accounts.set_demo_providers(vec![Arc::new(leaves)]);
        let session = accounts.begin("leaves", &Identity::DEV).await.unwrap();
        let done = accounts
            .ask(&session.id, Ask::Add(vec!["lamp".to_owned()]))
            .await
            .unwrap();
        assert_eq!(done.step, AccountStep::Done { added: 1 });
        // The session goes at once; the work it left still finishes, and
        // a flow that handed its devices over is not told it was dropped.
        accounts.cancel(&session.id).await;
        after.notify_one();
        for _ in 0..100 {
            if finished.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(finished.load(Ordering::SeqCst), 1);
        assert_eq!(cancelled.load(Ordering::SeqCst), 0);

        // A flow dropped before it handed anything over is told, when it
        // is cancelled and when a newer one replaces it.
        let open = accounts.begin("leaves", &Identity::DEV).await.unwrap();
        accounts.cancel(&open.id).await;
        assert_eq!(cancelled.load(Ordering::SeqCst), 1);
        accounts.begin("leaves", &Identity::DEV).await.unwrap();
        accounts.begin("leaves", &Identity::DEV).await.unwrap();
        for _ in 0..100 {
            if cancelled.load(Ordering::SeqCst) == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(cancelled.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn cancelling_drops_the_sign_in() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        let id = accounts.begin("demo_app", &Identity::DEV).await.unwrap().id;
        let state = Arc::downgrade(&accounts.sessions().list[0].state);
        accounts.cancel(&id).await;
        accounts.cancel("unknown").await;
        assert!(state.upgrade().is_none(), "the sign-in itself is gone");
        assert_eq!(
            accounts.ask(&id, Ask::Show).await.err(),
            Some(Refused::Gone)
        );
        assert_eq!(
            accounts.begin("nope", &Identity::DEV).await.err(),
            Some(Refused::UnknownProvider)
        );
    }
}
