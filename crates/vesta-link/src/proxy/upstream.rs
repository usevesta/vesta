//! The active home: one connection on `vesta/api/1`, kept up for as long as
//! the home is active, and the plain outcomes the app shows.
//!
//! Each attempt tries the cached addresses first. Only when they fail
//! (nobody answers there) and a [`Finder`] is set, the home is looked up by
//! its name on the home network, and the addresses found are tried; the
//! connection that works refreshes the cache. Lookups back off on their own
//! ([`Settings::lookup_retry`]) and never change what the status says: a
//! false answer can only make an attempt fail, as the home's key is checked
//! on every connection.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use iroh::EndpointId;
use iroh::endpoint::{RecvStream, SendStream};
use jiff::Timestamp;
use tokio::io::Join;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use vesta_core::pairing::PhoneRole;

use crate::SecretKey;
use crate::away::RelayList;
use crate::client::{self, ClientOptions, ConnectError, Home, HomeConnection};
use crate::homes::Homes;
use crate::lookup::{self, Finder, LookupSecret};

/// What the app shows about the active home. Typed: nothing to parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    /// No home is active on this phone.
    NoHome,
    /// Reaching the home (just switched to it, or the connection dropped).
    Connecting,
    /// Connected: the app shows the home.
    Connected,
    /// The home does not answer right now. Tried again and again with
    /// backoff; normal while the phone moves between Wi-Fi and mobile data
    /// (and, in v1, whenever the phone is away from home).
    Unreachable {
        /// Attempts that failed in a row.
        attempts: u32,
    },
    /// "This phone was removed from (home name)". Final: no more attempts
    /// until the phone is added again.
    Removed,
    /// A guest's time is over. Final, like [`LinkState::Removed`].
    GuestTimeOver,
    /// This phone's key for the home is gone (a restored or reset phone):
    /// "Add this phone again". Nothing is attempted.
    AddAgain,
}

impl LinkState {
    /// The home will not let this phone in again on its own.
    pub fn is_final(self) -> bool {
        matches!(self, Self::Removed | Self::GuestTimeOver | Self::AddAgain)
    }
}

/// The active home and how it is going.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkStatus {
    /// The active home, if any (look its name up in [`Homes`]).
    pub hub: Option<EndpointId>,
    pub state: LinkState,
    /// Which activation of a home this is about: a home switched away from
    /// never changes the status any more.
    pub(crate) epoch: u64,
}

/// How often to try again while the home does not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    /// Wait after the first failure; doubled after each further one.
    pub first: Duration,
    /// The longest wait.
    pub max: Duration,
    /// A request waiting for the home cuts the wait short, but attempts
    /// never start closer together than this.
    pub min_gap: Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            first: Duration::from_secs(1),
            max: Duration::from_secs(30),
            min_gap: Duration::from_secs(1),
        }
    }
}

impl Retry {
    fn delay(&self, failures: u32) -> Duration {
        let doublings = failures.saturating_sub(1).min(16);
        self.first
            .checked_mul(1 << doublings)
            .unwrap_or(self.max)
            .min(self.max)
    }
}

/// Why a request cannot reach the home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unavailable {
    /// No home is active (or the request belongs to one switched away from).
    NoHome,
    /// The home does not answer right now.
    Unreachable,
    /// Removed, a guest whose time is over, or a lost key.
    NotPaired,
}

/// One proxied connection's way to the home: a QUIC stream pair.
pub(crate) type Tunnel = Join<RecvStream, SendStream>;

/// The phone's clock, for telling a guest's end from a removal.
pub type Now = Arc<dyn Fn() -> Timestamp + Send + Sync>;

pub(crate) struct Upstream {
    epoch: u64,
    status: Arc<watch::Sender<LinkStatus>>,
    conn: Mutex<Option<Arc<HomeConnection>>>,
    nudge: Notify,
    /// What learns from the home for as long as a connection lasts; ended
    /// with this home's activation, so no connection outlives it.
    learners: Mutex<Vec<JoinHandle<()>>>,
}

impl Drop for Upstream {
    fn drop(&mut self) {
        for task in self
            .learners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
        {
            task.abort();
        }
    }
}

pub(crate) struct Settings {
    pub client: ClientOptions,
    /// How long one attempt to reach the home may take.
    pub connect_timeout: Duration,
    pub retry: Retry,
    pub now: Now,
    /// Looks the home up when its cached addresses fail; `None`: never.
    pub finder: Option<Arc<dyn Finder>>,
    /// How long one lookup may take.
    pub lookup_timeout: Duration,
    /// How often lookups are made while they find nothing that answers.
    pub lookup_retry: Retry,
}

/// When the home was last looked up, and how many lookups in a row found
/// nothing that answered.
#[derive(Debug, Default)]
struct Lookups {
    last: Option<Instant>,
    failures: u32,
}

impl Lookups {
    /// Another lookup may start now: the first after the cached addresses
    /// fail, then with backoff (sooner, but never closer than `min_gap`,
    /// while a request is waiting).
    fn due(&self, retry: &Retry, waiting: bool) -> bool {
        let Some(last) = self.last else {
            return true;
        };
        let wait = if waiting {
            retry.min_gap
        } else {
            retry.delay(self.failures).max(retry.min_gap)
        };
        last.elapsed() >= wait
    }

    fn done(&mut self, reached: bool) {
        if reached {
            *self = Self::default();
        } else {
            self.last = Some(Instant::now());
            self.failures = self.failures.saturating_add(1);
        }
    }
}

impl Upstream {
    pub(crate) fn start(
        home: Home,
        key: SecretKey,
        epoch: u64,
        status: Arc<watch::Sender<LinkStatus>>,
        homes: Arc<Homes>,
        settings: Settings,
    ) -> (Arc<Self>, JoinHandle<()>) {
        let upstream = Arc::new(Self {
            epoch,
            status,
            conn: Mutex::new(None),
            nudge: Notify::new(),
            learners: Mutex::new(Vec::new()),
        });
        let task = tokio::spawn(upstream.clone().run(home, key, homes, settings));
        (upstream, task)
    }

    fn conn(&self) -> MutexGuard<'_, Option<Arc<HomeConnection>>> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the status, unless another home became active meanwhile.
    fn set(&self, state: LinkState) {
        self.status.send_if_modified(|status| {
            if status.epoch != self.epoch || status.state == state {
                return false;
            }
            status.state = state;
            true
        });
    }

    async fn run(
        self: Arc<Self>,
        home: Home,
        key: SecretKey,
        homes: Arc<Homes>,
        settings: Settings,
    ) {
        let Settings {
            client,
            connect_timeout,
            retry,
            now,
            finder,
            lookup_timeout,
            lookup_retry,
        } = settings;
        let mut failures: u32 = 0;
        let mut lookups = Lookups::default();
        // A request is waiting for the home (it cut the last wait short).
        let mut waiting = false;
        loop {
            if failures == 0 {
                self.set(LinkState::Connecting);
            }
            let started = Instant::now();
            // Where the home answered most recently (the store is updated
            // after every connection), not where it was when it became
            // active.
            let current = homes
                .get(&home.hub)
                .map(|entry| entry.home)
                .unwrap_or_else(|| home.clone());
            let mut result =
                client::connect_within(&current, key.clone(), &client, connect_timeout).await;
            // Nobody answered where the home used to be: look for it.
            if matches!(result, Err(ConnectError::Unreachable))
                && let (Some(finder), Some(secret)) = (&finder, &current.lookup)
                && lookups.due(&lookup_retry, waiting)
            {
                let found = look_up(finder.as_ref(), secret, lookup_timeout).await;
                if !found.is_empty() {
                    result = connect_found(&current, found, &key, &client, connect_timeout).await;
                }
                // Reached means the home answered, even to refuse.
                lookups.done(!matches!(result, Err(ConnectError::Unreachable)));
            }
            waiting = false;
            match result {
                Ok(conn) => {
                    failures = 0;
                    let conn = Arc::new(conn);
                    // Where the home answered is saved before anyone hears
                    // "connected": the next attempt, and whoever reads the
                    // homes, finds it first, and two connections in a row
                    // can never save their addresses out of order.
                    remember_addrs(&homes, home.hub, conn.remote_addrs()).await;
                    // The connection first, then the status: whoever sees
                    // "connected" finds it.
                    *self.conn() = Some(conn.clone());
                    self.set(LinkState::Connected);
                    // What the home is called now, in the background.
                    tokio::spawn(super::home_name::learn(
                        conn.clone(),
                        homes.clone(),
                        home.hub,
                    ));
                    // Where it can be reached away from home, for as long
                    // as the connection lasts.
                    let learner = tokio::spawn(super::relays::learn(
                        conn.clone(),
                        homes.clone(),
                        home.hub,
                        client::on_loopback(&home.addrs),
                    ));
                    {
                        let mut learners =
                            self.learners.lock().unwrap_or_else(PoisonError::into_inner);
                        learners.retain(|task| !task.is_finished());
                        learners.push(learner);
                    }
                    let (why, away_off) = conn.ended().await;
                    self.conn().take();
                    if away_off {
                        // Switched off: kept even if what the home said
                        // before closing did not arrive.
                        super::relays::keep(&homes, home.hub, RelayList::default()).await;
                    }
                    if why == ConnectError::NotPaired {
                        self.set(refused(&home, &now));
                        return;
                    }
                    // Lost (Wi-Fi to mobile data, the home restarting):
                    // straight back to it, backing off only if that fails.
                }
                Err(ConnectError::NotPaired) => {
                    self.set(refused(&home, &now));
                    return;
                }
                Err(ConnectError::Busy | ConnectError::Unreachable) => {
                    failures = failures.saturating_add(1);
                    self.set(LinkState::Unreachable { attempts: failures });
                    let earliest = started + retry.min_gap;
                    tokio::select! {
                        () = tokio::time::sleep(retry.delay(failures)) => {}
                        () = async {
                            self.nudge.notified().await;
                            tokio::time::sleep_until(earliest).await;
                        } => waiting = true,
                    }
                }
            }
        }
    }

    /// A stream to the home for one proxied connection. Waits up to `wait`
    /// for the home when it is not connected right now, and asks for an
    /// attempt straight away.
    pub(crate) async fn open(&self, wait: Duration) -> Result<Tunnel, Unavailable> {
        let deadline = Instant::now() + wait;
        let mut status = self.status.subscribe();
        let mut tried: Option<Arc<HomeConnection>> = None;
        loop {
            // The status before the connection: the run loop sets them in
            // the other order, so a "connected" seen here has its
            // connection in place, and anything later wakes the wait below.
            let state = {
                let status = status.borrow_and_update();
                if status.epoch != self.epoch {
                    return Err(Unavailable::NoHome);
                }
                status.state
            };
            if state.is_final() {
                return Err(Unavailable::NotPaired);
            }
            let current = self.conn().clone();
            if let Some(conn) = current
                && !tried.as_ref().is_some_and(|t| Arc::ptr_eq(t, &conn))
            {
                match tokio::time::timeout_at(deadline, conn.open_stream()).await {
                    Ok(Ok((send, recv))) => return Ok(tokio::io::join(recv, send)),
                    Ok(Err(ConnectError::NotPaired)) => return Err(Unavailable::NotPaired),
                    // Just lost: the run loop is on it.
                    Ok(Err(_)) => {
                        tried = Some(conn);
                        continue;
                    }
                    Err(_) => return Err(Unavailable::Unreachable),
                }
            }
            self.nudge.notify_one();
            match tokio::time::timeout_at(deadline, status.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err(Unavailable::NoHome),
                Err(_) => return Err(Unavailable::Unreachable),
            }
        }
    }

    /// Hangs up. The run task is aborted by whoever owns it.
    pub(crate) async fn stop(&self) {
        let conn = self.conn().take();
        if let Some(conn) = conn {
            conn.close().await;
        }
    }
}

/// Where the home announced under `secret`'s name answers, as far as one
/// bounded lookup can tell: home-network addresses only. Never trusted:
/// the connection that follows checks the home's key.
async fn look_up(finder: &dyn Finder, secret: &LookupSecret, timeout: Duration) -> Vec<SocketAddr> {
    // The finder may be the app's own: bound it here too, with a little
    // slack so a finder that keeps to `timeout` is never cut off.
    let bound = timeout.saturating_add(Duration::from_secs(1));
    let found = tokio::time::timeout(bound, finder.find(&secret.name(), timeout)).await;
    match found {
        Ok(Ok(found)) => lookup::usable(found),
        Ok(Err(err)) => {
            tracing::debug!("could not look the home up on the home network: {err}");
            Vec::new()
        }
        Err(_) => Vec::new(),
    }
}

/// Tries every address a lookup found, each in its own attempt and all at
/// once. One attempt over all of them would race: whichever endpoint
/// answers first is the one the handshake is made with, so a false answer
/// (another endpoint at one of the addresses) could fail the attempt that
/// the home's own address would have won. Only the home can complete a
/// handshake with its key, so the first attempt that gets anything but
/// "nobody answers" speaks for the home.
async fn connect_found(
    home: &Home,
    found: Vec<SocketAddr>,
    key: &SecretKey,
    client: &ClientOptions,
    timeout: Duration,
) -> Result<HomeConnection, ConnectError> {
    let mut attempts = tokio::task::JoinSet::new();
    for addr in found {
        let home = Home {
            addrs: vec![addr],
            ..home.clone()
        };
        let (key, client) = (key.clone(), client.clone());
        attempts.spawn(async move { client::connect_within(&home, key, &client, timeout).await });
    }
    let mut outcome = Err(ConnectError::Unreachable);
    while let Some(done) = attempts.join_next().await {
        match done {
            Ok(Err(ConnectError::Unreachable)) | Err(_) => {}
            Ok(other) => {
                outcome = other;
                break;
            }
        }
    }
    // The others end on their own (within `timeout`); one that reaches the
    // home as well is hung up on.
    tokio::spawn(async move {
        while let Some(done) = attempts.join_next().await {
            if let Ok(Ok(extra)) = done {
                extra.close().await;
            }
        }
    });
    outcome
}

/// The home refused this phone: a guest whose time is over (by this
/// phone's clock: the home closes both cases the same way), or removed.
fn refused(home: &Home, now: &Now) -> LinkState {
    let over = home.role == PhoneRole::Guest && home.expires_at.is_some_and(|end| end <= now());
    if over {
        LinkState::GuestTimeOver
    } else {
        LinkState::Removed
    }
}

/// Where the home answered, for the next time, first in the cache. Off
/// the async threads, but awaited: a save that is still pending would let
/// the next attempt start from the old addresses. A failure only costs a
/// slower start next time. Nothing is written when nothing changed (the
/// usual case).
async fn remember_addrs(homes: &Arc<Homes>, hub: EndpointId, addrs: Vec<std::net::SocketAddr>) {
    if addrs.is_empty() {
        return;
    }
    let homes = homes.clone();
    let saved = tokio::task::spawn_blocking(move || homes.remember_addrs(&hub, &addrs)).await;
    match saved {
        Ok(Ok(())) => {}
        Ok(Err(err)) => tracing::debug!("could not remember where the home answered: {err}"),
        Err(err) => tracing::debug!("could not remember where the home answered: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_the_longest_wait() {
        let retry = Retry::default();
        let waits: Vec<u64> = (1..=8).map(|n| retry.delay(n).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(retry.delay(u32::MAX), retry.max);
    }

    #[test]
    fn lookups_back_off_unless_a_request_is_waiting() {
        let retry = Retry {
            first: Duration::from_secs(5),
            max: Duration::from_secs(60),
            min_gap: Duration::from_secs(5),
        };
        let mut lookups = Lookups::default();
        assert!(lookups.due(&retry, false), "the first one at once");
        lookups.done(false);
        assert!(!lookups.due(&retry, false));
        assert!(!lookups.due(&retry, true), "never closer than the gap");
        lookups.last = Some(Instant::now() - Duration::from_secs(6));
        assert!(lookups.due(&retry, true));
        assert!(lookups.due(&retry, false), "5 s after the first");
        lookups.done(false);
        lookups.last = Some(Instant::now() - Duration::from_secs(6));
        assert!(!lookups.due(&retry, false), "10 s after the second");
        assert!(lookups.due(&retry, true));
        lookups.done(true);
        assert!(lookups.due(&retry, false), "found: the next one at once");
    }

    #[test]
    fn only_removals_guests_and_lost_keys_are_final() {
        assert!(LinkState::Removed.is_final());
        assert!(LinkState::GuestTimeOver.is_final());
        assert!(LinkState::AddAgain.is_final());
        assert!(!LinkState::Unreachable { attempts: 9 }.is_final());
        assert!(!LinkState::Connecting.is_final());
    }
}
