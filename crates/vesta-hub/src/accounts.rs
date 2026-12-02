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
//! | `POST /api/v1/account-sessions/{id}/wifi` | `AccountSession`: the next step, after the home's Wi-Fi was given to a new device (`WifiAnswer`) · `422 not_asked`, `nothing_kept` · `403 not_confirmed`, `not_at_home` (before the body is read) |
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
//! is started and answered only for the caller that started it (anyone
//! else: `404 gone`), only on the home network (`403 not_at_home`; only
//! cancelling is allowed from away), never by the panel
//! (`403 use_a_phone`); one [`AddWay::NewNearby`] at a time per home
//! (`409 one_at_a_time`; the same caller starting again replaces its own,
//! and one a removed phone left frees the slot), for at most
//! [`MAX_NEW_SESSION`]. The Wi-Fi step is the Hub's: the password a phone
//! typed is kept in memory only, for that phone, once the device is in the
//! home, for [`KEEP_WIFI`] after its last use, and used again only with the
//! phone's own face or fingerprint check in the header its app's own code
//! sets ([`CONFIRMED_BY_HEADER`]); it is never in an answer or a log. The
//! Hub counts the passwords a flow takes: [`MAX_WIFI_TRIES`] that did not
//! work end it. A flow's [`AccountFlow::saved`] work runs in a task of its
//! own once its devices are saved, whatever happens to the session; a flow
//! that ends or is dropped before that is told ([`AccountFlow::cancel`]).

mod radio;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use axum::Extension;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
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
    AddProblem, AddWay, AddedDevice, MAX_WIFI_NAME_BYTES, MAX_WIFI_PASSWORD_CHARS, NewStep,
    WifiAnswer, WifiCredentials, WifiPassword, WifiProblem,
};
use vesta_core::account::{RadioFilter, SavedDevices, SavedError};
use vesta_core::pairing::{LentRadio, RadioLease};
use vesta_core::{
    ACCOUNT_SESSION_IDLE_SECS, AccountAnswer, AccountChoice, AccountFailure, AccountFlow,
    AccountProvider, AccountProviderInfo, AccountProviders, AccountSession, AccountStep, FlowStep,
    FoundStatus, MAX_ACCOUNT_ANSWER_CHARS, MAX_ACCOUNT_SESSIONS,
};
use vesta_core::{CONFIRMED_BY_HEADER, Confirmation, DeviceId};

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
/// Something new lasts at most this long, used or not: a device waits 15
/// minutes to be set up, and one caller must not hold the home's one slot.
const MAX_NEW_SESSION: Duration = Duration::from_secs(20 * 60);
/// Work a flow leaves once its devices are saved ends within this.
const AFTER_SAVING_LIMIT: Duration = Duration::from_secs(15 * 60);
/// Failed joins before something new stops (`new-devices.md`): each wrong
/// password crosses the air in the clear.
const MAX_WIFI_TRIES: u8 = 3;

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
    /// Its last use, on the monotonic clock and on the wall clock: the
    /// monotonic one stops while the machine sleeps, so either running out
    /// ends it.
    used: Instant,
    used_at: std::time::SystemTime,
}

impl KeptWifi {
    fn alive(&self, now: Instant, now_at: std::time::SystemTime) -> bool {
        self.used + KEEP_WIFI > now
            && now_at
                .duration_since(self.used_at)
                .map_or(true, |since| since < KEEP_WIFI)
    }
}

/// The Wi-Fi passwords kept. Never written anywhere, never in an answer,
/// wiped when dropped. While any is kept, a sweep each minute drops those
/// whose hour is over on either clock, not only when next asked (the
/// monotonic clock stops while the machine sleeps; the wall clock does not).
#[derive(Default)]
pub(crate) struct Kept {
    list: Mutex<Vec<KeptWifi>>,
    sweeping: AtomicBool,
}

/// How often kept passwords are looked at while any is kept.
const SWEEP_KEPT: Duration = Duration::from_secs(60);

impl Kept {
    fn list(&self) -> std::sync::MutexGuard<'_, Vec<KeptWifi>> {
        let mut list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        let (now, now_at) = (Instant::now(), std::time::SystemTime::now());
        list.retain(|kept| kept.alive(now, now_at));
        list
    }

    /// Only a phone (and the development loop) keeps what it typed: the
    /// panel and other screens type it every time.
    const fn keeps(starter: &Starter) -> bool {
        matches!(starter, Starter::Phone(_) | Starter::Dev)
    }

    /// Drops what ran out, even if nobody asks: one sweep a minute while
    /// anything is kept.
    fn expire_later(self: &Arc<Self>) {
        if tokio::runtime::Handle::try_current().is_err()
            || self.sweeping.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let kept = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(SWEEP_KEPT).await;
                let Some(kept) = kept.upgrade() else {
                    return;
                };
                if kept.list().is_empty() {
                    kept.sweeping.store(false, Ordering::Release);
                    // Something kept in between: sweep on.
                    if kept.list().is_empty() || kept.sweeping.swap(true, Ordering::AcqRel) {
                        return;
                    }
                }
            }
        });
    }

    fn keep(self: &Arc<Self>, starter: &Starter, network: &str, password: WifiPassword) {
        if !Self::keeps(starter) {
            return;
        }
        let mut list = self.list();
        list.retain(|kept| !(kept.starter == *starter && kept.network == network));
        list.push(KeptWifi {
            starter: starter.clone(),
            network: network.to_owned(),
            password,
            used: Instant::now(),
            used_at: std::time::SystemTime::now(),
        });
        drop(list);
        self.expire_later();
    }

    /// The password `starter` typed for `network`, if still kept; its use
    /// counts as a new use.
    fn take(self: &Arc<Self>, starter: &Starter, network: &str) -> Option<WifiPassword> {
        let mut list = self.list();
        let kept = list
            .iter_mut()
            .find(|kept| kept.starter == *starter && kept.network == network)?;
        kept.used = Instant::now();
        kept.used_at = std::time::SystemTime::now();
        let password = kept.password.clone();
        drop(list);
        self.expire_later();
        Some(password)
    }

    /// Which of `networks` `starter` has a password kept for.
    fn which(&self, starter: &Starter, networks: &[Option<String>]) -> Option<String> {
        if !Self::keeps(starter) {
            return None;
        }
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

    #[cfg(test)]
    fn len(&self) -> usize {
        self.list
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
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
    /// Starting something new, one caller at a time, so two cannot both
    /// find the slot free.
    beginning: tokio::sync::Mutex<()>,
    /// Work flows left once their devices were saved; ends with the Hub.
    after: Arc<Mutex<tokio::task::JoinSet<()>>>,
    /// The radios phones lend, until the first session of something new
    /// starts serving them.
    radios: Mutex<Option<tokio::sync::mpsc::Receiver<LentRadio>>>,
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
    /// Something new: at home only, for its starter only, for at most
    /// [`MAX_NEW_SESSION`] from `started`.
    at_home_only: bool,
    started: Instant,
    /// Not ended yet (finished, failed or stopped).
    open: Arc<AtomicBool>,
    /// What a phone's radio lent to it is narrowed to (the provider's
    /// filter); `None`: it takes no radio.
    filter: Option<RadioFilter>,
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

impl Session {
    /// When it is dropped if nothing happens: idle, or for something new
    /// at most [`MAX_NEW_SESSION`] after it started.
    fn ends(&self) -> Instant {
        let idle = self.touched + IDLE;
        if self.at_home_only {
            idle.min(self.started + MAX_NEW_SESSION)
        } else {
            idle
        }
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
        /// A password just typed for the device: kept for the next one
        /// only once the device is in the home (it joined with it); a
        /// "joining" step in between proves nothing yet.
        pending: Option<(String, WifiPassword)>,
        /// The network whose kept password was just used: forgotten if the
        /// device could not join with it.
        used_kept: Option<String>,
        /// Joins that failed.
        wifi_failures: u8,
        /// The step of something new shown last, if it was one.
        new_step: Option<NewStep>,
        /// The phone's radio lent to it, numbered; dropped with the flow,
        /// which ends the lending.
        radio: Option<(u64, RadioLease)>,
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
    /// The answer, and whether the phone's own face or fingerprint check
    /// just passed (its app's header, never the page's).
    Wifi(WifiAnswer, bool),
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
    UsePhone,
}

/// What a request needs besides the sign-in itself.
struct Work {
    runtime: Arc<Runtime>,
    adding: Arc<tokio::sync::Mutex<()>>,
    dropped: Arc<AtomicBool>,
    kept: Arc<Kept>,
    starter: Starter,
    after: Arc<Mutex<tokio::task::JoinSet<()>>>,
}

impl Work {
    fn dropped(&self) -> bool {
        self.dropped.load(Ordering::Acquire)
    }
}

impl Accounts {
    pub(crate) fn new(runtime: Arc<Runtime>) -> Self {
        let runtime_radios = runtime.phone_link().and_then(|link| link.take_radios());
        Self {
            runtime,
            providers: RwLock::new(Vec::new()),
            demo_providers: RwLock::new(Vec::new()),
            sessions: Mutex::new(Sessions::default()),
            adding: Arc::new(tokio::sync::Mutex::new(())),
            kept: Arc::new(Kept::default()),
            beginning: tokio::sync::Mutex::new(()),
            after: Arc::new(Mutex::new(tokio::task::JoinSet::new())),
            radios: Mutex::new(runtime_radios),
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
        let at_home_only = info.way().at_home_only();
        if at_home_only && away(identity) {
            return Err(Refused::NotAtHome);
        }
        if at_home_only && starter == Starter::Panel && info.way() != AddWay::Shared {
            // The panel starts none that needs a radio in the first
            // version: it has none, and a session of its own would hold the
            // home's one slot. A device shared from another app needs only
            // its number, typed on the panel (`matter.md`, section 1).
            return Err(Refused::UsePhone);
        }
        // Something new, one caller at a time from the check to the new
        // session being listed, so two cannot both find the slot free.
        let mut beginning = if info.way() == AddWay::NewNearby {
            let guard = self.beginning.lock().await;
            // One at a time per home; the same caller starting again
            // replaces its own.
            let holders: Vec<(String, Starter)> = self
                .sessions()
                .list
                .iter()
                .filter(|session| session.provider.way() == AddWay::NewNearby && !ended(session))
                .map(|session| (session.id.clone(), session.starter.clone()))
                .collect();
            let mut retired = Vec::new();
            let mut other = false;
            for (id, holder) in holders {
                if holder == starter || !self.still_an_admin(&holder).await {
                    // Its own, or one a removed phone left behind.
                    retired.push(id);
                } else {
                    other = true;
                }
            }
            let mut sessions = self.sessions();
            if other {
                return Err(Refused::OneAtATime);
            }
            let dropped = sessions.take(&retired);
            drop(sessions);
            retire(dropped);
            Some(guard)
        } else {
            if at_home_only {
                // Its own earlier one of the same way goes (the panel, left
                // on another screen, would otherwise hold every slot).
                // Retiring it cancels it: a device it added is released.
                let mut sessions = self.sessions();
                let own: Vec<String> = sessions
                    .list
                    .iter()
                    .filter(|session| {
                        session.at_home_only
                            && session.starter == starter
                            && session.provider.way() == info.way()
                            && !ended(session)
                    })
                    .map(|session| session.id.clone())
                    .collect();
                let dropped = sessions.take(&own);
                drop(sessions);
                retire(dropped);
            }
            None
        };
        let id = new_session_id()?;
        let begun = timeout(
            ANSWER_TIMEOUT,
            provider.begin(self.runtime.device_configs()),
        )
        .await;
        let begun = begun.unwrap_or(Err(AccountFailure::Offline));
        let state = match begun {
            Ok(flow) => SignIn::Open {
                flow,
                offered: Vec::new(),
                chosen: None,
                refused: 0,
                showing: Showing::Other,
                pending: None,
                used_kept: None,
                wifi_failures: 0,
                new_step: None,
                radio: None,
            },
            Err(reason) => SignIn::Ended(AccountStep::Failed { reason }, None, None),
        };
        let open = matches!(state, SignIn::Open { .. });
        {
            let mut sessions = self.sessions();
            let mut gone = sessions.prune();
            while sessions.list.len() >= MAX_ACCOUNT_SESSIONS {
                // Making room never pushes out something new that is
                // still going (it has the home's one slot).
                let oldest = sessions
                    .list
                    .iter()
                    .position(|session| !(session.at_home_only && !ended(session)));
                let Some(oldest) = oldest else {
                    drop(sessions);
                    retire(gone);
                    return Err(Refused::Busy);
                };
                gone.push(sessions.list.remove(oldest));
            }
            // Listed: another caller now finds the slot taken.
            drop(beginning.take());
            sessions.list.push(Session {
                id: id.clone(),
                provider: info,
                starter,
                at_home_only,
                filter: provider.radio_filter(),
                started: Instant::now(),
                open: Arc::new(AtomicBool::new(open)),
                touched: Instant::now(),
                state: Arc::new(tokio::sync::Mutex::new(state)),
                waiting: Arc::new(AtomicBool::new(false)),
                dropped: Arc::new(AtomicBool::new(false)),
            });
            if !sessions.reaping {
                sessions.reaping = true;
                tokio::spawn(reap(Arc::downgrade(self)));
            }
            // Radios are lent to sessions of something new: served from
            // the first one on.
            if at_home_only
                && let Some(radios) = self
                    .radios
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
            {
                tokio::spawn(radio::serve(Arc::downgrade(self), radios));
            }
            drop(sessions);
            retire(gone);
        }
        self.ask(&id, Ask::Show, identity).await
    }

    /// Whether whoever started a sign-in may still hold one: a phone still
    /// listed as an admin of this home (removed or demoted, it frees the
    /// slot it held). The panel and the development loop always.
    async fn still_an_admin(&self, starter: &Starter) -> bool {
        let Starter::Phone(id) = starter else {
            return true;
        };
        let Some(link) = self.runtime.phone_link() else {
            return true;
        };
        link.phone(id)
            .await
            .is_some_and(|phone| phone.role == vesta_core::pairing::PhoneRole::Admin)
    }

    /// Runs one request against a sign-in, after the request already
    /// running on it, if any. Only one may wait: more are refused
    /// (`busy`) rather than queued without limit. Something new answers
    /// only its starter, and only at home.
    async fn ask(&self, id: &str, ask: Ask, caller: &Identity) -> Result<AccountSession, Refused> {
        let (provider, starter, state, waiting, dropped, open) = {
            let mut sessions = self.sessions();
            let gone = sessions.prune();
            let session = sessions
                .list
                .iter_mut()
                .find(|session| bool::from(session.id.as_bytes().ct_eq(id.as_bytes())));
            let found = match session {
                // Another caller holding its id: as if it did not exist
                // (asked first, so nobody else learns where it is).
                Some(session) if session.at_home_only && Starter::of(caller) != session.starter => {
                    Err(Refused::Gone)
                }
                Some(session) if session.at_home_only && away(caller) => Err(Refused::NotAtHome),
                Some(session) => {
                    session.touched = Instant::now();
                    Ok((
                        session.provider.clone(),
                        session.starter.clone(),
                        Arc::clone(&session.state),
                        Arc::clone(&session.waiting),
                        Arc::clone(&session.dropped),
                        Arc::clone(&session.open),
                    ))
                }
                None => Err(Refused::Gone),
            };
            drop(sessions);
            retire(gone);
            found?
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
            after: Arc::clone(&self.after),
        };
        let after_crash = (Arc::clone(&state), Arc::clone(&open));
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
            // Dropped while this request waited: nothing more reaches it.
            if work.dropped() {
                return Err(Refused::Gone);
            }
            let step = answer(&work, &mut state, ask).await?;
            let (new_things, new_step) = match &*state {
                SignIn::Ended(_, new_things, new_step) => {
                    open.store(false, Ordering::Release);
                    (new_things.clone(), new_step.clone())
                }
                SignIn::Open { new_step, .. } => (None, new_step.clone()),
            };
            Ok::<_, Refused>((step, new_things, new_step))
        })
        .await
        .map_err(|error| {
            // Never the error itself: a panic's message could quote what a
            // flow held.
            tracing::error!(panicked = error.is_panic(), "a sign-in request failed");
            // The flow is in no known state: it ends, and frees its slot.
            let (state, open) = after_crash;
            open.store(false, Ordering::Release);
            if tokio::runtime::Handle::try_current().is_ok() {
                tokio::spawn(tell_cancelled(state));
            }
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

    /// Drops a sign-in (and what it learned), telling its flow first, in a
    /// task of its own so a caller that goes away cannot skip it. Unknown
    /// ids, and something new asked by someone else, change nothing.
    fn cancel(&self, id: &str, caller: &Identity) {
        let gone = {
            let mut sessions = self.sessions();
            let ids: Vec<String> = sessions
                .list
                .iter()
                .filter(|session| bool::from(session.id.as_bytes().ct_eq(id.as_bytes())))
                .filter(|session| !session.at_home_only || Starter::of(caller) == session.starter)
                .map(|session| session.id.clone())
                .collect();
            sessions.take(&ids)
        };
        retire(gone);
    }
}

/// Whether a sign-in has ended.
fn ended(session: &Session) -> bool {
    !session.open.load(Ordering::Acquire)
}

/// Tells an open flow it was dropped before it handed anything over, so
/// it can undo what it did on a device; then drops it.
async fn tell_cancelled(state: Arc<tokio::sync::Mutex<SignIn>>) {
    let mut state = state.lock_owned().await;
    if let SignIn::Open { flow, .. } = &mut *state {
        let _ = timeout(CANCEL_TIMEOUT, flow.cancel()).await;
        // The flow, and what it learned, goes now.
        *state = SignIn::Ended(failed(AccountFailure::Gone), None, None);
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
    /// Takes idle sign-ins, and something new past its time, out of the
    /// list and returns them.
    fn prune(&mut self) -> Vec<Session> {
        let now = Instant::now();
        let (kept, gone): (Vec<Session>, Vec<Session>) = std::mem::take(&mut self.list)
            .into_iter()
            .partition(|session| session.ends() > now);
        self.list = kept;
        gone
    }

    /// When the next sign-in goes idle or runs out.
    fn next_idle(&self) -> Option<Instant> {
        self.list.iter().map(Session::ends).min()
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
                    end(state, step.clone(), None).await;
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
                    end(state, step.clone(), None).await;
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
        Ask::Wifi(wifi, checked) => give_wifi(work, state, wifi, checked).await,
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
    checked: bool,
) -> Result<AccountStep, Refused> {
    let SignIn::Open {
        flow,
        showing,
        pending,
        used_kept,
        wifi_failures,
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
    } = wifi;
    if !valid_network(&network)
        || password
            .as_ref()
            .is_some_and(|password| !valid_password(password.expose()))
        || (remembered && password.is_some())
    {
        return Err(Refused::InvalidRequest);
    }
    if remembered {
        // Only a phone's own check opens what it typed earlier (its app's
        // header, which the page cannot set); the panel and other screens
        // type it every time.
        match &work.starter {
            Starter::Phone(_) if checked => {}
            Starter::Dev => {}
            Starter::Phone(_) | Starter::Panel => return Err(Refused::NotConfirmed),
        }
    }
    // A password given before that never reached the hand-over, and that
    // the flow never said failed: it did not work either. Counted here,
    // whatever the flow reports, so no flow can take more than
    // MAX_WIFI_TRIES passwords.
    let unfinished = pending.take().is_some() | used_kept.is_some();
    if let Some(network) = used_kept.take() {
        work.kept.forget(&work.starter, &network);
    }
    if unfinished {
        *wifi_failures = wifi_failures.saturating_add(1);
    }
    if *wifi_failures >= MAX_WIFI_TRIES {
        return Ok(too_many_joins(state).await);
    }
    let password = if remembered {
        let kept = work
            .kept
            .take(&work.starter, &network)
            .ok_or(Refused::NothingKept)?;
        *used_kept = Some(network.clone());
        *pending = None;
        Some(kept)
    } else {
        *used_kept = None;
        // Kept for the next device only once the device joined with it.
        *pending = password.clone().map(|password| (network.clone(), password));
        password
    };
    let credentials = WifiCredentials { network, password };
    match timeout(ANSWER_TIMEOUT, flow.wifi(credentials)).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) | Err(_) => {
            // Handed to the flow, so perhaps sent: a failed join, and a
            // kept password that did not work is forgotten.
            *pending = None;
            if let Some(network) = used_kept.take() {
                work.kept.forget(&work.starter, &network);
            }
            *wifi_failures = wifi_failures.saturating_add(1);
            if *wifi_failures >= MAX_WIFI_TRIES {
                return Ok(too_many_joins(state).await);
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
            end(state, step.clone(), None).await;
            return Ok(step);
        }
        Err(_) => {
            let step = failed(AccountFailure::Offline);
            end(state, step.clone(), None).await;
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
    let SignIn::Open { flow, pending, .. } = state else {
        return Ok(show(work, state).await);
    };
    // One sign-in at a time from here to the end.
    let _adding = work.adding.lock().await;
    if work.dropped() {
        let _ = timeout(CANCEL_TIMEOUT, flow.cancel()).await;
        *state = SignIn::Ended(failed(AccountFailure::Gone), None, None);
        return Err(Refused::Gone);
    }
    let finished = timeout(FINISH_TIMEOUT, flow.finish(things)).await;
    // Dropped while the app's service was answering: add nothing.
    if work.dropped() {
        let _ = timeout(CANCEL_TIMEOUT, flow.cancel()).await;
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
                    && let Some((network, password)) = pending.take()
                {
                    // The device joined with what was typed and is in the
                    // home now: kept for this phone's next device.
                    work.kept.keep(&work.starter, &network, password);
                }
                if !added.is_empty()
                    && let Ok(Some(left)) = timeout(ANSWER_TIMEOUT, flow.saved(&added)).await
                {
                    let saved: Arc<dyn SavedDevices> =
                        Arc::new(Saved::new(Arc::clone(&work.runtime), &added));
                    let mut after = work.after.lock().unwrap_or_else(PoisonError::into_inner);
                    while after.try_join_next().is_some() {}
                    after.spawn(async move {
                        if timeout(AFTER_SAVING_LIMIT, left.run(saved)).await.is_err() {
                            tracing::warn!("work left after saving new devices ran out of time");
                        }
                    });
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
    // Either way the sign-in is over: drop it and what it learned. Nothing
    // saved: the flow is told first, to undo what it can.
    if new_things.is_none() {
        end(state, step.clone(), None).await;
        return Ok(step);
    }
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
    let (flow, offered, showing, pending, used_kept, wifi_failures, new_step) = match state {
        SignIn::Open {
            flow,
            offered,
            showing,
            pending,
            used_kept,
            wifi_failures,
            new_step,
            ..
        } => (
            flow,
            offered,
            showing,
            pending,
            used_kept,
            wifi_failures,
            new_step,
        ),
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
            if let Some(problem) = error {
                // A join that failed: what was just typed is never kept,
                // and a kept password that failed is forgotten (not when
                // the device only hears that network faintly).
                let tried = pending.take().is_some() | used_kept.is_some();
                if let Some(network) = used_kept.take()
                    && problem != WifiProblem::TooFar
                {
                    work.kept.forget(&work.starter, &network);
                }
                if tried {
                    *wifi_failures = wifi_failures.saturating_add(1);
                }
            }
            if *wifi_failures >= MAX_WIFI_TRIES {
                // Each wrong password crossed the air in the clear: enough.
                return too_many_joins(state).await;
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
            end(state, step.clone(), Some(stopped)).await;
            return step;
        }
        Err(_) => failed(AccountFailure::Offline),
    };
    if matches!(step, AccountStep::Failed { .. }) {
        end(state, step.clone(), None).await;
    }
    step
}

/// The home's changes a flow's work after saving may make: on the entries
/// it added only, and only while each is as it last left it.
struct Saved {
    runtime: Arc<Runtime>,
    /// Each entry it may change, and its driver settings as it last left
    /// them.
    allowed: Mutex<std::collections::BTreeMap<DeviceId, serde_json::Value>>,
}

impl Saved {
    fn new(runtime: Arc<Runtime>, added: &[AddedDevice]) -> Self {
        let configs = runtime.device_configs();
        let allowed = added
            .iter()
            .filter_map(|added| {
                let config = configs.iter().find(|config| config.id == added.id)?;
                Some((added.id.clone(), config.config.clone()))
            })
            .collect();
        Self {
            runtime,
            allowed: Mutex::new(allowed),
        }
    }

    /// Whether `id` is one of its entries, still as it left it.
    fn as_left(&self, id: &DeviceId) -> bool {
        let expected = self
            .allowed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned();
        let Some(expected) = expected else {
            return false;
        };
        self.runtime
            .device_configs()
            .into_iter()
            .any(|config| &config.id == id && config.config == expected)
    }
}

#[vesta_core::async_trait]
impl SavedDevices for Saved {
    async fn still_there(&self, id: &DeviceId) -> bool {
        self.as_left(id)
    }

    async fn set_config(&self, id: &DeviceId, config: serde_json::Value) -> Result<(), SavedError> {
        if !self.as_left(id) {
            return Err(SavedError::NotAllowed);
        }
        self.runtime
            .replace_driver_config(id, config.clone())
            .await
            .map_err(|failure| match failure {
                crate::runtime::SwapError::Invalid => SavedError::Invalid,
                crate::runtime::SwapError::Store(error) => {
                    tracing::error!("could not save a device's new settings: {error:#}");
                    SavedError::Failed
                }
            })?;
        self.allowed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.clone(), config);
        Ok(())
    }

    async fn remove(&self, id: &DeviceId) -> Result<(), SavedError> {
        if !self.as_left(id) {
            return Err(SavedError::NotAllowed);
        }
        self.runtime
            .remove_device(id)
            .await
            .map_err(|_| SavedError::Failed)?;
        self.allowed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
        Ok(())
    }
}

/// Ends a sign-in that handed nothing over: its flow is told first
/// ([`AccountFlow::cancel`], to undo what it can), then dropped with what
/// it learned.
async fn end(state: &mut SignIn, step: AccountStep, new_step: Option<NewStep>) {
    if let SignIn::Open { flow, .. } = state {
        let _ = timeout(CANCEL_TIMEOUT, flow.cancel()).await;
    }
    *state = SignIn::Ended(step, None, new_step);
}

/// Something new, stopped: the device could not join the Wi-Fi
/// [`MAX_WIFI_TRIES`] times.
async fn too_many_joins(state: &mut SignIn) -> AccountStep {
    let stopped = NewStep::Stopped {
        reason: AddProblem::WifiFailed,
        help: Vec::new(),
    };
    let step = failed(AccountFailure::Other);
    end(state, step.clone(), Some(stopped)).await;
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
        .route(
            "/api/v1/account-sessions/{id}/wifi",
            post(give_wifi_route).route_layer(middleware::from_fn(home_only)),
        )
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
            Self::UsePhone => refuse(StatusCode::FORBIDDEN, "use_a_phone"),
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

async fn session(
    State(accounts): State<Arc<Accounts>>,
    Path(id): Path<String>,
    Extension(identity): Extension<Identity>,
) -> Response {
    respond(accounts.ask(&id, Ask::Show, &identity).await)
}

async fn give_answer(
    State(accounts): State<Arc<Accounts>>,
    Path(id): Path<String>,
    Extension(identity): Extension<Identity>,
    body: Result<Json<AccountAnswer>, JsonRejection>,
) -> Response {
    let Ok(Json(AccountAnswer { value })) = body else {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request");
    };
    respond(accounts.ask(&id, Ask::Answer(value), &identity).await)
}

async fn skip(
    State(accounts): State<Arc<Accounts>>,
    Path(id): Path<String>,
    Extension(identity): Extension<Identity>,
) -> Response {
    respond(accounts.ask(&id, Ask::Skip, &identity).await)
}

async fn add(
    State(accounts): State<Arc<Accounts>>,
    Path(id): Path<String>,
    Extension(identity): Extension<Identity>,
    body: Result<Json<AccountChoice>, JsonRejection>,
) -> Response {
    let Ok(Json(AccountChoice { things })) = body else {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request");
    };
    respond(accounts.ask(&id, Ask::Add(things), &identity).await)
}

/// The home's Wi-Fi for a new device. From away it is refused before the
/// body is read ([`home_only`]); a phone's app must not send it from away
/// at all, since by then it has crossed a relay (encrypted).
async fn give_wifi_route(
    State(accounts): State<Arc<Accounts>>,
    Path(id): Path<String>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    body: Result<Json<WifiAnswer>, JsonRejection>,
) -> Response {
    let Ok(Json(wifi)) = body else {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request");
    };
    // The phone's own face or fingerprint check: set by its app's own code
    // after the prompt, stripped by its proxy from anything the page sends.
    let checked = matches!(identity.kind, IdentityKind::Phone { .. })
        && headers
            .get(CONFIRMED_BY_HEADER)
            .and_then(|value| value.to_str().ok())
            .and_then(Confirmation::from_header)
            == Some(Confirmation::PhoneBiometrics);
    respond(accounts.ask(&id, Ask::Wifi(wifi, checked), &identity).await)
}

/// Refuses a phone from away before anything of the request is read.
async fn home_only(request: Request, next: Next) -> Response {
    let away = request.extensions().get::<Identity>().is_some_and(away);
    if away {
        Refused::NotAtHome.into_response()
    } else {
        next.run(request).await
    }
}

async fn cancel(
    State(accounts): State<Arc<Accounts>>,
    Path(id): Path<String>,
    Extension(identity): Extension<Identity>,
) -> StatusCode {
    accounts.cancel(&id, &identity);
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
            ("POST", "/api/v1/account-sessions/x/skip"),
            ("POST", "/api/v1/account-sessions/x/wifi"),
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
            accounts.ask(&ids[0], Ask::Show, &Identity::DEV).await.err(),
            Some(Refused::Gone),
            "the oldest made room"
        );
        assert!(ids.iter().all(|id| id.len() >= 43), "256 random bits");

        // Using one keeps it; the rest go idle and are dropped without
        // anyone asking for them.
        tokio::time::advance(IDLE - Duration::from_secs(30)).await;
        accounts
            .ask(&ids[1], Ask::Show, &Identity::DEV)
            .await
            .unwrap();
        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::task::yield_now().await;
        assert_eq!(accounts.sessions().list.len(), 1);
        accounts
            .ask(&ids[1], Ask::Show, &Identity::DEV)
            .await
            .unwrap();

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

    use vesta_core::account::{AfterSaving, FoundThing, SeenNetwork, Signal, WifiSecurity};
    use vesta_core::pairing::{Phone, PhoneLink, PhoneRole};
    use vesta_core::{DeviceConfig, EndpointType, LocalizedText};
    use vesta_drivers::DemoNewThing;

    use crate::memory_link::MemoryLink;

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

    fn answer_wifi(password: Option<&str>, remembered: bool) -> WifiAnswer {
        WifiAnswer {
            network: DemoNewThing::HOME_WIFI.to_owned(),
            password: password.map(|password| WifiPassword::new(password.to_owned())),
            remembered,
        }
    }

    /// The Wi-Fi typed (`checked`: the phone's own check passed).
    fn wifi(password: Option<&str>, remembered: bool, checked: bool) -> Ask {
        Ask::Wifi(answer_wifi(password, remembered), checked)
    }

    /// Walks a session to the Wi-Fi step.
    async fn to_wifi(accounts: &Arc<Accounts>, identity: &Identity) -> AccountSession {
        let session = accounts.begin(DemoNewThing::ID, identity).await.unwrap();
        assert!(matches!(session.step, AccountStep::Working { .. }));
        tokio::time::advance(Duration::from_secs(2)).await;
        let picked = accounts
            .ask(&session.id, Ask::Show, identity)
            .await
            .unwrap();
        let Some(NewStep::Pick { options, .. }) = picked.new_step else {
            panic!("expected the choice: {:?}", picked.new_step);
        };
        assert!(
            matches!(picked.step, AccountStep::Working { .. }),
            "today's panel waits"
        );
        accounts
            .ask(&session.id, Ask::Answer(options[0].id.clone()), identity)
            .await
            .unwrap();
        tokio::time::advance(Duration::from_secs(3)).await;
        accounts
            .ask(&session.id, Ask::Show, identity)
            .await
            .unwrap()
    }

    /// Walks a session from the Wi-Fi step to `done`.
    async fn to_done(accounts: &Arc<Accounts>, id: &str, identity: &Identity) -> AccountSession {
        tokio::time::advance(Duration::from_secs(3)).await;
        let review = accounts.ask(id, Ask::Show, identity).await.unwrap();
        let AccountStep::Review { found } = review.step else {
            panic!("expected the one it set up: {:?}", review.step);
        };
        accounts
            .ask(id, Ask::Add(vec![found[0].id.clone()]), identity)
            .await
            .unwrap()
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

        // A wrong password does not join, and is not kept.
        let wrong = accounts
            .ask(
                &id,
                wifi(Some(DemoNewThing::WRONG_PASSWORD), false, false),
                &me,
            )
            .await
            .unwrap();
        assert!(matches!(
            wrong.new_step,
            Some(NewStep::Wifi {
                error: Some(WifiProblem::CouldNotJoin),
                remembered: None,
                ..
            })
        ));
        assert_eq!(accounts.kept.len(), 0, "the wrong one was never kept");
        let joining = accounts
            .ask(&id, wifi(Some(" right password "), false, false), &me)
            .await
            .unwrap();
        assert!(matches!(joining.step, AccountStep::Working { .. }));
        assert_eq!(joining.new_step, None);
        // No longer the Wi-Fi step: another answer for it is refused.
        assert_eq!(
            accounts
                .ask(&id, wifi(Some("again"), false, false), &me)
                .await
                .err(),
            Some(Refused::NotAsked)
        );
        let done = to_done(&accounts, &id, &me).await;
        assert_eq!(done.step, AccountStep::Done { added: 1 });
        assert_eq!(done.new_things, Some(vec!["demo_light".to_owned()]));
        assert_eq!(
            accounts.ask(&id, Ask::Show, &me).await.unwrap().new_things,
            Some(vec!["demo_light".to_owned()])
        );
        assert_eq!(accounts.kept.len(), 1, "kept once it joined with it");

        // The next device: offered again to this phone, used only with its
        // own check (its app's header, never the page's body).
        let next = to_wifi(&accounts, &me).await;
        assert!(matches!(
            &next.new_step,
            Some(NewStep::Wifi { remembered: Some(network), .. }) if network == DemoNewThing::HOME_WIFI
        ));
        assert_eq!(
            accounts
                .ask(&next.id, wifi(None, true, false), &me)
                .await
                .err(),
            Some(Refused::NotConfirmed)
        );
        // A password and "the one kept" at once: which one is meant?
        assert_eq!(
            accounts
                .ask(&next.id, wifi(Some("x"), true, true), &me)
                .await
                .err(),
            Some(Refused::InvalidRequest)
        );
        let used = accounts
            .ask(&next.id, wifi(None, true, true), &me)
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
        let one = phone("phone-1", false);
        let first = to_wifi(&accounts, &one).await;
        accounts
            .ask(&first.id, wifi(Some("right password"), false, false), &one)
            .await
            .unwrap();
        to_done(&accounts, &first.id, &one).await;
        assert_eq!(accounts.kept.len(), 1);

        // Another phone: nothing kept for it, nothing offered.
        let two = phone("phone-2", false);
        let other = to_wifi(&accounts, &two).await;
        assert!(matches!(
            other.new_step,
            Some(NewStep::Wifi {
                remembered: None,
                ..
            })
        ));
        assert_eq!(
            accounts
                .ask(&other.id, wifi(None, true, true), &two)
                .await
                .err(),
            Some(Refused::NothingKept)
        );
        accounts.cancel(&other.id, &two);

        // An hour after its last use it is gone, by a timer, even if nobody
        // asks.
        tokio::time::advance(KEEP_WIFI + Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        assert_eq!(accounts.kept.len(), 0, "wiped on time");
        let later = to_wifi(&accounts, &one).await;
        assert!(matches!(
            later.new_step,
            Some(NewStep::Wifi {
                remembered: None,
                ..
            })
        ));
        assert_eq!(
            accounts
                .ask(&later.id, wifi(None, true, true), &one)
                .await
                .err(),
            Some(Refused::NothingKept)
        );

        // The panel and other screens type it every time: never kept.
        let kept = Arc::new(Kept::default());
        kept.keep(
            &Starter::Panel,
            "Home Wi-Fi",
            WifiPassword::new("x".to_owned()),
        );
        assert_eq!(kept.len(), 0);
        assert_eq!(
            kept.which(&Starter::Panel, &[Some("Home Wi-Fi".to_owned())]),
            None
        );
    }

    #[tokio::test(start_paused = true)]
    async fn three_failed_joins_stop_it_and_nothing_is_kept() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        new_thing(&accounts);
        let me = phone("phone-1", false);
        let session = to_wifi(&accounts, &me).await;
        let mut last = None;
        for _ in 0..3 {
            last = Some(
                accounts
                    .ask(
                        &session.id,
                        wifi(Some(DemoNewThing::WRONG_PASSWORD), false, false),
                        &me,
                    )
                    .await
                    .unwrap(),
            );
        }
        let last = last.unwrap();
        assert!(matches!(
            last.new_step,
            Some(NewStep::Stopped {
                reason: AddProblem::WifiFailed,
                ..
            })
        ));
        assert_eq!(accounts.kept.len(), 0, "a wrong one is never kept");
        let next = to_wifi(&accounts, &me).await;
        assert!(matches!(
            next.new_step,
            Some(NewStep::Wifi {
                remembered: None,
                ..
            })
        ));
    }

    /// A device that says it is joining, then (if it `reports`) that it
    /// could not, and never gives up by itself. Counts the passwords it was
    /// given and whether it was told it ended.
    #[derive(Default)]
    struct NeverJoins {
        reports: bool,
        begin_wait: Duration,
        panics: bool,
        given: Arc<AtomicUsize>,
        cancelled: Arc<AtomicUsize>,
    }

    impl NeverJoins {
        fn reporting() -> Self {
            Self {
                reports: true,
                ..Self::default()
            }
        }
    }

    struct NeverJoinsFlow {
        reports: bool,
        panics: bool,
        given: Arc<AtomicUsize>,
        cancelled: Arc<AtomicUsize>,
        joining: bool,
    }

    #[vesta_core::async_trait]
    impl AccountProvider for NeverJoins {
        fn info(&self) -> AccountProviderInfo {
            AccountProviderInfo {
                id: "never_joins".to_owned(),
                name: "Never joins".to_owned(),
                summary: LocalizedText::new("Test", "Prueba"),
                way: Some(AddWay::NewNearby),
            }
        }

        async fn begin(
            &self,
            _existing: Vec<DeviceConfig>,
        ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
            tokio::time::sleep(self.begin_wait).await;
            Ok(Box::new(NeverJoinsFlow {
                reports: self.reports,
                panics: self.panics,
                given: Arc::clone(&self.given),
                cancelled: Arc::clone(&self.cancelled),
                joining: false,
            }))
        }
    }

    #[vesta_core::async_trait]
    impl AccountFlow for NeverJoinsFlow {
        async fn step(&mut self) -> FlowStep {
            assert!(!self.panics, "a flow with a bug");
            if std::mem::take(&mut self.joining) {
                return FlowStep::Working {
                    title: LocalizedText::new("Joining", "Conectando"),
                };
            }
            FlowStep::Wifi {
                networks: vec![SeenNetwork {
                    name: Some(DemoNewThing::HOME_WIFI.to_owned()),
                    signal: Signal::Good,
                    security: WifiSecurity::Protected,
                }],
                error: (self.reports && self.given.load(Ordering::SeqCst) > 0)
                    .then_some(WifiProblem::CouldNotJoin),
            }
        }

        async fn answer(&mut self, _value: &str) -> Result<(), AccountFailure> {
            Err(AccountFailure::Other)
        }

        async fn wifi(&mut self, _credentials: WifiCredentials) -> Result<(), AccountFailure> {
            self.given.fetch_add(1, Ordering::SeqCst);
            self.joining = true;
            Ok(())
        }

        async fn finish(
            &mut self,
            _chosen: &[String],
        ) -> Result<Vec<DeviceConfig>, AccountFailure> {
            Err(AccountFailure::Other)
        }

        async fn cancel(&mut self) {
            self.cancelled.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_hub_stops_a_flow_after_three_failed_joins() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        let provider = NeverJoins::reporting();
        let (given, cancelled) = (Arc::clone(&provider.given), Arc::clone(&provider.cancelled));
        accounts.set_demo_providers(vec![Arc::new(provider)]);
        let me = phone("phone-1", false);
        let session = accounts.begin("never_joins", &me).await.unwrap();
        for attempt in 1..=3 {
            let joining = accounts
                .ask(
                    &session.id,
                    wifi(Some(&format!("try {attempt}")), false, false),
                    &me,
                )
                .await
                .unwrap();
            assert!(matches!(joining.step, AccountStep::Working { .. }));
            assert_eq!(accounts.kept.len(), 0, "joining proves nothing yet");
            let step = accounts.ask(&session.id, Ask::Show, &me).await.unwrap();
            if attempt < 3 {
                assert!(matches!(step.new_step, Some(NewStep::Wifi { .. })));
            } else {
                assert!(matches!(
                    step.new_step,
                    Some(NewStep::Stopped {
                        reason: AddProblem::WifiFailed,
                        ..
                    })
                ));
            }
        }
        // Ended: another password reaches nothing, the answer says how it
        // ended.
        let after = accounts
            .ask(&session.id, wifi(Some("fourth"), false, false), &me)
            .await
            .unwrap();
        assert!(matches!(
            after.new_step,
            Some(NewStep::Stopped {
                reason: AddProblem::WifiFailed,
                ..
            })
        ));
        assert_eq!(accounts.kept.len(), 0);
        assert_eq!(given.load(Ordering::SeqCst), 3);
        assert_eq!(cancelled.load(Ordering::SeqCst), 1, "the flow was told");
    }

    #[tokio::test(start_paused = true)]
    async fn a_flow_that_never_says_a_join_failed_gets_three_passwords_all_the_same() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        let provider = NeverJoins::default();
        let (given, cancelled) = (Arc::clone(&provider.given), Arc::clone(&provider.cancelled));
        accounts.set_demo_providers(vec![Arc::new(provider)]);
        let me = phone("phone-1", false);
        let session = accounts.begin("never_joins", &me).await.unwrap();
        let mut last = None;
        for attempt in 1..=4 {
            last = Some(
                accounts
                    .ask(
                        &session.id,
                        wifi(Some(&format!("try {attempt}")), false, false),
                        &me,
                    )
                    .await
                    .unwrap(),
            );
            // Joining, then the Wi-Fi again with no word of a failure.
            let again = accounts.ask(&session.id, Ask::Show, &me).await.unwrap();
            if attempt < 4 {
                assert!(matches!(
                    again.new_step,
                    Some(NewStep::Wifi { error: None, .. })
                ));
            }
        }
        assert!(matches!(
            last.unwrap().new_step,
            Some(NewStep::Stopped {
                reason: AddProblem::WifiFailed,
                ..
            })
        ));
        assert_eq!(
            given.load(Ordering::SeqCst),
            3,
            "the fourth never reached it"
        );
        assert_eq!(cancelled.load(Ordering::SeqCst), 1);
        assert_eq!(accounts.kept.len(), 0);
    }

    #[test]
    fn a_kept_password_runs_out_on_either_clock() {
        let (now, now_at) = (Instant::now(), std::time::SystemTime::now());
        let kept = |used_at| KeptWifi {
            starter: Starter::Dev,
            network: "Home Wi-Fi".to_owned(),
            password: WifiPassword::new("x".to_owned()),
            used: now,
            used_at,
        };
        let fresh = kept(now_at);
        assert!(fresh.alive(now, now_at));
        assert!(!fresh.alive(now + KEEP_WIFI, now_at), "the monotonic hour");
        // The machine slept: its monotonic clock stood still, the wall's
        // did not.
        assert!(!fresh.alive(now, now_at + KEEP_WIFI));
        let slept = kept(now_at.checked_sub(KEEP_WIFI * 2).unwrap());
        assert!(!slept.alive(now, now_at));
        // A wall clock set back proves nothing either way: the monotonic
        // one decides.
        assert!(fresh.alive(now, now_at.checked_sub(Duration::from_secs(60)).unwrap()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_flow_with_a_bug_ends_and_frees_the_slot() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        accounts.set_demo_providers(vec![Arc::new(NeverJoins {
            panics: true,
            ..NeverJoins::default()
        })]);
        assert_eq!(
            accounts
                .begin("never_joins", &phone("phone-1", false))
                .await
                .err(),
            Some(Refused::Unavailable)
        );
        accounts.set_demo_providers(vec![Arc::new(NeverJoins::default())]);
        accounts
            .begin("never_joins", &phone("phone-2", false))
            .await
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_phone_removed_from_the_home_frees_the_slot_it_held() {
        let mut tasks = JoinSet::new();
        let admin = |id: &str| Phone {
            id: id.to_owned(),
            name: id.to_owned(),
            role: PhoneRole::Admin,
            added_at: vesta_core::Timestamp::UNIX_EPOCH,
            expires_at: None,
            last_seen_at: None,
            connected: true,
            invited_by: None,
            let_in_by: None,
        };
        let link = MemoryLink::with_phones(vec![admin("phone-1"), admin("phone-2")]);
        let options = HubOptions {
            phone_link: Some(Arc::new(link.clone())),
            ..HubOptions::default()
        };
        let runtime = Runtime::start(
            &HubConfig::from_json(HOME).unwrap(),
            &Registry::builtin(),
            &options,
            &mut tasks,
        );
        let accounts = Arc::new(Accounts::new(runtime));
        new_thing(&accounts);
        accounts
            .begin(DemoNewThing::ID, &phone("phone-1", false))
            .await
            .unwrap();
        let two = phone("phone-2", false);
        assert_eq!(
            accounts.begin(DemoNewThing::ID, &two).await.err(),
            Some(Refused::OneAtATime)
        );
        link.remove_phone("phone-1").await.unwrap();
        accounts.begin(DemoNewThing::ID, &two).await.unwrap();
    }

    /// A device shared from another app: only its number, no radio.
    struct SharedByNumber;

    struct AskingForTheNumber;

    #[vesta_core::async_trait]
    impl AccountProvider for SharedByNumber {
        fn info(&self) -> AccountProviderInfo {
            AccountProviderInfo {
                id: "shared_by_number".to_owned(),
                name: "Shared".to_owned(),
                summary: LocalizedText::new("Test", "Prueba"),
                way: Some(AddWay::Shared),
            }
        }

        async fn begin(
            &self,
            _existing: Vec<DeviceConfig>,
        ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
            Ok(Box::new(AskingForTheNumber))
        }
    }

    #[vesta_core::async_trait]
    impl AccountFlow for AskingForTheNumber {
        async fn step(&mut self) -> FlowStep {
            FlowStep::Working {
                title: LocalizedText::new("Looking", "Buscando"),
            }
        }

        async fn answer(&mut self, _value: &str) -> Result<(), AccountFailure> {
            Ok(())
        }

        async fn finish(
            &mut self,
            _chosen: &[String],
        ) -> Result<Vec<DeviceConfig>, AccountFailure> {
            Err(AccountFailure::Other)
        }
    }

    /// The panel types the number another app shows (no radio needed), as
    /// a phone at home can; from away, nobody.
    #[tokio::test(start_paused = true)]
    async fn a_device_shared_by_number_is_started_on_the_panel_at_home_only() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        accounts.set_demo_providers(vec![Arc::new(SharedByNumber)]);
        let first = accounts
            .begin("shared_by_number", &Identity::LOCAL_PANEL)
            .await
            .unwrap();
        accounts
            .begin("shared_by_number", &phone("phone-1", false))
            .await
            .unwrap();
        // The panel starting again replaces its own: it never holds every
        // slot.
        for _ in 0..MAX_ACCOUNT_SESSIONS {
            accounts
                .begin("shared_by_number", &Identity::LOCAL_PANEL)
                .await
                .unwrap();
        }
        assert_eq!(accounts.sessions().list.len(), 2);
        assert!(
            accounts
                .ask(&first.id, Ask::Show, &Identity::LOCAL_PANEL)
                .await
                .is_err(),
            "the panel's first one was replaced"
        );
        assert_eq!(
            accounts
                .begin("shared_by_number", &phone("phone-2", true))
                .await
                .err(),
            Some(Refused::NotAtHome)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn something_new_is_at_home_only_for_its_starter_and_one_at_a_time() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        new_thing(&accounts);
        let (one, two) = (phone("phone-1", false), phone("phone-2", false));
        assert_eq!(
            accounts
                .begin(DemoNewThing::ID, &phone("phone-1", true))
                .await
                .err(),
            Some(Refused::NotAtHome)
        );
        assert_eq!(
            accounts
                .begin(DemoNewThing::ID, &Identity::LOCAL_PANEL)
                .await
                .err(),
            Some(Refused::UsePhone),
            "the panel starts none"
        );
        let first = accounts.begin(DemoNewThing::ID, &one).await.unwrap();
        // The same phone, from away: refused; another caller holding its
        // id: as if it did not exist.
        assert_eq!(
            accounts
                .ask(&first.id, Ask::Show, &phone("phone-1", true))
                .await
                .err(),
            Some(Refused::NotAtHome)
        );
        for other in [&two, &Identity::LOCAL_PANEL, &Identity::DEV] {
            assert_eq!(
                accounts.ask(&first.id, Ask::Show, other).await.err(),
                Some(Refused::Gone)
            );
            accounts.cancel(&first.id, other);
        }
        accounts.ask(&first.id, Ask::Show, &one).await.unwrap();

        assert_eq!(
            accounts.begin(DemoNewThing::ID, &two).await.err(),
            Some(Refused::OneAtATime)
        );
        // Room made for other sign-ins never pushes it out.
        accounts.set_demo_providers(vec![
            Arc::new(DemoNewThing::with_waits(
                Duration::from_secs(1),
                Duration::from_secs(1),
                Duration::from_secs(1),
                Duration::from_secs(1),
            )),
            Arc::new(vesta_drivers::DemoApp::new()),
        ]);
        for _ in 0..MAX_ACCOUNT_SESSIONS {
            accounts.begin("demo_app", &two).await.unwrap();
        }
        accounts.ask(&first.id, Ask::Show, &one).await.unwrap();
        assert_eq!(
            accounts.begin(DemoNewThing::ID, &two).await.err(),
            Some(Refused::OneAtATime)
        );
        // The same phone starting again replaces its own.
        let again = accounts.begin(DemoNewThing::ID, &one).await.unwrap();
        assert_eq!(
            accounts.ask(&first.id, Ask::Show, &one).await.err(),
            Some(Refused::Gone)
        );
        // Kept looking at for longer than a device waits: it runs out.
        for _ in 0..21 {
            tokio::time::advance(Duration::from_secs(60)).await;
            let _ = accounts.ask(&again.id, Ask::Show, &one).await;
        }
        assert_eq!(
            accounts.ask(&again.id, Ask::Show, &one).await.err(),
            Some(Refused::Gone)
        );
        accounts.begin(DemoNewThing::ID, &two).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn two_phones_starting_at_once_get_one_slot() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        // Its service takes a moment to answer: both would find the slot
        // free if nothing kept the second waiting.
        accounts.set_demo_providers(vec![Arc::new(NeverJoins {
            begin_wait: Duration::from_secs(1),
            ..NeverJoins::default()
        })]);
        let (one, two) = (phone("phone-1", false), phone("phone-2", false));
        let (a, b) = tokio::join!(
            accounts.begin("never_joins", &one),
            accounts.begin("never_joins", &two)
        );
        assert_eq!(
            [a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(),
            1,
            "{:?} {:?}",
            a.err(),
            b.err()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_ended_one_blocks_nobody() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        new_thing(&accounts);
        let one = phone("phone-1", false);
        let session = accounts.begin(DemoNewThing::ID, &one).await.unwrap();
        tokio::time::advance(Duration::from_secs(2)).await;
        accounts.ask(&session.id, Ask::Show, &one).await.unwrap();
        let stopped = accounts
            .ask(&session.id, Ask::Answer("demo_new_plug".to_owned()), &one)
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
    }

    #[tokio::test]
    async fn the_wifi_from_away_is_refused_before_its_body_is_read() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        new_thing(&accounts);
        let router: Router = routes(Arc::clone(&accounts)).layer(Extension(phone("phone-1", true)));
        // A body that never ends: answered at once all the same.
        let (_sender, body) =
            tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(1);
        let stream = tokio_stream_from(body);
        let request = HttpRequest::builder()
            .method("POST")
            .uri("/api/v1/account-sessions/x/wifi")
            .header("content-type", "application/json")
            .body(Body::from_stream(stream))
            .unwrap();
        let response = tokio::time::timeout(Duration::from_secs(2), router.oneshot(request))
            .await
            .expect("answered without reading the body")
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    /// A stream of a channel's items (no extra crate for it).
    fn tokio_stream_from(
        mut receiver: tokio::sync::mpsc::Receiver<Result<axum::body::Bytes, std::io::Error>>,
    ) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> {
        futures_util::stream::poll_fn(move |cx| receiver.poll_recv(cx))
    }

    #[tokio::test(start_paused = true)]
    async fn the_wifi_password_is_in_no_answer_and_no_log() {
        use std::sync::Mutex as StdMutex;

        #[derive(Clone, Default)]
        struct Captured(Arc<StdMutex<Vec<u8>>>);
        impl std::io::Write for Captured {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        new_thing(&accounts);
        let me = phone("phone-1", false);
        let session = to_wifi(&accounts, &me).await;
        let mut answers = vec![
            accounts
                .ask(&session.id, wifi(Some("hunter2-SECRET"), false, false), &me)
                .await
                .unwrap(),
        ];
        answers.push(to_done(&accounts, &session.id, &me).await);
        let next = to_wifi(&accounts, &me).await;
        answers.push(next.clone());
        answers.push(
            accounts
                .ask(&next.id, wifi(None, true, true), &me)
                .await
                .unwrap(),
        );
        for answer in &answers {
            let json = serde_json::to_string(answer).unwrap();
            assert!(!json.contains("SECRET"), "{json}");
        }
        let typed = answer_wifi(Some("hunter2-SECRET"), false);
        assert!(!format!("{typed:?}").contains("SECRET"));
        let log = String::from_utf8(
            captured
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        )
        .unwrap();
        assert!(!log.contains("SECRET"), "{log}");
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
        /// `finish` waits for this, when set; `finishing` counts its starts.
        hold: Option<Arc<tokio::sync::Notify>>,
        finishing: Arc<AtomicUsize>,
    }

    struct LeavesFlow {
        after: Arc<tokio::sync::Notify>,
        finished: Arc<AtomicUsize>,
        cancelled: Arc<AtomicUsize>,
        hold: Option<Arc<tokio::sync::Notify>>,
        finishing: Arc<AtomicUsize>,
    }

    struct Left {
        after: Arc<tokio::sync::Notify>,
        finished: Arc<AtomicUsize>,
    }

    #[vesta_core::async_trait]
    impl AfterSaving for Left {
        async fn run(self: Box<Self>, _home: Arc<dyn SavedDevices>) {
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
                way: Some(AddWay::OnNetwork),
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
                hold: self.hold.clone(),
                finishing: Arc::clone(&self.finishing),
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
                    note: None,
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
            self.finishing.fetch_add(1, Ordering::SeqCst);
            if let Some(hold) = &self.hold {
                hold.notified().await;
            }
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
            Some(Box::new(Left {
                after: Arc::clone(&self.after),
                finished: Arc::clone(&self.finished),
            }))
        }

        async fn cancel(&mut self) {
            self.cancelled.fetch_add(1, Ordering::SeqCst);
        }
    }

    async fn until(count: &AtomicUsize, wanted: usize) -> usize {
        for _ in 0..200 {
            if count.load(Ordering::SeqCst) >= wanted {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        count.load(Ordering::SeqCst)
    }

    #[tokio::test]
    async fn work_after_saving_outlives_its_session_and_a_dropped_flow_is_told() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        let leaves = Leaves {
            after: Arc::new(tokio::sync::Notify::new()),
            finished: Arc::new(AtomicUsize::new(0)),
            cancelled: Arc::new(AtomicUsize::new(0)),
            hold: None,
            finishing: Arc::new(AtomicUsize::new(0)),
        };
        let (after, finished, cancelled) = (
            Arc::clone(&leaves.after),
            Arc::clone(&leaves.finished),
            Arc::clone(&leaves.cancelled),
        );
        accounts.set_demo_providers(vec![Arc::new(leaves)]);
        let me = Identity::DEV;
        let session = accounts.begin("leaves", &me).await.unwrap();
        let done = accounts
            .ask(&session.id, Ask::Add(vec!["lamp".to_owned()]), &me)
            .await
            .unwrap();
        assert_eq!(done.step, AccountStep::Done { added: 1 });
        // The session goes at once; the work it left still finishes, and
        // a flow that handed its devices over is not told it was dropped.
        accounts.cancel(&session.id, &me);
        after.notify_one();
        assert_eq!(until(&finished, 1).await, 1);
        assert_eq!(cancelled.load(Ordering::SeqCst), 0);

        // A flow dropped before it handed anything over is told: cancelled,
        // and pushed out to make room for newer ones.
        let open = accounts.begin("leaves", &me).await.unwrap();
        accounts.cancel(&open.id, &me);
        assert_eq!(until(&cancelled, 1).await, 1);
        assert_eq!(
            accounts.ask(&open.id, Ask::Show, &me).await.err(),
            Some(Refused::Gone)
        );
        for _ in 0..=MAX_ACCOUNT_SESSIONS {
            accounts.begin("leaves", &me).await.unwrap();
        }
        assert_eq!(until(&cancelled, 2).await, 2);
    }

    #[tokio::test]
    async fn a_session_dropped_while_handing_over_adds_nothing_and_is_told() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        let hold = Arc::new(tokio::sync::Notify::new());
        let leaves = Leaves {
            after: Arc::new(tokio::sync::Notify::new()),
            finished: Arc::new(AtomicUsize::new(0)),
            cancelled: Arc::new(AtomicUsize::new(0)),
            hold: Some(Arc::clone(&hold)),
            finishing: Arc::new(AtomicUsize::new(0)),
        };
        let (finishing, cancelled) = (Arc::clone(&leaves.finishing), Arc::clone(&leaves.cancelled));
        accounts.set_demo_providers(vec![Arc::new(leaves)]);
        let me = Identity::DEV;
        let session = accounts.begin("leaves", &me).await.unwrap();
        let adding = {
            let (accounts, id) = (Arc::clone(&accounts), session.id.clone());
            tokio::spawn(async move {
                accounts
                    .ask(&id, Ask::Add(vec!["lamp".to_owned()]), &Identity::DEV)
                    .await
            })
        };
        assert_eq!(
            until(&finishing, 1).await,
            1,
            "the app's service is answering"
        );
        accounts.cancel(&session.id, &me);
        hold.notify_one();
        assert_eq!(adding.await.unwrap().err(), Some(Refused::Gone));
        assert_eq!(cancelled.load(Ordering::SeqCst), 1, "told once");
        assert!(
            accounts
                .runtime
                .device_configs()
                .iter()
                .all(|device| device.id.as_str() != "lamp"),
            "nothing added"
        );
    }

    #[tokio::test]
    async fn cancelling_drops_the_sign_in() {
        let mut tasks = JoinSet::new();
        let accounts = accounts(&mut tasks);
        let id = accounts.begin("demo_app", &Identity::DEV).await.unwrap().id;
        let state = Arc::downgrade(&accounts.sessions().list[0].state);
        accounts.cancel(&id, &Identity::DEV);
        accounts.cancel("unknown", &Identity::DEV);
        for _ in 0..100 {
            if state.upgrade().is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(state.upgrade().is_none(), "the sign-in itself is gone");
        assert_eq!(
            accounts.ask(&id, Ask::Show, &Identity::DEV).await.err(),
            Some(Refused::Gone)
        );
        assert_eq!(
            accounts.begin("nope", &Identity::DEV).await.err(),
            Some(Refused::UnknownProvider)
        );
    }

    // -----------------------------------------------------------------------
    // A phone's radio, lent to a flow
    // -----------------------------------------------------------------------

    use vesta_core::account::{Advert, GattLink, GattUuid, NearbyRadio, RadioError};
    use vesta_core::pairing::{LentRadio, RadioLending};

    fn vendor_filter() -> RadioFilter {
        RadioFilter {
            manufacturer_ids: vec![0x0BA9],
            services: vec![GattUuid(0x5f6d_4f53_5f52_5043_5f53_5643_5f49_445f)],
        }
    }

    /// Something new that needs a radio: it keeps the one it is given.
    #[derive(Default)]
    struct Lends {
        radio: Arc<Mutex<Option<Arc<dyn NearbyRadio>>>>,
        gone: Arc<AtomicUsize>,
    }

    struct LendsFlow {
        radio: Arc<Mutex<Option<Arc<dyn NearbyRadio>>>>,
        gone: Arc<AtomicUsize>,
    }

    #[vesta_core::async_trait]
    impl AccountProvider for Lends {
        fn info(&self) -> AccountProviderInfo {
            AccountProviderInfo {
                id: "lends".to_owned(),
                name: "Lends".to_owned(),
                summary: LocalizedText::new("Test", "Prueba"),
                way: Some(AddWay::NewNearby),
            }
        }

        fn radio_filter(&self) -> Option<RadioFilter> {
            Some(vendor_filter())
        }

        async fn begin(
            &self,
            _existing: Vec<DeviceConfig>,
        ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
            Ok(Box::new(LendsFlow {
                radio: Arc::clone(&self.radio),
                gone: Arc::clone(&self.gone),
            }))
        }
    }

    #[vesta_core::async_trait]
    impl AccountFlow for LendsFlow {
        async fn step(&mut self) -> FlowStep {
            FlowStep::Nearby {
                title: LocalizedText::new("Near it", "Cerca"),
                help: Vec::new(),
            }
        }

        async fn answer(&mut self, _value: &str) -> Result<(), AccountFailure> {
            Err(AccountFailure::Other)
        }

        async fn finish(
            &mut self,
            _chosen: &[String],
        ) -> Result<Vec<DeviceConfig>, AccountFailure> {
            Err(AccountFailure::Other)
        }

        fn attach_radio(&mut self, radio: Arc<dyn NearbyRadio>) {
            *self.radio.lock().unwrap() = Some(radio);
        }

        fn radio_gone(&mut self) {
            self.radio.lock().unwrap().take();
            self.gone.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// The phone's end of the radio (what the link would carry).
    struct PhoneEnd;

    #[vesta_core::async_trait]
    impl NearbyRadio for PhoneEnd {
        async fn scan(&self, _listen: Duration) -> Result<Vec<Advert>, RadioError> {
            Ok(vec![Advert {
                id: "1".to_owned(),
                manufacturer_data: vec![(0x0BA9, vec![1])],
                services: Vec::new(),
                rssi: -50,
            }])
        }

        async fn connect(&self, _advert: &str) -> Result<Box<dyn GattLink>, RadioError> {
            Err(RadioError::OutOfReach)
        }
    }

    fn lent(phone_id: &str, session: &str) -> (LentRadio, RadioLending) {
        LentRadio::new(phone_id, session, Arc::new(PhoneEnd))
    }

    /// The Hub's answer to a lending, waited for a moment.
    async fn answer_to(
        lending: &mut RadioLending,
    ) -> Option<(RadioFilter, tokio::sync::oneshot::Receiver<()>)> {
        tokio::time::timeout(Duration::from_secs(5), lending.accepted())
            .await
            .expect("the Hub answers")
    }

    fn phone_of(id: &str, role: PhoneRole) -> Phone {
        Phone {
            id: id.to_owned(),
            name: id.to_owned(),
            role,
            added_at: vesta_core::Timestamp::UNIX_EPOCH,
            expires_at: None,
            last_seen_at: None,
            connected: true,
            invited_by: None,
            let_in_by: None,
        }
    }

    fn with_link(tasks: &mut JoinSet<()>, link: &MemoryLink) -> Arc<Accounts> {
        let options = HubOptions {
            phone_link: Some(Arc::new(link.clone())),
            ..HubOptions::default()
        };
        let runtime = Runtime::start(
            &HubConfig::from_json(HOME).unwrap(),
            &Registry::builtin(),
            &options,
            tasks,
        );
        Arc::new(Accounts::new(runtime))
    }

    #[tokio::test]
    async fn a_lent_radio_reaches_only_the_flow_its_phone_started() {
        let mut tasks = JoinSet::new();
        let link = MemoryLink::with_phones(vec![
            phone_of("phone-1", PhoneRole::Admin),
            phone_of("phone-2", PhoneRole::Admin),
            phone_of("phone-3", PhoneRole::Member),
        ]);
        let accounts = with_link(&mut tasks, &link);
        let lends = Lends::default();
        let (slot, gone) = (Arc::clone(&lends.radio), Arc::clone(&lends.gone));
        accounts.set_demo_providers(vec![Arc::new(lends), Arc::new(NeverJoins::default())]);
        // Something new of its own phone's, whose provider takes no radio.
        let no_radio = accounts
            .begin("never_joins", &phone("phone-1", false))
            .await
            .unwrap();
        let (radio, mut lending) = lent("phone-1", &no_radio.id);
        link.lend_radio(radio).unwrap();
        assert!(answer_to(&mut lending).await.is_none(), "takes no radio");
        // Starting again replaces it.
        let session = accounts
            .begin("lends", &phone("phone-1", false))
            .await
            .unwrap();

        // Another admin's phone, a member's, a name that is no session: all
        // told no.
        for (phone_id, id) in [
            ("phone-2", session.id.as_str()),
            ("phone-3", session.id.as_str()),
            ("phone-1", "not-a-session"),
        ] {
            let (radio, mut lending) = lent(phone_id, id);
            link.lend_radio(radio).unwrap();
            assert!(answer_to(&mut lending).await.is_none(), "{phone_id}");
        }
        assert!(slot.lock().unwrap().is_none());

        // Its own phone: the flow gets it, narrowed to the provider's filter.
        let (radio, mut lending) = lent("phone-1", &session.id);
        link.lend_radio(radio).unwrap();
        let (filter, _released) = answer_to(&mut lending).await.unwrap();
        assert_eq!(filter, vendor_filter());
        let radio = {
            let mut radio = None;
            for _ in 0..100 {
                radio = slot.lock().unwrap().clone();
                if radio.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            radio.expect("the flow has the radio")
        };
        assert_eq!(radio.scan(Duration::from_secs(1)).await.unwrap().len(), 1);

        // The phone stops lending: the flow hears it.
        drop(lending);
        for _ in 0..100 {
            if gone.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(gone.load(Ordering::SeqCst), 1);

        // Removed from the home: what the flow still holds does nothing.
        link.remove_phone("phone-1").await.unwrap();
        assert_eq!(
            radio.scan(Duration::from_secs(1)).await.err(),
            Some(RadioError::Gone)
        );
    }

    #[tokio::test]
    async fn a_lending_ends_with_its_session() {
        let mut tasks = JoinSet::new();
        let link = MemoryLink::with_phones(vec![phone_of("phone-1", PhoneRole::Admin)]);
        let accounts = with_link(&mut tasks, &link);
        let lends = Lends::default();
        let slot = Arc::clone(&lends.radio);
        accounts.set_demo_providers(vec![Arc::new(lends)]);
        let me = phone("phone-1", false);
        let session = accounts.begin("lends", &me).await.unwrap();
        let (radio, mut lending) = lent("phone-1", &session.id);
        link.lend_radio(radio).unwrap();
        let (_, released) = answer_to(&mut lending).await.unwrap();
        let mut radio = None;
        for _ in 0..100 {
            radio = slot.lock().unwrap().clone();
            if radio.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let radio = radio.expect("the flow has the radio");
        accounts.cancel(&session.id, &me);
        // The link closes the phone's connection when this resolves.
        tokio::time::timeout(Duration::from_secs(5), released)
            .await
            .expect("the lending is let go")
            .unwrap_err();
        // Whatever still holds the radio: the session is gone, so is it.
        assert_eq!(
            radio.scan(Duration::from_secs(1)).await.err(),
            Some(RadioError::Gone)
        );
    }

    // -----------------------------------------------------------------------
    // The work after saving: only its own entries
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn work_after_saving_changes_only_its_own_entries_as_it_left_them() {
        let mut tasks = JoinSet::new();
        let home = r#"{ "schema_version": 1, "home_name": "Test Home", "devices": [
            { "id": "fan", "name": "Fan", "driver": "sim", "config": { "model": "light", "seed": 2 } }
        ] }"#;
        let runtime = Runtime::start(
            &HubConfig::from_json(home).unwrap(),
            &Registry::builtin(),
            &HubOptions::default(),
            &mut tasks,
        );
        let new = |seed: u64| -> DeviceConfig {
            serde_json::from_value(serde_json::json!({
                "id": "new_lamp", "name": "New lamp", "driver": "sim",
                "config": { "model": "light", "seed": seed }
            }))
            .unwrap()
        };
        let added = runtime.add_devices_named(vec![new(3)]).await.unwrap();
        let ids: Vec<AddedDevice> = added
            .into_iter()
            .map(|(asked, id)| AddedDevice { asked, id })
            .collect();
        let new_id = ids[0].id.clone();
        let saved = Saved::new(Arc::clone(&runtime), &ids);
        let fan: DeviceId = "fan".parse().unwrap();
        let config_of = |id: &DeviceId| {
            runtime
                .device_configs()
                .into_iter()
                .find(|config| &config.id == id)
                .map(|config| config.config)
        };
        let seed = |seed: u64| serde_json::json!({ "model": "light", "seed": seed });
        // Another entry of the home: never.
        assert!(!saved.still_there(&fan).await);
        assert_eq!(
            saved.set_config(&fan, seed(9)).await,
            Err(SavedError::NotAllowed)
        );
        assert_eq!(saved.remove(&fan).await, Err(SavedError::NotAllowed));
        // Settings the driver cannot run with: nothing saved.
        assert_eq!(
            saved
                .set_config(&new_id, serde_json::json!({ "model": "no such model" }))
                .await,
            Err(SavedError::Invalid)
        );
        // Its own, as it left it: changed.
        assert!(saved.still_there(&new_id).await);
        saved.set_config(&new_id, seed(4)).await.unwrap();
        assert_eq!(config_of(&new_id), Some(seed(4)));
        // Changed by someone else since: no longer this work's to change.
        runtime
            .replace_driver_config(&new_id, seed(5))
            .await
            .unwrap();
        assert!(!saved.still_there(&new_id).await);
        assert_eq!(
            saved.set_config(&new_id, seed(6)).await,
            Err(SavedError::NotAllowed)
        );
        assert_eq!(saved.remove(&new_id).await, Err(SavedError::NotAllowed));
        assert_eq!(config_of(&new_id), Some(seed(5)));
        assert!(config_of(&fan).is_some());

        // Removed by the household and its id given to another: never that.
        let added = runtime.add_devices_named(vec![new(7)]).await.unwrap();
        let other: Vec<AddedDevice> = added
            .into_iter()
            .map(|(asked, id)| AddedDevice { asked, id })
            .collect();
        let saved = Saved::new(Arc::clone(&runtime), &other);
        let id = other[0].id.clone();
        runtime.remove_device(&id).await.unwrap();
        let again = runtime.add_devices_named(vec![new(8)]).await.unwrap();
        assert_eq!(again[0].1, id, "the same id, another device");
        assert!(!saved.still_there(&id).await);
        assert_eq!(saved.remove(&id).await, Err(SavedError::NotAllowed));
        // Its own, as it left it: removed.
        let added = runtime.add_devices_named(vec![new(10)]).await.unwrap();
        let own: Vec<AddedDevice> = added
            .into_iter()
            .map(|(asked, id)| AddedDevice { asked, id })
            .collect();
        let saved = Saved::new(Arc::clone(&runtime), &own);
        saved.remove(&own[0].id).await.unwrap();
        assert_eq!(config_of(&own[0].id), None);
    }
}
