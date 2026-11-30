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

use iroh::endpoint::{RecvStream, SendStream};
use iroh::{Endpoint, EndpointId, TransportAddr};
use jiff::Timestamp;
use tokio::io::Join;
use tokio::sync::{Notify, watch};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::Instant;
use vesta_core::pairing::PhoneRole;

use crate::SecretKey;
use crate::away::RelayList;
use crate::client::{self, ClientOptions, ConnectError, Home, HomeConnection};
use crate::homes::Homes;
use crate::lookup::{self, Finder, LookupSecret};
use crate::payload::{in_own_prefix, is_home_network};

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
    /// Connected, and the path in use goes through a relay right now:
    /// "the long way" (`away-from-home.md`). False on a direct path, at
    /// home or away.
    pub long_way: bool,
    /// Which activation of a home this is about: a home switched away from
    /// never changes the status any more.
    pub(crate) epoch: u64,
}

/// What kind of network the phone is on, as its system says
/// ([`PhoneProxy::set_network`](super::PhoneProxy::set_network)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetworkKind {
    /// Wi-Fi or Ethernet: there may be a home network.
    Local,
    /// Mobile data: there is no home network to try, and nothing is sent to
    /// a home-network address or asked by multicast DNS.
    Mobile,
    /// The app does not say (a computer): treated as [`NetworkKind::Local`].
    #[default]
    Unknown,
}

impl NetworkKind {
    /// Its word in the measurement log.
    pub(crate) fn word(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Mobile => "mobile",
            Self::Unknown => "unknown",
        }
    }
}

/// The latest word from the system about the network, numbered so that the
/// same kind reported twice still counts as a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct NetworkReport {
    pub kind: NetworkKind,
    pub seq: u64,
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
    learners: Mutex<Vec<AbortHandle>>,
    /// The plan-B endpoint, here so hanging up closes it too.
    plan_b: PlanBSlot,
    /// When what this home says may next be written, across connections.
    next_write: super::relays::NextWrite,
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
        let left = lock(&self.plan_b).stop();
        if let Some(endpoint) = left
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move { endpoint.close().await });
        }
    }
}

/// Where the plan-B endpoint is kept: by the run loop, and by whoever
/// hangs up on the home (the run task is aborted, so it cannot close it).
type PlanBSlot = Arc<Mutex<PlanBEndpoint>>;

#[derive(Default)]
struct PlanBEndpoint {
    current: Option<(Endpoint, RelayList)>,
    /// Hung up: an endpoint made after this is closed straight away.
    stopped: bool,
}

impl PlanBEndpoint {
    /// Hangs up: the endpoint to close, if any.
    fn stop(&mut self) -> Option<Endpoint> {
        self.stopped = true;
        self.current.take().map(|(endpoint, _)| endpoint)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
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
    /// See [`ProxyOptions`](super::ProxyOptions).
    pub head_start: Duration,
    pub relay_patience: Duration,
    pub relay_slow_retry: Duration,
    pub network: watch::Receiver<NetworkReport>,
    /// See [`ProxyOptions::measure`](super::ProxyOptions::measure).
    pub measure: bool,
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

/// After a failed try to make a home-network connection for a phone the
/// long way, how long before the next. Short: it only happens while a path
/// on the home network is in use, and the first try can come before the
/// phone has kept the address the home told it.
const HOME_AGAIN_GAP: Duration = Duration::from_secs(5);

/// How long a connection's learner may take to keep what the home said
/// last, once the connection ended.
const LEARNER_END: Duration = Duration::from_secs(2);

/// Plan B for one home while it is active: the endpoint (made when first
/// needed; closed when the phone is back home, when the home has no relays
/// any more, and between the rare tries once it has found nothing for a
/// long time), and how long it has found nothing that answers.
struct PlanB {
    endpoint: PlanBSlot,
    failing_since: Option<Instant>,
    last: Option<Instant>,
    /// The relay the home was on did not answer: try them all next time.
    all_next: bool,
    patience: Duration,
    slow_retry: Duration,
}

impl PlanB {
    fn new(endpoint: PlanBSlot, patience: Duration, slow_retry: Duration) -> Self {
        Self {
            endpoint,
            failing_since: None,
            last: None,
            all_next: false,
            patience,
            slow_retry,
        }
    }

    /// Plan B may be tried now. A request waiting on screen always may
    /// (attempts are already kept apart by the backoff's shortest gap).
    fn due(&self, waiting: bool) -> bool {
        waiting
            || plan_b_due(
                self.failing_since,
                self.last,
                Instant::now(),
                self.patience,
                self.slow_retry,
            )
    }

    /// Something changed (the phone reached the home, or moved to another
    /// network): what plan B found before says nothing about now.
    fn reset(&mut self) {
        self.failing_since = None;
        self.all_next = false;
    }

    async fn connect(
        &mut self,
        home: &Home,
        key: &SecretKey,
        client: &ClientOptions,
        relays: &RelayList,
        timeout: Duration,
    ) -> Result<HomeConnection, ConnectError> {
        self.last = Some(Instant::now());
        // A new list from the home: a new endpoint for it.
        let stale = lock(&self.endpoint)
            .current
            .as_ref()
            .is_some_and(|(_, list)| list != relays);
        if stale {
            self.close().await;
        }
        let current = lock(&self.endpoint)
            .current
            .as_ref()
            .map(|(endpoint, _)| endpoint.clone());
        let endpoint = match current {
            Some(endpoint) => endpoint,
            None => {
                let endpoint = client::away_endpoint(key.clone(), relays, client)
                    .await
                    .map_err(|_| ConnectError::Unreachable)?;
                let mut slot = lock(&self.endpoint);
                if slot.stopped {
                    // Hung up meanwhile: this task is ending.
                    drop(slot);
                    tokio::spawn(async move { endpoint.close().await });
                    return Err(ConnectError::Unreachable);
                }
                slot.current = Some((endpoint.clone(), relays.clone()));
                endpoint
            }
        };
        // The relay the home was on first; all of them once that one did
        // not answer. (The endpoint also registers with the nearest of the
        // home's relays: only the home's relays ever learn this key.)
        let which: &[iroh::RelayUrl] = match relays.urls().first() {
            Some(first) if !self.all_next => std::slice::from_ref(first),
            _ => relays.urls(),
        };
        let result = client::connect_through(&endpoint, home, which, timeout).await;
        match &result {
            Err(ConnectError::Unreachable) => {
                let since = *self.failing_since.get_or_insert_with(Instant::now);
                self.all_next = true;
                // Tried only now and then from here on: in between, no
                // relay hears from this phone.
                if since.elapsed() >= self.patience {
                    self.close().await;
                }
            }
            _ => {
                self.failing_since = None;
                self.all_next = false;
            }
        }
        result
    }

    /// Back home, or the home switched away from: the relay hears from
    /// this phone no more.
    async fn close(&mut self) {
        let current = lock(&self.endpoint).current.take();
        if let Some((endpoint, _)) = current {
            // In a task of its own: if this home leaves the screen now
            // (this task aborted), the endpoint is still closed, not
            // dropped halfway.
            let _ = tokio::spawn(async move { endpoint.close().await }).await;
        }
    }

    async fn network_change(&self) {
        let current = lock(&self.endpoint)
            .current
            .as_ref()
            .map(|(endpoint, _)| endpoint.clone());
        if let Some(endpoint) = current {
            endpoint.network_change().await;
        }
    }
}

/// Plan B may be tried now: always, until it has found nothing that
/// answers for `patience`; then once every `slow_retry`.
pub(super) fn plan_b_due(
    failing_since: Option<Instant>,
    last: Option<Instant>,
    now: Instant,
    patience: Duration,
    slow_retry: Duration,
) -> bool {
    match (failing_since, last) {
        (Some(since), Some(last)) if now.duration_since(since) >= patience => {
            now.duration_since(last) >= slow_retry
        }
        _ => true,
    }
}

/// The first of two attempts that reaches the home wins; a refusal from
/// the home ("not paired") counts at once; otherwise the better failure.
pub(super) async fn first_ok(
    a: impl Future<Output = Result<HomeConnection, ConnectError>>,
    b: impl Future<Output = Result<HomeConnection, ConnectError>>,
) -> Result<HomeConnection, ConnectError> {
    tokio::pin!(a, b);
    let (mut first, mut second) = (None, None);
    loop {
        tokio::select! {
            result = &mut a, if first.is_none() => {
                if !matches!(result, Err(ConnectError::Unreachable | ConnectError::Busy)) {
                    return result;
                }
                first = Some(result);
            }
            result = &mut b, if second.is_none() => {
                if !matches!(result, Err(ConnectError::Unreachable | ConnectError::Busy)) {
                    return result;
                }
                second = Some(result);
            }
        }
        if let (Some(first), Some(second)) = (&first, &second) {
            // Busy says the home is there: better than nobody.
            return Err(match (first, second) {
                (Err(ConnectError::Busy), _) | (_, Err(ConnectError::Busy)) => ConnectError::Busy,
                _ => ConnectError::Unreachable,
            });
        }
    }
}

/// Resolves once the phone says it is on mobile data (at once if it is
/// now). Holds no borrow of the report while waiting.
async fn on_mobile_data(network: &mut watch::Receiver<NetworkReport>) {
    if network
        .wait_for(|report| report.kind == NetworkKind::Mobile)
        .await
        .is_err()
    {
        // The proxy is gone; it ends this task.
        std::future::pending::<()>().await;
    }
}

/// Resolves once the path in use of a connection the long way is a
/// home-network address: the phone is at home.
async fn home_path_in_use(conn: &HomeConnection) {
    // A home network with global IPv6 addresses: the home's address shares
    // the phone's /64 (iroh may well prefer it over a private IPv4 one).
    let own = conn.own_ips();
    let mut paths = conn.connection().paths_stream();
    let found = paths
        .wait_any(|path| {
            path.is_selected()
                && matches!(path.remote_addr(), TransportAddr::Ip(addr)
                    if is_home_network(addr.ip()) || in_own_prefix(addr.ip(), &own))
        })
        .await
        .is_some();
    if !found {
        // The connection ended: its end is seen elsewhere.
        std::future::pending::<()>().await;
    }
}

/// Keeps "the long way" in the status in step with the path in use, from
/// its first reading on, and only while `conn` is the connection in use: a
/// connection that was replaced or ended never changes what is shown.
async fn follow_long_way(conn: Arc<HomeConnection>, upstream: std::sync::Weak<Upstream>) {
    let mut paths = conn.connection().paths_stream();
    let mut long_way = conn.on_relay_path();
    loop {
        {
            let Some(upstream) = upstream.upgrade() else {
                return;
            };
            let current = upstream.conn();
            if !current.as_ref().is_some_and(|c| Arc::ptr_eq(c, &conn)) {
                return;
            }
            upstream.set_long_way(long_way);
        }
        // Each time the path in use changes between a relay and a direct
        // one (the current paths are checked first).
        if paths
            .wait_any(|path| path.is_selected() && path.is_relay() != long_way)
            .await
            .is_none()
        {
            return;
        }
        long_way = !long_way;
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
            plan_b: PlanBSlot::default(),
            next_write: Arc::new(Mutex::new(Instant::now())),
        });
        let task = tokio::spawn(upstream.clone().run(home, key, homes, settings));
        (upstream, task)
    }

    pub(super) fn conn(&self) -> MutexGuard<'_, Option<Arc<HomeConnection>>> {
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

    /// Marks whether the connection in use goes the long way (through a
    /// relay right now).
    fn set_long_way(&self, long_way: bool) {
        self.status.send_if_modified(|status| {
            if status.epoch != self.epoch || status.long_way == long_way {
                return false;
            }
            status.long_way = long_way;
            true
        });
    }

    /// Keeps a task that learns from the home for as long as this home is
    /// active.
    fn keep_learner(&self, task: AbortHandle) {
        let mut learners = self.learners.lock().unwrap_or_else(PoisonError::into_inner);
        learners.retain(|task| !task.is_finished());
        learners.push(task);
    }

    /// Takes `conn` into use: where the home answered is saved first, then
    /// the connection, then the status, and what is learnt from the home
    /// runs in the background. Returns the task that keeps what the home
    /// says about where it can be reached, which ends with the connection.
    async fn take(
        self: &Arc<Self>,
        conn: Arc<HomeConnection>,
        home: &Home,
        homes: &Arc<Homes>,
        measure: bool,
    ) -> JoinHandle<()> {
        // Where the home answered is saved before anyone hears "connected":
        // the next attempt, and whoever reads the homes, finds it first,
        // and two connections in a row can never save their addresses out
        // of order. Not for plan B: its paths go to the home's endpoint for
        // away, and an at-home attempt over that address and the home
        // endpoint's together would be answered by both (one key, two
        // endpoints) and could fail. The home tells its own addresses
        // instead (`relays::learn`).
        if !conn.through_relay() {
            remember_addrs(homes, home.hub, conn.remote_addrs()).await;
        }
        // The connection first, then the status, in one change and under
        // the connection's lock: whoever sees "connected" finds it, and a
        // follower of the connection before can no longer change it.
        {
            let mut current = self.conn();
            *current = Some(conn.clone());
            let long_way = conn.on_relay_path();
            self.status.send_if_modified(|status| {
                if status.epoch != self.epoch
                    || (status.state == LinkState::Connected && status.long_way == long_way)
                {
                    return false;
                }
                status.state = LinkState::Connected;
                status.long_way = long_way;
                true
            });
        }
        // What the home is called now, in the background.
        tokio::spawn(super::home_name::learn(
            conn.clone(),
            homes.clone(),
            home.hub,
        ));
        // Where it can be reached, for as long as the connection lasts.
        let relays = tokio::spawn(super::relays::learn(
            conn.clone(),
            homes.clone(),
            home.hub,
            client::on_loopback(&home.addrs),
            self.next_write.clone(),
        ));
        self.keep_learner(relays.abort_handle());
        // The owner's real test: a line about the path in use every 10 s.
        if measure {
            let through = if conn.through_relay() {
                "plan-b"
            } else {
                "home-network"
            };
            // The network report only for plan B: the endpoint at home has
            // no relay, so it has none worth reading.
            let report = conn.through_relay().then(|| conn.endpoint().clone());
            let endpoint = conn.endpoint().clone();
            let own: crate::measure::OwnAddrs =
                Arc::new(move || endpoint.addr().ip_addrs().map(|addr| addr.ip()).collect());
            let follow = tokio::spawn(crate::measure::follow(
                "phone",
                through,
                report,
                own,
                conn.connection().clone(),
            ));
            self.keep_learner(follow.abort_handle());
        }
        // Whether it goes the long way, as its paths change.
        if conn.through_relay() {
            let follow = tokio::spawn(follow_long_way(conn, Arc::downgrade(self)));
            self.keep_learner(follow.abort_handle());
        }
        relays
    }

    /// Lets go of the connection in use; nothing shown goes the long way.
    fn drop_conn(&self) {
        let mut current = self.conn();
        current.take();
        self.set_long_way(false);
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
            head_start,
            relay_patience,
            relay_slow_retry,
            mut network,
            measure,
        } = settings;
        let mut failures: u32 = 0;
        let mut lookups = Lookups::default();
        let mut plan_b = PlanB::new(self.plan_b.clone(), relay_patience, relay_slow_retry);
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
            let kind = network.borrow_and_update().kind;
            let local = kind != NetworkKind::Mobile;
            // The owner's real test: when each attempt starts and ends.
            let said = |way: &'static str, what: &'static str, why: &'static str| {
                if measure {
                    crate::measure::log_attempt(way, what, why, kind.word(), started.elapsed());
                }
            };
            let relays = current.relays.clone().unwrap_or_default();
            if relays.is_empty() {
                // Switched off (or never told): no relay hears from this
                // phone for this home.
                plan_b.close().await;
            }
            // The cached addresses failed: plan B need not wait out the
            // rest of its head start.
            let home_failed = Notify::new();

            // The home network first: never on mobile data, where a packet to
            // a home-network address would only mark the phone.
            let at_home = async {
                if !local {
                    return Err(ConnectError::Unreachable);
                }
                said("home-network", "started", "-");
                let mut result =
                    client::connect_within(&current, key.clone(), &client, connect_timeout).await;
                if result.is_err() {
                    said("home-network", "failed", "-");
                    home_failed.notify_one();
                }
                // Nobody answered where the home used to be: look for it,
                // alongside plan B rather than after it.
                if matches!(result, Err(ConnectError::Unreachable))
                    && let (Some(finder), Some(secret)) = (&finder, &current.lookup)
                    && lookups.due(&lookup_retry, waiting)
                {
                    said("home-network", "looking-up", "-");
                    let found = look_up(finder.as_ref(), secret, lookup_timeout).await;
                    if !found.is_empty() {
                        result =
                            connect_found(&current, found, &key, &client, connect_timeout).await;
                    }
                    // Reached means the home answered, even to refuse.
                    lookups.done(!matches!(result, Err(ConnectError::Unreachable)));
                }
                result
            };
            // Plan B: the home's relays, after a head start on Wi-Fi or
            // Ethernet, at once on mobile data.
            let away = async {
                if relays.is_empty() || !plan_b.due(waiting) {
                    return Err(ConnectError::Unreachable);
                }
                let why = if local {
                    tokio::select! {
                        () = tokio::time::sleep(head_start) => "head-start-over",
                        () = home_failed.notified() => "home-network-failed",
                    }
                } else {
                    "mobile-data"
                };
                said("plan-b", "started", why);
                let result = plan_b
                    .connect(&current, &key, &client, &relays, connect_timeout)
                    .await;
                if result.is_err() {
                    said("plan-b", "failed", "-");
                }
                result
            };
            let attempt = first_ok(at_home, away);
            let result = if local {
                tokio::select! {
                    result = attempt => result,
                    // On mobile data now: nothing more goes to the home
                    // network or asks for its name; plan B at once.
                    () = on_mobile_data(&mut network) => {
                        said("-", "interrupted", "mobile-data");
                        plan_b.reset();
                        continue;
                    }
                }
            } else {
                attempt.await
            };
            waiting = false;
            match &result {
                Ok(conn) if conn.through_relay() => said("plan-b", "connected", "-"),
                Ok(_) => said("home-network", "connected", "-"),
                Err(_) => said("-", "none", "-"),
            }
            match result {
                Ok(conn) => {
                    failures = 0;
                    plan_b.reset();
                    if !conn.through_relay() {
                        // At home: no relay hears from this phone.
                        plan_b.close().await;
                    }
                    let mut conn = Arc::new(conn);
                    let mut learner = self.take(conn.clone(), &home, &homes, measure).await;
                    // Until the connection ends, the phone leaves the home's
                    // kind of network, or a phone the long way finds itself
                    // at home.
                    let mut home_again_after = Instant::now();
                    let why = loop {
                        // Coming home only means anything where there
                        // can be a home network.
                        let local = network.borrow().kind != NetworkKind::Mobile;
                        let watch_home =
                            conn.through_relay() && local && Instant::now() >= home_again_after;
                        tokio::select! {
                            ended = conn.ended() => break ended,
                            // The gap after a failed try is over: watch again.
                            () = tokio::time::sleep_until(home_again_after),
                                if conn.through_relay() && local && !watch_home => {}
                            changed = network.changed() => {
                                if changed.is_err() {
                                    // The proxy is gone; it ends this task.
                                    std::future::pending::<()>().await;
                                }
                                plan_b.reset();
                                let mobile = network.borrow().kind == NetworkKind::Mobile;
                                if !conn.through_relay() && mobile {
                                    // The home network is gone: a fresh
                                    // attempt now, not after a time-out.
                                    let gone = conn.clone();
                                    let _ = tokio::spawn(async move { gone.close().await }).await;
                                    break (ConnectError::Unreachable, false);
                                }
                                // iroh looks at its paths again, and moves
                                // the connection if this one is gone.
                                conn.network_change().await;
                            }
                            () = home_path_in_use(&conn), if watch_home => {
                                let current = homes
                                    .get(&home.hub)
                                    .map(|entry| entry.home)
                                    .unwrap_or_else(|| home.clone());
                                let attempt = client::connect_within(
                                    &current,
                                    key.clone(),
                                    &client,
                                    connect_timeout,
                                );
                                tokio::select! {
                                    got = attempt => match got {
                                        Ok(at_home) => {
                                            // Back home: the home-network
                                            // connection takes over, and the
                                            // relay hears from this phone no
                                            // more.
                                            let old =
                                                std::mem::replace(&mut conn, Arc::new(at_home));
                                            learner = self.take(conn.clone(), &home, &homes, measure).await;
                                            let _ = tokio::spawn(async move { old.close().await })
                                                .await;
                                            plan_b.close().await;
                                        }
                                        // Not reachable at home after all:
                                        // look again in a while.
                                        Err(_) => {
                                            home_again_after = Instant::now() + HOME_AGAIN_GAP;
                                        }
                                    },
                                    // On mobile data now: nothing more to
                                    // the home network.
                                    () = on_mobile_data(&mut network) => {
                                        plan_b.reset();
                                        conn.network_change().await;
                                    }
                                    ended = conn.ended() => break ended,
                                }
                            }
                        }
                    };
                    self.drop_conn();
                    // What the home said last is kept before anything
                    // reads it again (and before "switched off" below).
                    let _ = tokio::time::timeout(LEARNER_END, &mut learner).await;
                    let (why, away_off) = why;
                    if away_off {
                        // Switched off: kept even if what the home said
                        // before closing did not arrive.
                        super::relays::keep(&homes, home.hub, RelayList::default()).await;
                    }
                    if why == ConnectError::NotPaired {
                        plan_b.close().await;
                        self.set(refused(&home, &now));
                        return;
                    }
                    // Lost (Wi-Fi to mobile data, the home restarting):
                    // straight back to it, backing off only if that fails.
                }
                Err(ConnectError::NotPaired) => {
                    plan_b.close().await;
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
                        // A new network: try again now, though never
                        // closer than the shortest gap.
                        changed = network.changed() => {
                            if changed.is_err() {
                                std::future::pending::<()>().await;
                            }
                            plan_b.reset();
                            plan_b.network_change().await;
                            tokio::time::sleep_until(earliest).await;
                        }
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
        let plan_b = lock(&self.plan_b).stop();
        if let Some(endpoint) = plan_b {
            endpoint.close().await;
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
