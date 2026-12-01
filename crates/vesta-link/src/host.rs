//! The home's side of the link: one iroh endpoint made from the home's
//! identity, the pairing window, the list of phones, and the connections
//! of paired phones. Implements [`vesta_core::PhoneLink`] for the Hub's API.
//!
//! v1 (`pairing.md`, "Endpoint configuration"): relays disabled, no address
//! lookup services, so nothing is published and nothing leaves the home
//! network. With an [`Announcer`] the home is also announced on the home
//! network under a name derived from its lookup secret (`lookup`), so its
//! phones find it when its address changes.
//!
//! The handshake of every incoming connection is completed before a single
//! byte of a request is read, so QUIC early data is never acted on (see
//! `serve` below and the tests).
//!
//! Before any handshake, the gate in `accept_loop` decides who may have
//! one (`away-from-home.md`, "The gate before the handshake"). A sender
//! through a relay that is not one of the home's current phones is ignored
//! without a word. The home network has a pool of handshakes of its own
//! that senders elsewhere can never use. A real home has no relay yet, so
//! today the gate only ever sees senders on IP; its relayed side is tried
//! with iroh's relay for tests (`gate_tests`).

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use iroh::endpoint::{
    AfterHandshakeOutcome, Builder, Connection, EndpointHooks, Incoming, IncomingAddr,
    QuicTransportConfig, RecvStream, SendStream, VarInt, presets,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, TransportAddr, Watcher};
use jiff::Timestamp;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use vesta_core::pairing::{
    AwayState, LentRadio, LinkError, LinkEvent, PairingGrant, PairingTicket, Phone, PhoneLink,
    PhoneRole, PhoneStream,
};

use crate::away::RelayList;
use crate::lookup::{Announcement, Announcer, LookupSecret};
use crate::payload::{
    DEFAULT_PAIRING_DOMAIN, MAX_ADDR_HINTS, PairingPayload, in_own_prefix, is_home_hint,
    is_home_network, is_iroh_mapped,
};
use crate::seal::KeySealer;
use crate::store::{
    AddInvitedError, Inviter, LINK_FILE, PhoneStore, RenameError, StoreError, load_link_port,
    load_or_create_identity, load_or_create_lookup_secret, load_or_create_sealed_identity,
    save_link_port,
};
use crate::window::{Moment, OpenError, OsSecrets, Pairing, Presented, WindowView};
use crate::wire::{
    ALPN_API, ALPN_PAIR, ALPN_RADIO, LinkInfo, MAX_REQUEST_BYTES, PairRequest, PairResponse, close,
};
pub use invites::{
    CancelReason, Invitation, InvitationEvent, InvitationState, Invite, InviteError, LetInOutcome,
    MadeInvitation,
};

/// A whole "Add a phone" exchange must finish within this time.
const PAIR_TIMEOUT: Duration = Duration::from_secs(10);
/// After answering, how long the home waits for the phone to hang up.
const PAIR_LINGER: Duration = Duration::from_secs(5);
/// A handshake that has not finished by then is dropped.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Handshakes and pairing exchanges in progress at once from the home
/// network; more are refused before any cryptography is done for them.
const MAX_PENDING: usize = 64;
/// ...and how many of those one source address (one IPv4 address, one
/// IPv6 /64) may hold, so one device cannot use them all up. The same
/// share applies to senders off the home network, in their own pool.
const MAX_PENDING_PER_SOURCE: usize = 8;
/// Handshakes in progress at once from addresses off the home network (a
/// port the router or the carrier maps, IPv6 without a firewall): a pool
/// of their own, so they can never take the room the home network's
/// connections need.
const MAX_PENDING_INTERNET: usize = 16;
/// Handshakes in progress at once through a relay, from the home's own
/// phones (every other sender is ignored before this): a pool of its own.
const MAX_PENDING_RELAYED: usize = 16;
/// ...and how many of those one phone's key may hold.
const MAX_PENDING_PER_KEY: usize = 4;
/// Open connections per phone.
const MAX_CONNS_PER_PHONE: usize = 4;
/// Streams a phone may have open at once on one connection: one per
/// HTTP connection its app's proxy forwards (a WebView keeps about six,
/// plus the WebSocket). More wait on the phone's side until one ends.
const MAX_STREAMS_PER_CONN: u32 = 16;
/// API streams waiting for the Hub to serve them.
const STREAM_BACKLOG: usize = 64;
/// Lent radios waiting for the Hub (one flow at a time takes one).
const RADIO_BACKLOG: usize = 4;
/// How often the window and guests' end times are checked without anyone
/// asking.
const TICK: Duration = Duration::from_millis(500);
/// Invitation events kept while nobody listens.
const MAX_WAITING_EVENTS: usize = 32;
/// Events buffered for each of the Hub's receivers.
const LINK_EVENTS_BUFFERED: usize = 1024;

/// Time. Injected so tests can move it.
pub trait Clock: Send + Sync + 'static {
    /// Wall-clock time. May be set back or jump.
    fn now(&self) -> Timestamp;

    /// Time since some fixed start that only ever moves forward. The
    /// pairing window uses it next to [`Clock::now`], so setting the wall
    /// clock back cannot keep a code or the window alive.
    fn monotonic(&self) -> Duration {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed()
    }
}

/// The system's clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// Whether a guest's phone may use the home from off the home network.
/// The owner decided (`away-from-home.md`, decision 3, 2026-11-30): guests
/// may, so [`GuestReach::Anywhere`] is the default. The other answer costs
/// nothing to keep and stays, unsurfaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GuestReach {
    /// A guest's phone gets in only while one path of its connection is on
    /// the home network, and is cut off once none is. Through a relay it is
    /// ignored before the handshake, like a stranger.
    AtHome,
    /// A guest's phone gets in from wherever it connects, like a member's,
    /// until its end time (which the gate checks for every relayed sender).
    #[default]
    Anywhere,
}

/// How to start the home's side of the link.
#[derive(Clone)]
pub struct LinkOptions {
    /// Where `identity.key` and `clients.json` live.
    pub data_dir: PathBuf,
    /// What phones that join are told the home is called ("(home name) is
    /// ready"), until [`LinkHost::set_home_name`] says otherwise.
    pub home_name: String,
    /// Host of the link in the QR code; see [`DEFAULT_PAIRING_DOMAIN`].
    pub pairing_domain: String,
    /// Where to listen. `None`: every interface, on the port the link used
    /// last time (remembered in `link.json` in `data_dir`, so phones find
    /// the home where they left it after a restart), or any free port the
    /// first time and when that one is taken. When set, it wins and
    /// nothing is remembered.
    pub bind: Option<SocketAddr>,
    pub clock: Arc<dyn Clock>,
    /// How long a phone has to send its pairing request once connected.
    pub pair_timeout: Duration,
    /// Announces the home on the home network while the link runs, so its
    /// phones find it when its address or port changes (`lookup::Mdns` for
    /// a real home). `None`: not announced, and phones only know the
    /// addresses they cached. Either way every phone added gets the lookup
    /// secret, so it can find the home once it is announced.
    pub announcer: Option<Arc<dyn Announcer>>,
    /// Whether guests' phones may use the home from off the home network.
    /// Default: [`GuestReach::Anywhere`].
    pub guests: GuestReach,
    /// The home's relays, for use away from home (`away-from-home.md`):
    /// the home then also runs a second endpoint, with these relays and
    /// for use only (never pairing), next to the one it has on the home
    /// network, which stays as it is. `None` or empty: no relay at all,
    /// nothing leaves the home network. Default: `None`; the apps decide
    /// (on by default for a household, off in tests and development).
    /// Changed while the link runs with [`LinkHost::set_away`].
    pub away: Option<RelayList>,
    /// The household switched use away from home off (`away-from-home.md`,
    /// section 2): `away` is kept as what this home offers, and nothing
    /// starts until it is switched on again ([`PhoneLink::switch_away`]).
    pub away_switched_off: bool,
    /// The measurement log of the owner's real test ([`crate::measure`]):
    /// every 10 s, the path in use of each phone's connection and the
    /// network report of the endpoint for away. Off unless asked, never in
    /// a release build ([`crate::measure::wanted`]).
    pub measure: bool,
    /// Seals the home's key at rest with a key the OS keystore holds
    /// (`identity.sealed`, [`crate::store::load_or_create_sealed_identity`]):
    /// the Android wall tablet's Keystore. A plain `identity.key` left by an
    /// earlier version is moved into it, keeping the home's identity.
    /// `None`: the key stays a `0600` file, `identity.key` (a headless hub
    /// on Linux, macOS in development).
    pub sealer: Option<Arc<dyn KeySealer>>,
    /// Tests only: the relay map the away endpoint uses instead of the
    /// one made from `away` (iroh's relay for tests, on loopback, with its
    /// own port for address discovery), trusted without checking its
    /// self-signed certificate. Never n0's.
    #[cfg(test)]
    pub(crate) relays: Option<iroh::RelayMap>,
    /// Tests only: the DNS resolver of the away endpoint.
    #[cfg(test)]
    pub(crate) dns: Option<iroh::dns::DnsResolver>,
}

impl LinkOptions {
    pub fn new(data_dir: impl Into<PathBuf>, home_name: impl Into<String>) -> Self {
        Self {
            data_dir: data_dir.into(),
            home_name: home_name.into(),
            pairing_domain: DEFAULT_PAIRING_DOMAIN.to_owned(),
            bind: None,
            clock: Arc::new(SystemClock),
            pair_timeout: PAIR_TIMEOUT,
            announcer: None,
            guests: GuestReach::Anywhere,
            away: None,
            away_switched_off: false,
            measure: false,
            sealer: None,
            #[cfg(test)]
            relays: None,
            #[cfg(test)]
            dns: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LinkHostError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("could not start listening for phones: {0}")]
    Bind(String),
    #[error("could not start listening for phones away from home: {0}")]
    Away(String),
    #[error("the link has been shut down")]
    ShutDown,
}

/// One stream opened by a paired phone on `vesta/api/1`: plain bytes in
/// both directions (the Hub serves HTTP on it). It reaches the Hub inside a
/// [`PhoneStream`] that names the phone by its opaque id; look its role up
/// on every request with [`LinkHost::phone`].
struct ApiStream {
    recv: RecvStream,
    send: SendStream,
}

impl AsyncRead for ApiStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        AsyncRead::poll_read(Pin::new(&mut self.recv), cx, buf)
    }
}

impl AsyncWrite for ApiStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        AsyncWrite::poll_write(Pin::new(&mut self.send), cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        AsyncWrite::poll_flush(Pin::new(&mut self.send), cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        AsyncWrite::poll_shutdown(Pin::new(&mut self.send), cx)
    }
}

struct State {
    store: PhoneStore,
    pairing: Pairing<EndpointId>,
    /// Open `vesta/api/1` connections per phone key.
    conns: HashMap<EndpointId, Vec<(usize, Connection)>>,
    /// The `vesta/radio/1` connection of each phone lending its radio: one
    /// per phone (a new one replaces it), closed with the others.
    lending: HashMap<EndpointId, (usize, Connection)>,
    /// Guests whose end was already announced.
    ended: HashSet<EndpointId>,
    /// Keys removed in this run. The gate checks this first, so a removal
    /// holds even while the list of phones cannot be saved.
    denied: HashSet<EndpointId>,
    /// The last periodic save failed (logged once, not twice a second).
    flush_failed: bool,
    /// The open invitations (`invitations.json`).
    invites: invites::Book,
}

/// Everything the accept loop, the hook and the API share. Holds no
/// endpoint: hooks live inside the endpoint and must not keep it alive.
struct Shared {
    state: Mutex<State>,
    events: broadcast::Sender<LinkEvent>,
    clock: Arc<dyn Clock>,
    home_name: Mutex<String>,
    pair_timeout: Duration,
    streams: mpsc::Sender<PhoneStream>,
    /// Radios admin phones lend, for the Hub to bind to their flows.
    radios: mpsc::Sender<LentRadio>,
    /// Given to every phone that joins; never logged.
    lookup: LookupSecret,
    guests: GuestReach,
    /// The gate's copy of the keys that may come through a relay as far as
    /// a handshake, with a guest's end time: the home's current phones, not
    /// removed, not ended, and no guests while they are for use at home
    /// only. Read for every relayed sender without taking the home's lock;
    /// written by [`Shared::refresh_gate`].
    relayed: RwLock<HashMap<EndpointId, Option<Timestamp>>>,
    /// The home's own IP addresses, kept up to date while the link runs
    /// (`follow_own_addrs`): what tells a guest's path at home from one
    /// elsewhere.
    own: Arc<RwLock<Vec<IpAddr>>>,
    /// The relays phones are told, the one the home is on first (empty
    /// while the home cannot be reached away from home), numbered so a
    /// phone keeps the latest.
    relays: RwLock<Told>,
    /// The home's public key: never a key that may answer an invitation.
    home_key: EndpointId,
    /// What happened to invitations, for the Hub.
    invite_events: broadcast::Sender<InvitationEvent>,
    /// Events raised while nobody listened (at start, before the Hub
    /// subscribed), given to the first who does.
    invite_waiting: Mutex<Vec<InvitationEvent>>,
    /// The same for the Hub's channel (`LinkEvent::Invitation`).
    link_waiting: Mutex<Vec<LinkEvent>>,
    /// Counts up whenever an invitation changes: doors and held status
    /// requests look again.
    invite_changes: watch::Sender<u64>,
    /// See [`LinkOptions::measure`].
    measure: bool,
}

/// What phones are told about where the home can be reached, numbered.
#[derive(Default)]
struct Told {
    seq: u64,
    relays: RelayList,
    /// The home endpoint's addresses on the home network (what a code
    /// carries), so a phone the long way comes home to it.
    addrs: Vec<SocketAddr>,
}

impl Told {
    fn info(&self) -> LinkInfo {
        LinkInfo {
            seq: self.seq,
            relays: self.relays.to_strings(),
            addrs: self.addrs.iter().map(ToString::to_string).collect(),
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn emit(&self, event: LinkEvent) {
        // Nobody listening is fine.
        let _ = self.events.send(event);
    }

    /// Tells the Hub what happened to invitations (kept for it while
    /// nobody listens yet), and every door and held request to look again.
    fn tell(&self, events: impl IntoIterator<Item = InvitationEvent>) {
        for event in events {
            self.tell_hub(LinkEvent::Invitation(event.notice()));
            if self.invite_events.receiver_count() == 0 {
                let mut waiting = self
                    .invite_waiting
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if waiting.len() < MAX_WAITING_EVENTS {
                    waiting.push(event);
                }
            } else {
                let _ = self.invite_events.send(event);
            }
        }
        self.invite_changes
            .send_modify(|changes| *changes = changes.wrapping_add(1));
    }

    /// Tells the Hub `event` (kept for its first receiver while nobody
    /// listens yet).
    fn tell_hub(&self, event: LinkEvent) {
        if self.events.receiver_count() == 0 {
            let mut waiting = self
                .link_waiting
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if waiting.len() < MAX_WAITING_EVENTS {
                waiting.push(event);
            }
        } else {
            let _ = self.events.send(event);
        }
    }

    /// What the home is called now.
    fn home_name(&self) -> String {
        self.home_name
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether a sender through a relay may get as far as a handshake.
    fn may_come_through_relay(&self, key: &EndpointId) -> bool {
        let until = self
            .relayed
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .copied();
        relayable(until, self.clock.now())
    }

    /// What phones are told now.
    fn relays_info(&self) -> LinkInfo {
        self.relays
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .info()
    }

    /// Makes `relays` what phones are told from now on. `None` when that
    /// is already what they are told; otherwise what to send them.
    fn publish(&self, relays: RelayList) -> Option<LinkInfo> {
        let mut told = self.relays.write().unwrap_or_else(PoisonError::into_inner);
        if told.relays == relays {
            return None;
        }
        told.seq = told.seq.wrapping_add(1);
        told.relays = relays;
        Some(told.info())
    }

    /// Makes `addrs` the home-network addresses phones are told; like
    /// [`Shared::publish`].
    fn publish_addrs(&self, addrs: Vec<SocketAddr>) -> Option<LinkInfo> {
        let mut told = self.relays.write().unwrap_or_else(PoisonError::into_inner);
        if told.addrs == addrs {
            return None;
        }
        told.seq = told.seq.wrapping_add(1);
        told.addrs = addrs;
        Some(told.info())
    }

    /// Every phone connection open now, wherever it came from.
    fn connections(&self) -> Vec<Connection> {
        self.lock()
            .conns
            .values()
            .flat_map(|list| list.iter().map(|(_, conn)| conn.clone()))
            .collect()
    }

    /// Whether `phone` is a guest while guests are for use at home only.
    fn guests_at_home_only(&self, phone: &Phone) -> bool {
        phone.role == PhoneRole::Guest && self.guests == GuestReach::AtHome
    }

    /// The home's own IP addresses right now.
    fn own_ips(&self) -> Vec<IpAddr> {
        self.own
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Brings the gate's copy up to date with the list of phones. Called
    /// as soon as a phone is added or removed, and on every tick, so no
    /// change to the list leaves it stale for long. A stale entry never
    /// lets anyone in: it only buys a handshake the hook then refuses.
    fn refresh_gate(&self, state: &mut State, now: Timestamp) {
        let keys: HashMap<EndpointId, Option<Timestamp>> = state
            .store
            .current(now)
            .into_iter()
            .filter(|(key, role, _)| {
                !state.denied.contains(key)
                    && !state.ended.contains(key)
                    && (self.guests == GuestReach::Anywhere || *role != PhoneRole::Guest)
            })
            .map(|(key, _, until)| (key, until))
            .collect();
        *self.relayed.write().unwrap_or_else(PoisonError::into_inner) = keys;
    }

    /// Rotates or closes the window as time passes.
    fn advance(&self, state: &mut State, now: Timestamp) {
        let now = Moment {
            wall: now,
            mono: self.clock.monotonic(),
        };
        if state.pairing.advance(now, &mut OsSecrets) {
            self.emit(LinkEvent::WindowClosed);
        }
    }

    /// The decision for one `PairRequest` from the authenticated key
    /// `remote`.
    fn pair(&self, remote: EndpointId, request: &PairRequest) -> PairResponse {
        let now = self.clock.now();
        let mut guard = self.lock();
        let state = &mut *guard;
        self.advance(state, now);
        // A phone of this home never loses rights by scanning a code meant
        // for someone with fewer (an admin scanning a guest's code): the
        // code is left unused for whoever it was meant for.
        let before = state.store.by_key(&remote, now);
        if let (Some(before), Some(grant)) = (&before, state.pairing.grant())
            && rank(grant.role) < rank(before.role)
        {
            return PairResponse::Refused;
        }
        match state
            .pairing
            .present(&request.secret, remote, &mut OsSecrets)
        {
            Presented::Accepted(grant) => {
                match state.store.add(remote, &request.suggested_name, grant, now) {
                    Ok(phone) => {
                        state.ended.remove(&remote);
                        state.denied.remove(&remote);
                        self.refresh_gate(state, now);
                        // Its role or end time changed: connections made
                        // under the old ones end here.
                        if before.is_some_and(|b| {
                            b.role != phone.role || b.expires_at != phone.expires_at
                        }) {
                            Shared::hang_up(state, &remote);
                        }
                        let response = self.paired(state, &phone);
                        self.emit(LinkEvent::PhoneAdded(phone));
                        response
                    }
                    Err(err) => {
                        tracing::warn!("could not save the list of phones: {err}");
                        PairResponse::Refused
                    }
                }
            }
            Presented::AlreadyUsed { first } => {
                let first_phone = state.store.by_key(&first, now).map(|mut phone| {
                    phone.connected = state.conns.contains_key(&first);
                    phone
                });
                if first == remote {
                    // The same phone asking again (it lost our answer).
                    if let Some(phone) = first_phone {
                        return self.paired(state, &phone);
                    }
                    return PairResponse::Refused;
                }
                self.emit(LinkEvent::CodeReused { first: first_phone });
                PairResponse::AlreadyUsed
            }
            // No counter of any kind: a wrong code changes nothing.
            Presented::Wrong | Presented::Closed => PairResponse::Refused,
        }
    }

    fn paired(&self, state: &State, phone: &Phone) -> PairResponse {
        PairResponse::Paired {
            home_id: state.store.home_id().to_owned(),
            home_name: self
                .home_name
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            role: phone.role,
            expires_at: phone.expires_at,
            lookup: self.lookup.clone(),
            relays: Some(self.relays_info().relays),
        }
    }

    /// The phone behind `key`, if it may use the home right now.
    fn admitted(state: &mut State, key: &EndpointId, now: Timestamp) -> Option<Phone> {
        if state.denied.contains(key) {
            return None;
        }
        state.store.by_key(key, now)
    }

    /// Closes every connection of `key` and forgets them.
    fn hang_up(state: &mut State, key: &EndpointId) {
        for (_, conn) in state.conns.remove(key).unwrap_or_default() {
            conn.close(VarInt::from_u32(close::REMOVED), b"");
        }
        if let Some((_, conn)) = state.lending.remove(key) {
            conn.close(VarInt::from_u32(close::REMOVED), b"");
        }
    }
}

/// Decides right after the TLS handshake, when the remote key and the
/// protocol are known and before any stream exists. One for each endpoint:
/// `home_endpoint` says which.
#[derive(Clone)]
struct Gate {
    shared: Arc<Shared>,
    /// The home's endpoint on the home network: every phone on it must be
    /// on the home network ([`at_home`]). The phones of the other one, the
    /// endpoint for away, are "from away" whatever their path.
    home_endpoint: bool,
}

impl std::fmt::Debug for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Gate")
    }
}

impl EndpointHooks for Gate {
    async fn after_handshake<'a>(&'a self, conn: &'a Connection) -> AfterHandshakeOutcome {
        let shared = &self.shared;
        let remote = conn.remote_id();
        let now = shared.clock.now();
        let mut state = shared.lock();

        // No shared limit of any kind here: whatever one stranger does
        // must not keep a real phone out (`pairing.md`, "cannot block
        // pairing"). What strangers can cost is bounded before the
        // handshake, per source address (`accept_loop`).
        if conn.alpn() == ALPN_PAIR {
            shared.advance(&mut state, now);
            match may_pair(from_home_network(conn), state.pairing.is_open()) {
                Ok(()) => AfterHandshakeOutcome::Accept,
                Err(refusal) => reject(refusal.code()),
            }
        } else if conn.alpn() == ALPN_API
            && let Some(phone) = Shared::admitted(&mut state, &remote, now)
        {
            // On the home's endpoint, the home network only: a phone that
            // reaches it from the internet (a global IPv6 address the router
            // lets in) would otherwise count as at home, and skip the rules
            // for sensitive commands from away. Away from home is the other
            // endpoint's, where the phone is "from away" whatever its path.
            let here = at_home(
                conn.paths().iter().map(|path| path.remote_addr().clone()),
                &shared.own_ips(),
            );
            if !may_use(self.home_endpoint, shared.guests_at_home_only(&phone), here) {
                return reject(close::HOME_ONLY);
            }
            AfterHandshakeOutcome::Accept
        } else if conn.alpn() == ALPN_RADIO
            && let Some(phone) = Shared::admitted(&mut state, &remote, now)
        {
            match may_lend(self.home_endpoint, phone.role, from_home_network(conn)) {
                Ok(()) => AfterHandshakeOutcome::Accept,
                Err(code) => reject(code),
            }
        } else {
            reject(close::NOT_PAIRED)
        }
    }
}

/// Whether a phone may lend its radio (`vesta/radio/1`): only on the
/// home's endpoint, only on a direct path on the home network (the Wi-Fi
/// password crosses it, so never a relay, even encrypted), and only an
/// admin's phone. Where it comes from is checked first, as for pairing.
fn may_lend(home_endpoint: bool, role: PhoneRole, from_home_network: bool) -> Result<(), u32> {
    if !(home_endpoint && from_home_network) {
        return Err(close::HOME_ONLY);
    }
    if role != PhoneRole::Admin {
        return Err(close::NOT_ADMIN);
    }
    Ok(())
}

/// Admin over member over guest.
fn rank(role: PhoneRole) -> u8 {
    match role {
        PhoneRole::Admin => 2,
        PhoneRole::Member => 1,
        PhoneRole::Guest => 0,
    }
}

fn reject(code: u32) -> AfterHandshakeOutcome {
    AfterHandshakeOutcome::Reject {
        error_code: VarInt::from_u32(code),
        reason: Vec::new(),
    }
}

/// Every open path goes straight to an address that can only be on the
/// home network (private, unique-local, link-local) or on this device: no
/// relay in between, and not the internet either, whatever the router
/// forwards.
fn from_home_network(conn: &Connection) -> bool {
    all_on_home_network(conn.paths().iter().map(|path| path.remote_addr().clone()))
}

/// [`from_home_network`] on the paths' addresses: at least one, and every
/// one an IP address of the home network. A relay, a custom transport or
/// any other address fails it.
fn all_on_home_network(addrs: impl IntoIterator<Item = TransportAddr>) -> bool {
    let mut any = false;
    for addr in addrs {
        match addr {
            TransportAddr::Ip(addr) if is_home_network(addr.ip()) => any = true,
            _ => return false,
        }
    }
    any
}

/// Why a pairing connection is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairRefusal {
    /// Not (only) on the home network.
    NotDirect,
    /// No window open.
    WindowClosed,
}

impl PairRefusal {
    /// The close code the phone turns into a sentence.
    fn code(self) -> u32 {
        match self {
            Self::NotDirect => close::NOT_DIRECT,
            Self::WindowClosed => close::WINDOW_CLOSED,
        }
    }
}

/// Whether a key found in the gate's copy (`entry`: its end time, if a
/// guest) may come through a relay at `now`. A guest whose end time has
/// passed is out at once, not at the next refresh of the copy.
fn relayable(entry: Option<Option<Timestamp>>, now: Timestamp) -> bool {
    entry.is_some_and(|until| until.is_none_or(|until| now < until))
}

/// Whether a pairing connection may go on. Where it comes from is checked
/// first: someone off the home network must not learn from the answer
/// whether "Add a phone" is open on the panel.
fn may_pair(from_home_network: bool, window_open: bool) -> Result<(), PairRefusal> {
    if !from_home_network {
        return Err(PairRefusal::NotDirect);
    }
    if !window_open {
        return Err(PairRefusal::WindowClosed);
    }
    Ok(())
}

/// Whether a path's address keeps a guest's phone at home while guests
/// are for use at home only: an address that can only be on the home
/// network, or one in the same IPv6 /64 as one of the home's own addresses
/// (a home network with global IPv6 addresses: its devices share that
/// prefix, and nobody outside has an address in it). Never a relay.
fn on_this_home_network(addr: &TransportAddr, own: &[IpAddr]) -> bool {
    match addr {
        TransportAddr::Ip(addr) => is_home_network(addr.ip()) || in_own_prefix(addr.ip(), own),
        _ => false,
    }
}

/// Whether a paired phone's connection may go on, `at_home` or not
/// ([`at_home`]): on the home's endpoint, only from the home network; on the
/// endpoint for away, anyone paired, but a guest only from the home network
/// while guests are for use at home only (`guest_home_only`).
fn may_use(home_endpoint: bool, guest_home_only: bool, at_home: bool) -> bool {
    at_home || !(home_endpoint || guest_home_only)
}

/// A connection is at home while at least one of its paths is on this home
/// network ([`on_this_home_network`]). The same rule for the hook and for
/// [`keep_at_home`].
fn at_home(addrs: impl IntoIterator<Item = TransportAddr>, own: &[IpAddr]) -> bool {
    addrs
        .into_iter()
        .any(|addr| on_this_home_network(&addr, own))
}

/// Cuts a connection off once none of its paths is on the home network any
/// more: every connection on the home's endpoint, and a guest's anywhere
/// while guests are for use at home only. The hook only sees the path of
/// the handshake, and iroh adds and drops paths afterwards (hole punching,
/// a network that goes): a phone that connected at home and left would
/// otherwise go on as "at home". Cut off, it comes back through the
/// endpoint for away, as "from away". A path elsewhere next to one at home
/// (iroh trying every address it knows) is not a reason to cut: the phone
/// is still at home.
///
/// Not seen: a path that QUIC migrates to a new address keeps its old one
/// in iroh's view, and iroh 1.5 cannot turn migration off on the home's
/// side (`away-from-home.md`, "What else changes").
async fn keep_at_home(conn: Connection, own: Arc<RwLock<Vec<IpAddr>>>) {
    let own = || own.read().unwrap_or_else(PoisonError::into_inner).clone();
    let mut paths = conn.paths_stream();
    let away = paths
        .wait_none(|path| on_this_home_network(path.remote_addr(), &own()))
        .await
        .is_some();
    if away {
        conn.close(VarInt::from_u32(close::HOME_ONLY), b"");
    }
}

/// The home's side of the link. Keep it alive for as long as phones should
/// reach the home; dropping it stops listening.
pub struct LinkHost {
    shared: Arc<Shared>,
    endpoint: Endpoint,
    /// The second endpoint, for use away from home.
    away: Arc<AwayCtl>,
    /// The invitations' doors.
    invites: Arc<door::InviteCtl>,
    /// The relays this home offers for use away from home, whether the
    /// household has it on or off; `None`: none in this build.
    offered: Option<RelayList>,
    pairing_domain: String,
    /// Listens on every interface (the default), not on one address given
    /// in [`LinkOptions::bind`].
    everywhere: bool,
    streams: Mutex<Option<mpsc::Receiver<PhoneStream>>>,
    radios: Mutex<Option<mpsc::Receiver<LentRadio>>>,
    /// The home's announcement on the home network, while there is one.
    announcement: Mutex<Option<Arc<dyn Announcement>>>,
    tasks: Vec<JoinHandle<()>>,
}

/// Listens on the port the link used last time, so phones find the home at
/// the addresses they cached (a wall tablet restarts after every power
/// cut). Another port only when that one is taken, and then that one is
/// remembered instead.
async fn bind_where_last_time(
    data_dir: PathBuf,
    last_port: Result<Option<u16>, StoreError>,
    builder: impl Fn() -> Builder,
) -> Result<Endpoint, LinkHostError> {
    let (last, may_save) = match last_port {
        Ok(last) => (last, true),
        Err(StoreError::NewerFile { .. }) => {
            tracing::warn!(
                "{LINK_FILE} was written by a newer version: listening on any free port \
                 and leaving the file as it is"
            );
            (None, false)
        }
        Err(err) => {
            tracing::warn!(
                "could not read where the link listened last time ({err}); listening on any free port"
            );
            (None, true)
        }
    };
    let mut endpoint = None;
    if let Some(port) = last {
        let v4 = SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
        let v6 = SocketAddr::from((Ipv6Addr::UNSPECIFIED, port));
        // Both families on that port, as a phone may have cached either.
        if let Ok(both) = builder()
            .clear_ip_transports()
            .bind_addr(v4)
            .and_then(|b| b.bind_addr(v6))
        {
            endpoint = both.bind().await.ok();
        }
        // No IPv6 here (or only its port is taken): IPv4 on that port, IPv6
        // wherever it can.
        if endpoint.is_none()
            && let Ok(v4_only) = builder().bind_addr(v4)
        {
            endpoint = v4_only.bind().await.ok();
        }
        if endpoint.is_none() {
            tracing::warn!(
                port,
                "the port the link used last time is taken: listening on another one; \
                 phones that knew the old one find the home again only by looking it up on \
                 the home network (when it is announced there)"
            );
        }
    }
    let endpoint = match endpoint {
        Some(endpoint) => endpoint,
        None => builder()
            .bind()
            .await
            .map_err(|err| LinkHostError::Bind(err.to_string()))?,
    };
    let bound = link_port(&endpoint);
    if may_save
        && let Some(port) = bound
        && Some(port) != last
    {
        let saved = tokio::task::spawn_blocking(move || save_link_port(&data_dir, port)).await;
        match saved {
            Ok(Ok(())) => tracing::info!(
                port,
                "the link listens on a new port, remembered for the next start"
            ),
            Ok(Err(err)) => tracing::warn!("could not remember the link's port: {err}"),
            Err(err) => tracing::warn!("could not remember the link's port: {err}"),
        }
    }
    Ok(endpoint)
}

/// Where `endpoint` answers on the home network: the addresses it listens
/// on that can only be on the home network (private, unique-local,
/// link-local) or on this device, private IPv4 first.
fn home_addrs(endpoint: &Endpoint) -> Vec<SocketAddr> {
    let mut addrs: Vec<SocketAddr> = endpoint
        .bound_sockets()
        .into_iter()
        .filter(|a| !a.ip().is_unspecified())
        .collect();
    for addr in endpoint.addr().ip_addrs() {
        if !addrs.contains(addr) {
            addrs.push(*addr);
        }
    }
    home_network_hints(addrs)
}

/// Of `addrs`, those a code carries, in its order: phones are given no
/// other.
fn home_network_hints(mut addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    // Only addresses of the home network (or this device): a public
    // address in the code would invite pairing from outside.
    addrs.retain(is_home_hint);
    // Private IPv4 first, this device last.
    addrs.sort_by_key(|a| match a.ip() {
        ip if ip.is_loopback() => 3,
        IpAddr::V4(ip) if ip.is_private() => 0,
        IpAddr::V4(_) => 1,
        IpAddr::V6(_) => 2,
    });
    addrs.truncate(MAX_ADDR_HINTS);
    addrs
}

/// Whether a phone on the home network could reach a code that carries
/// `addrs` (from [`home_addrs`]): at least one address other than this
/// device's own. A link listening on every interface with no such address
/// (no Wi-Fi or cable yet, or only public addresses) shows no code at all,
/// rather than one nobody can use; it shows one as soon as an address
/// comes up. A link bound to one address on purpose ([`LinkOptions::bind`],
/// loopback in tests) is taken at its word.
fn reachable_from_home_network(addrs: &[SocketAddr], everywhere: bool) -> bool {
    !everywhere || addrs.iter().any(|addr| !addr.ip().is_loopback())
}

/// The port the link listens on: its IPv4 socket's (the one `link.json`
/// remembers), else its IPv6 one's.
fn link_port(endpoint: &Endpoint) -> Option<u16> {
    endpoint
        .bound_sockets()
        .into_iter()
        .filter(|addr| addr.port() != 0)
        .min_by_key(|addr| addr.is_ipv6())
        .map(|addr| addr.port())
}

/// The addresses announced for the home: those of [`home_addrs`] on the
/// link's port (one port per announcement).
fn announced_ips(endpoint: &Endpoint, port: u16) -> Vec<IpAddr> {
    let mut ips: Vec<IpAddr> = Vec::new();
    for addr in home_addrs(endpoint) {
        if addr.port() == port && !ips.contains(&addr.ip()) {
            ips.push(addr.ip());
        }
    }
    ips
}

/// Starts announcing the home and a task that keeps the announcement in
/// step with its addresses. Announcing is a convenience: when it cannot
/// start (no multicast here), the link runs without it and says so.
fn announce(
    endpoint: &Endpoint,
    lookup: &LookupSecret,
    announcer: &dyn Announcer,
) -> Option<(Arc<dyn Announcement>, JoinHandle<()>)> {
    let port = link_port(endpoint)?;
    let ips = announced_ips(endpoint, port);
    match announcer.announce(&lookup.name(), port, &ips) {
        Ok(announcement) => {
            let announcement: Arc<dyn Announcement> = Arc::from(announcement);
            // Weak: the home holds the only strong reference, so dropping it
            // stops the announcement at once.
            let follow = tokio::spawn(follow_addrs(
                endpoint.clone(),
                port,
                ips,
                Arc::downgrade(&announcement),
            ));
            Some((announcement, follow))
        }
        Err(err) => {
            tracing::warn!(
                "the home is not announced on the home network ({err}): phones reach it at the \
                 addresses they know, but cannot find it if its address changes"
            );
            None
        }
    }
}

/// Keeps the announcement in step with where the home answers. iroh
/// watches the device's network interfaces, so a new address (a new DHCP
/// lease, another router) is announced without restarting anything.
async fn follow_addrs(
    endpoint: Endpoint,
    port: u16,
    first: Vec<IpAddr>,
    announcement: Weak<dyn Announcement>,
) {
    let mut watcher = endpoint.watch_addr();
    let (ips, changes) = watch::channel(first);
    let feed = async {
        // Look once as soon as the watch is in place, then at every change:
        // iroh learns the device's addresses a moment after binding, often
        // between the first look (`first`, then empty) and the start of the
        // watch, and a change made before the watch starts is never
        // reported to it. Without this look the home could stay
        // unannounced until its addresses next changed.
        loop {
            let now = announced_ips(&endpoint, port);
            ips.send_if_modified(|current| {
                let changed = *current != now;
                *current = now;
                changed
            });
            if watcher.updated().await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        () = feed => {}
        () = keep_announced(changes, announcement) => {}
    }
}

/// Announces the addresses again whenever they change, for as long as the
/// announcement lives.
async fn keep_announced(
    mut ips: watch::Receiver<Vec<IpAddr>>,
    announcement: Weak<dyn Announcement>,
) {
    while ips.changed().await.is_ok() {
        let now = ips.borrow_and_update().clone();
        let Some(announcement) = announcement.upgrade() else {
            return;
        };
        announcement.update(&now);
    }
}

/// One source of incoming connections: an IPv4 address or an IPv6 /64 (a
/// single device owns a whole /64 worth of addresses).
type Source = [u8; 8];

fn source_of(addr: &SocketAddr) -> Source {
    let mut source = [0u8; 8];
    match addr.ip() {
        IpAddr::V4(ip) => source[..4].copy_from_slice(&ip.octets()),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(v4) => source[..4].copy_from_slice(&v4.octets()),
            None => source.copy_from_slice(&ip.octets()[..8]),
        },
    }
    source
}

/// What a sender of handshakes is counted by, and how many it may hold at
/// once: a [`Source`] address on IP, a phone's key through a relay.
trait Sender: Copy + Eq + Hash {
    const MAX: usize;
}

impl Sender for Source {
    const MAX: usize = MAX_PENDING_PER_SOURCE;
}

impl Sender for EndpointId {
    const MAX: usize = MAX_PENDING_PER_KEY;
}

/// Counts handshakes in progress per sender; gives the slot back on drop.
struct Sources<K: Sender = Source>(Mutex<HashMap<K, usize>>);

impl<K: Sender> Default for Sources<K> {
    fn default() -> Self {
        Self(Mutex::new(HashMap::new()))
    }
}

struct SourceSlot<K: Sender = Source> {
    sources: Arc<Sources<K>>,
    source: K,
}

impl<K: Sender> Sources<K> {
    fn take(self: &Arc<Self>, source: K) -> Option<SourceSlot<K>> {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let count = map.entry(source).or_insert(0);
        if *count >= K::MAX {
            return None;
        }
        *count += 1;
        Some(SourceSlot {
            sources: self.clone(),
            source,
        })
    }
}

impl<K: Sender> Drop for SourceSlot<K> {
    fn drop(&mut self) {
        let mut map = self
            .sources
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = map.get_mut(&self.source) {
            *count -= 1;
            if *count == 0 {
                map.remove(&self.source);
            }
        }
    }
}

/// Where an incoming connection comes from, decided before anything is
/// done or sent for it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Arrival {
    /// On IP: `home` when the address can only be on the home network or
    /// this device.
    Ip { addr: SocketAddr, home: bool },
    /// Through a relay, from one of the home's current phones.
    Relayed(EndpointId),
    /// Anything else: a relayed sender that is not one of the home's
    /// phones, a custom transport, a sender iroh could not place. Dropped
    /// without a word.
    Ignored,
}

/// The gate: sorts an incoming connection by where it comes from.
/// `may_relay` says whether a key may come through a relay (the home's
/// current phones).
fn arrival(addr: IncomingAddr, may_relay: impl Fn(&EndpointId) -> bool) -> Arrival {
    match addr {
        IncomingAddr::Ip(addr) if is_iroh_mapped(addr.ip()) => Arrival::Ignored,
        IncomingAddr::Ip(addr) => Arrival::Ip {
            addr,
            home: is_home_network(addr.ip()),
        },
        IncomingAddr::Relay { endpoint_id, .. } if may_relay(&endpoint_id) => {
            Arrival::Relayed(endpoint_id)
        }
        _ => Arrival::Ignored,
    }
}

/// A handshake's place in its pool and its sender's share of it, given
/// back when dropped.
enum Slot {
    Ip {
        _place: OwnedSemaphorePermit,
        _share: SourceSlot,
    },
    Relayed {
        _place: OwnedSemaphorePermit,
        _share: SourceSlot<EndpointId>,
    },
}

/// The three pools of handshakes in progress: the home network's, the
/// rest of IP's, and the relayed one, each with a share per sender. A pool
/// that is full never borrows from another.
struct Pools {
    home: Arc<Semaphore>,
    internet: Arc<Semaphore>,
    relayed: Arc<Semaphore>,
    sources: Arc<Sources>,
    keys: Arc<Sources<EndpointId>>,
}

impl Pools {
    fn new() -> Self {
        Self {
            home: Arc::new(Semaphore::new(MAX_PENDING)),
            internet: Arc::new(Semaphore::new(MAX_PENDING_INTERNET)),
            relayed: Arc::new(Semaphore::new(MAX_PENDING_RELAYED)),
            sources: Arc::new(Sources::default()),
            keys: Arc::new(Sources::default()),
        }
    }

    /// A place for a sender on IP, in the home network's pool or the other.
    fn ip(&self, addr: &SocketAddr, home: bool) -> Option<Slot> {
        let share = self.sources.take(source_of(addr))?;
        let pool = if home { &self.home } else { &self.internet };
        let place = pool.clone().try_acquire_owned().ok()?;
        Some(Slot::Ip {
            _place: place,
            _share: share,
        })
    }

    /// A place for one of the home's phones through a relay.
    fn relayed(&self, key: EndpointId) -> Option<Slot> {
        let share = self.keys.take(key)?;
        let place = self.relayed.clone().try_acquire_owned().ok()?;
        Some(Slot::Relayed {
            _place: place,
            _share: share,
        })
    }
}

impl std::fmt::Debug for LinkHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkHost").finish_non_exhaustive()
    }
}

impl Drop for LinkHost {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        if let Ok(mut state) = self.away.state.try_lock()
            && let away_endpoint::State::On { away, .. } =
                std::mem::replace(&mut *state, away_endpoint::State::ShutDown)
        {
            away.abandon();
        }
        self.invites.abandon();
    }
}

impl LinkHost {
    /// Loads (or creates) the home's identity and its phones from
    /// `options.data_dir` and starts listening on the home network.
    pub async fn start(options: LinkOptions) -> Result<Self, LinkHostError> {
        let LinkOptions {
            data_dir,
            home_name,
            pairing_domain,
            bind,
            clock,
            pair_timeout,
            announcer,
            guests,
            away,
            away_switched_off,
            measure,
            sealer,
            #[cfg(test)]
            relays,
            #[cfg(test)]
            dns,
        } = options;
        let offered = away.filter(|relays| !relays.is_empty());
        let dir = data_dir.clone();
        let wall = clock.now();
        let mono = clock.monotonic();
        let (secret_key, store, last_port, lookup, (book, lost)) =
            tokio::task::spawn_blocking(move || {
                let key = match &sealer {
                    Some(sealer) => load_or_create_sealed_identity(&dir, sealer.as_ref())?,
                    None => load_or_create_identity(&dir)?,
                };
                let store = PhoneStore::open(&dir)?;
                let lookup = load_or_create_lookup_secret(&dir)?;
                // Only needed when the caller leaves the address to us.
                let last_port = match bind {
                    Some(_) => Ok(None),
                    None => load_link_port(&dir),
                };
                // After the list of phones: its lock keeps a second hub off
                // this folder.
                let mut book = invites::Book::open(&dir, wall, mono, store.latest_time());
                book.0.reconcile(|key| store.invited_phone(key));
                Ok::<_, StoreError>((key, store, last_port, lookup, book))
            })
            .await
            .map_err(|err| LinkHostError::Bind(err.to_string()))??;

        // Room for what the Hub's notices must not miss while it saves one
        // (`LinkEvent::Invitation`, `UsedAway`), between the chatty ones.
        let (events, _) = broadcast::channel(LINK_EVENTS_BUFFERED);
        let (invite_events, _) = broadcast::channel(64);
        let (streams_tx, streams_rx) = mpsc::channel(STREAM_BACKLOG);
        let (radios_tx, radios_rx) = mpsc::channel(RADIO_BACKLOG);
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                store,
                pairing: Pairing::new(),
                conns: HashMap::new(),
                lending: HashMap::new(),
                ended: HashSet::new(),
                denied: HashSet::new(),
                flush_failed: false,
                invites: book,
            }),
            events,
            clock,
            home_name: Mutex::new(home_name),
            pair_timeout,
            streams: streams_tx,
            radios: radios_tx,
            lookup,
            guests,
            relayed: RwLock::new(HashMap::new()),
            own: Arc::new(RwLock::new(Vec::new())),
            relays: RwLock::new(Told::default()),
            home_key: secret_key.public(),
            invite_events,
            invite_waiting: Mutex::new(Vec::new()),
            link_waiting: Mutex::new(Vec::new()),
            invite_changes: watch::channel(0).0,
            measure,
        });
        if lost {
            shared.tell([InvitationEvent::Lost]);
        }
        {
            let now = shared.clock.now();
            let mut state = shared.lock();
            shared.refresh_gate(&mut state, now);
        }

        // `Minimal`: no address lookup service at all, so nothing is
        // published or resolved. Relays are off explicitly as well: the home
        // endpoint never has one (away from home is the second endpoint's).
        let builder = || {
            Endpoint::builder(presets::Minimal)
                .secret_key(secret_key.clone())
                .relay_mode(RelayMode::Disabled)
                .clear_address_lookup()
                .alpns(vec![
                    ALPN_PAIR.to_vec(),
                    ALPN_API.to_vec(),
                    ALPN_RADIO.to_vec(),
                ])
                .transport_config(
                    QuicTransportConfig::builder()
                        .max_concurrent_bidi_streams(VarInt::from_u32(MAX_STREAMS_PER_CONN))
                        // Phones never open one-way streams.
                        .max_concurrent_uni_streams(VarInt::from_u32(0))
                        .build(),
                )
                .hooks(Gate {
                    shared: shared.clone(),
                    home_endpoint: true,
                })
        };
        let endpoint = match bind {
            Some(addr) => builder()
                .clear_ip_transports()
                .bind_addr(addr)
                .map_err(|err| LinkHostError::Bind(err.to_string()))?
                .bind()
                .await
                .map_err(|err| LinkHostError::Bind(err.to_string()))?,
            None => bind_where_last_time(data_dir, last_port, builder).await?,
        };

        let everywhere = bind.is_none_or(|addr| addr.ip().is_unspecified());
        let pools = Arc::new(Pools::new());
        let mut tasks = vec![
            tokio::spawn(accept_loop(
                endpoint.clone(),
                shared.clone(),
                pools.clone(),
                None,
            )),
            tokio::spawn(tick_loop(shared.clone())),
            tokio::spawn(follow_own_addrs(
                endpoint.watch_addr(),
                Arc::downgrade(&shared),
            )),
        ];
        let announcement = announcer.and_then(|announcer| {
            let (announcement, follow) = announce(&endpoint, &shared.lookup, announcer.as_ref())?;
            tasks.push(follow);
            Some(announcement)
        });
        #[allow(unused_mut)]
        let mut away_ctl = AwayCtl::new(shared.clone(), pools, secret_key, bind);
        #[allow(unused_mut)]
        let mut invite_ctl = door::InviteCtl::new(shared.clone(), pairing_domain.clone());
        #[cfg(test)]
        {
            invite_ctl.test_relays.clone_from(&relays);
            invite_ctl.test_dns.clone_from(&dns);
            away_ctl.test_relays = relays;
            away_ctl.test_dns = dns;
        }
        let host = Self {
            shared,
            endpoint,
            away: Arc::new(away_ctl),
            invites: Arc::new(invite_ctl),
            offered: offered.clone(),
            pairing_domain,
            everywhere,
            streams: Mutex::new(Some(streams_rx)),
            radios: Mutex::new(Some(radios_rx)),
            announcement: Mutex::new(announcement),
            tasks,
        };
        // Away from home is a convenience: a home whose second endpoint
        // cannot start runs at home as before (AGENTS.md, rule 7).
        let away = offered.filter(|_| !away_switched_off);
        if let Err(err) = host.set_away(away).await {
            tracing::warn!(
                "phones cannot reach this home away from home: {err}; at home nothing changes"
            );
        }
        // The invitations made before the restart: their doors open again
        // while the home can be reached away from home (`set_away` above
        // cancelled them otherwise).
        host.invites.reopen().await;
        Ok(host)
    }

    /// Starts, changes or stops the second endpoint, the one phones reach
    /// away from home through `relays` (`None` or empty: none, and nothing
    /// leaves the home network). The same list again does nothing.
    /// Connections at home are never touched. Every connected phone is told
    /// the new relays; those connected through the old endpoint are waited
    /// for (briefly) before it stops. Runs to its end even if the caller
    /// gives up.
    pub async fn set_away(&self, relays: Option<RelayList>) -> Result<(), LinkHostError> {
        let relays = relays.filter(|relays| !relays.is_empty());
        // Switched off: no invitation can be answered any more, so none
        // stays open (`invitations.md`, "Cancelling").
        self.invites.set_relays(relays.clone());
        if relays.is_none() {
            let events = self.shared.lock().invites.cancel_all(CancelReason::AwayOff);
            if !events.is_empty() {
                self.shared.tell(events);
            }
        }
        tokio::spawn(self.away.clone().set(relays))
            .await
            .map_err(|err| LinkHostError::Away(err.to_string()))?
    }

    /// Whether the home can be reached away from home right now: the
    /// second endpoint runs.
    pub async fn is_away_on(&self) -> bool {
        self.away.is_on().await
    }

    /// Makes an invitation for someone who isn't here
    /// (`docs/architecture/invitations.md`), and opens its door. The link
    /// is in the answer only: send it to the person, never log it. Who may
    /// ask, and the settings PIN, are the Hub's to check first. A member or
    /// a guest for at most 31 days, never an admin; at most
    /// [`MAX_OPEN_INVITATIONS`](invites::MAX_OPEN_INVITATIONS) waiting
    /// and [`MAX_KEPT_INVITATIONS`](invites::MAX_KEPT_INVITATIONS) kept,
    /// decided ones included; only while the home can be reached away from
    /// home.
    pub async fn invite(&self, invite: Invite) -> Result<MadeInvitation, InviteError> {
        self.invites.make(invite).await
    }

    /// The open invitations, oldest first.
    pub fn invitations(&self) -> Vec<Invitation> {
        let now = self.shared.clock.now();
        let mono = self.shared.clock.monotonic();
        self.shared.lock().invites.list(now, mono)
    }

    /// Cancels an invitation, whatever its state: its door closes at once.
    /// Needs no PIN (it only takes access away).
    /// Cancelled at once even when it cannot be saved: then the door is
    /// closed all the same, the save is tried again on every tick, and the
    /// caller is told ([`InviteError::Storage`]).
    pub fn cancel_invitation(&self, id: &str) -> Result<(), InviteError> {
        self.cancel_invitation_as(id, None)
    }

    /// [`LinkHost::cancel_invitation`], by `by` (the panel or an admin's
    /// phone), for the admins' notice.
    pub fn cancel_invitation_as(&self, id: &str, by: Option<Inviter>) -> Result<(), InviteError> {
        let (event, unsaved) = {
            let mut state = self.shared.lock();
            let event = state
                .invites
                .cancel(id, CancelReason::ByAdmin)
                .ok_or(InviteError::Unknown)?;
            (event.done_by(by), state.invites.unsaved())
        };
        self.shared.tell([event]);
        if unsaved {
            return Err(InviteError::Storage);
        }
        Ok(())
    }

    /// Lets in the phone that answered invitation `id`, if `typed` is the
    /// number shown on it. The settings PIN is the Hub's to check first; a
    /// wrong PIN never reaches here, so it never counts as a wrong number.
    /// Three wrong numbers and that phone is not let in. A phone let in is
    /// one of the home's like any other, and gets through its gate at once;
    /// it never replaces or changes a phone the home has.
    pub fn let_in(&self, id: &str, typed: &str) -> Result<LetInOutcome, InviteError> {
        self.let_in_as(id, typed, None)
    }

    /// [`LinkHost::let_in`], typed by `by` (the panel or an admin's
    /// phone): kept with the phone it lets in (`let_in_by`) and in the
    /// admins' notice. The announcement is the invitation's own: never
    /// `LinkEvent::PhoneAdded`, which the panel reads as "the phone that
    /// scanned the code on screen".
    pub fn let_in_as(
        &self,
        id: &str,
        typed: &str,
        by: Option<Inviter>,
    ) -> Result<LetInOutcome, InviteError> {
        let number = crate::invite::Number::parse(typed).ok_or(InviteError::NotANumber)?;
        let now = self.shared.clock.now();
        let mono = self.shared.clock.monotonic();
        let mut guard = self.shared.lock();
        let state = &mut *guard;
        let (key, name, grant, invited_by) = match state.invites.typed(id, &number, now, mono)? {
            invites::Typed::Wrong(outcome, event) => {
                drop(guard);
                self.shared.tell(event.map(|event| event.done_by(by)));
                return Ok(outcome);
            }
            invites::Typed::Right {
                key,
                name,
                grant,
                by,
            } => (key, name, grant, by),
        };
        // Checked when it answered; checked again: an invitation never
        // touches a phone the home has, nor brings back a removed one.
        let added = if key == self.shared.home_key || state.denied.contains(&key) {
            Err(AddInvitedError::Exists)
        } else {
            state
                .store
                .add_invited(key, &name, grant, invited_by, by.clone(), now)
        };
        let phone = match added {
            Ok(phone) => phone,
            Err(AddInvitedError::Exists) => {
                let event = state.invites.refuse(id, now, mono).ok();
                drop(guard);
                self.shared.tell(event.map(|event| event.done_by(by)));
                return Ok(LetInOutcome::NotLetIn);
            }
            Err(AddInvitedError::Store(err)) => {
                tracing::warn!("could not save the list of phones: {err}");
                return Err(InviteError::Storage);
            }
        };
        state.invites.let_in(id, &phone.id);
        state.ended.remove(&key);
        self.shared.refresh_gate(state, now);
        drop(guard);
        self.shared.emit(LinkEvent::PhonesChanged);
        self.shared.tell([InvitationEvent::LetIn {
            id: id.to_owned(),
            name,
            phone: phone.clone(),
            by,
        }]);
        Ok(LetInOutcome::LetIn(phone))
    }

    /// Does not let in the phone that answered invitation `id`. Needs no
    /// PIN; the phone is told on its next status request.
    /// Refused at once even when it cannot be saved (then the caller is
    /// told, as for [`LinkHost::cancel_invitation`]).
    pub fn refuse_invitation(&self, id: &str) -> Result<(), InviteError> {
        self.refuse_invitation_as(id, None)
    }

    /// [`LinkHost::refuse_invitation`], by `by`, for the admins' notice.
    pub fn refuse_invitation_as(&self, id: &str, by: Option<Inviter>) -> Result<(), InviteError> {
        let now = self.shared.clock.now();
        let mono = self.shared.clock.monotonic();
        let (event, unsaved) = {
            let mut state = self.shared.lock();
            let event = state.invites.refuse(id, now, mono)?;
            (event.done_by(by), state.invites.unsaved())
        };
        self.shared.tell([event]);
        if unsaved {
            return Err(InviteError::Storage);
        }
        Ok(())
    }

    /// What happens to invitations, for the admins. Events raised before
    /// anyone subscribed (an invitations file that could not be read at
    /// start, invitations cancelled at start) go to the first receiver.
    pub fn subscribe_invitations(&self) -> broadcast::Receiver<InvitationEvent> {
        let receiver = self.shared.invite_events.subscribe();
        let waiting = std::mem::take(
            &mut *self
                .shared
                .invite_waiting
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for event in waiting {
            let _ = self.shared.invite_events.send(event);
        }
        receiver
    }

    /// Who invited the phone with this id, if it joined by invitation.
    pub fn invited_by(&self, id: &str) -> Option<Inviter> {
        self.shared.lock().store.invited_by(id)
    }

    /// The phones that the phone with this id invited and that are still
    /// listed: what "Remove them too?" offers when it is removed.
    pub fn invited(&self, id: &str) -> Vec<String> {
        let now = self.shared.clock.now();
        self.shared
            .lock()
            .store
            .invited(&Inviter::Phone { id: id.to_owned() }, now)
    }

    /// Tests only: the door of invitation `id`, while it is open.
    #[cfg(all(test, feature = "client"))]
    pub(crate) async fn door_endpoint(&self, id: &str) -> Option<Endpoint> {
        self.invites.door_endpoint(id).await
    }

    /// The device's network changed (the system said so): both endpoints
    /// look at their paths again at once instead of waiting for silent
    /// ones to time out.
    pub async fn network_change(&self) {
        self.endpoint.network_change().await;
        let away = match &*self.away.state.lock().await {
            away_endpoint::State::On { away, .. } => Some(away.endpoint.clone()),
            _ => None,
        };
        if let Some(away) = away {
            away.network_change().await;
        }
    }

    /// Tests only: the second endpoint, while it runs. Its tests all need
    /// the phone's side too.
    #[cfg(all(test, feature = "client"))]
    pub(crate) async fn away_endpoint(&self) -> Option<Endpoint> {
        match &*self.away.state.lock().await {
            away_endpoint::State::On { away, .. } => Some(away.endpoint.clone()),
            _ => None,
        }
    }

    /// The home's public key. Semi-secret: only its phones should know it,
    /// so it is never logged and never sent through the API.
    pub fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// Where the home answers: the address hints of the pairing link.
    pub fn local_addrs(&self) -> Vec<SocketAddr> {
        home_addrs(&self.endpoint)
    }

    /// Streams opened by paired phones on `vesta/api/1`, for the Hub to
    /// serve its API on (also [`PhoneLink::take_streams`]). There is one
    /// receiver: the first caller gets it. While nobody takes it (or it is
    /// full), phones' streams are refused.
    pub fn api_streams(&self) -> Option<mpsc::Receiver<PhoneStream>> {
        self.streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// What the home is called now (also [`PhoneLink::set_home_name`]):
    /// every phone that joins from here on is told this name. Cleaned like
    /// any name that comes from elsewhere; one with nothing left to show is
    /// ignored. Phones that joined before learn it from the Hub's API.
    pub fn set_home_name(&self, name: &str) {
        let Some(name) = vesta_core::clean_name(name, vesta_core::MAX_HOME_NAME_CHARS) else {
            tracing::debug!("a home name with nothing to show was ignored");
            return;
        };
        *self
            .shared
            .home_name
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = name;
    }

    /// The phone with this id as it is now: `None` once it was removed or
    /// its time as a guest ended. Look the role up here on every request.
    pub fn phone(&self, id: &str) -> Option<Phone> {
        let now = self.shared.clock.now();
        let mut state = self.shared.lock();
        let mut phone = state.store.by_id(id, now)?;
        phone.connected = state
            .store
            .key_of(id)
            .is_some_and(|key| state.conns.contains_key(&key));
        Some(phone)
    }

    /// Stops announcing the home, stops listening and closes every
    /// connection.
    pub async fn shutdown(&self) {
        for task in &self.tasks {
            task.abort();
        }
        self.invites.shut_down().await;
        self.away.shut_down().await;
        let announcement = self
            .announcement
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(announcement) = announcement {
            announcement.stop().await;
        }
        self.endpoint.close().await;
        // The data directory is free for the next hub (a restart).
        self.shared.lock().store.release();
    }

    /// Where a code shown now would send phones, if a phone on the home
    /// network could reach any of it (see [`reachable_from_home_network`]).
    fn code_addrs(&self) -> Option<Vec<SocketAddr>> {
        let addrs = self.local_addrs();
        reachable_from_home_network(&addrs, self.everywhere).then_some(addrs)
    }

    fn ticket(&self, view: WindowView) -> Result<PairingTicket, LinkError> {
        let addrs = self.code_addrs().ok_or(LinkError::Unavailable)?;
        let payload = PairingPayload {
            hub: self.endpoint.id(),
            secret: view.secret,
            addrs,
        };
        let link = payload
            .to_link(&self.pairing_domain)
            .map_err(|_| LinkError::Unavailable)?;
        Ok(PairingTicket {
            link,
            grant: view.grant,
            rotates_at: view.rotates_at,
            closes_at: view.closes_at,
        })
    }
}

#[async_trait]
impl PhoneLink for LinkHost {
    async fn away(&self) -> AwayState {
        match &self.offered {
            None => AwayState::NotOffered,
            Some(_) => AwayState::Switched {
                on: self.is_away_on().await,
            },
        }
    }

    async fn switch_away(&self, on: bool) -> Result<(), LinkError> {
        let Some(offered) = &self.offered else {
            return Err(LinkError::AwayNotOffered);
        };
        self.set_away(on.then(|| offered.clone()))
            .await
            .map_err(|err| {
                tracing::warn!("could not switch use away from home: {err}");
                LinkError::Unavailable
            })
    }

    async fn phones(&self) -> Vec<Phone> {
        let now = self.shared.clock.now();
        let mut guard = self.shared.lock();
        let state = &mut *guard;
        state.store.list(now, |key| state.conns.contains_key(key))
    }

    async fn open_window(&self, grant: PairingGrant) -> Result<PairingTicket, LinkError> {
        if self.code_addrs().is_none() {
            tracing::warn!(
                "phones cannot be added right now: this device has no address on the home \
                 network yet (no Wi-Fi or cable), so no phone could reach a code"
            );
            return Err(LinkError::Unavailable);
        }
        let now = Moment {
            wall: self.shared.clock.now(),
            mono: self.shared.clock.monotonic(),
        };
        let view = {
            let mut state = self.shared.lock();
            state
                .pairing
                .open(grant, now, &mut OsSecrets)
                .map_err(|err| match err {
                    OpenError::InvalidGrant => LinkError::InvalidGrant,
                    OpenError::Random(_) => LinkError::Unavailable,
                })?
        };
        self.ticket(view)
    }

    async fn window(&self) -> Option<PairingTicket> {
        let now = self.shared.clock.now();
        let view = {
            let mut state = self.shared.lock();
            self.shared.advance(&mut state, now);
            state.pairing.view()?
        };
        self.ticket(view).ok()
    }

    async fn close_window(&self) {
        self.shared.lock().pairing.close();
    }

    async fn rename_phone(&self, id: &str, name: &str) -> Result<Phone, LinkError> {
        let now = self.shared.clock.now();
        let mut state = self.shared.lock();
        let result = state
            .store
            .rename(id, name, now)
            .ok_or(LinkError::UnknownPhone)?;
        let mut phone = result.map_err(|err| match err {
            RenameError::InvalidName => LinkError::InvalidName,
            RenameError::Store(err) => {
                tracing::warn!("could not save the list of phones: {err}");
                LinkError::Storage
            }
        })?;
        phone.connected = state
            .store
            .key_of(id)
            .is_some_and(|key| state.conns.contains_key(&key));
        self.shared.emit(LinkEvent::PhonesChanged);
        Ok(phone)
    }

    async fn remove_phone(&self, id: &str) -> Result<(), LinkError> {
        let mut state = self.shared.lock();
        let key = state.store.key_of(id).ok_or(LinkError::UnknownPhone)?;
        // Cut it off first, save second: removal takes effect now even if
        // the disk is full or read-only. The gate refuses the key from
        // here on, and its open connections end.
        state.denied.insert(key);
        Shared::hang_up(&mut state, &key);
        state.ended.remove(&key);
        let now = self.shared.clock.now();
        self.shared.refresh_gate(&mut state, now);
        let saved = state.store.remove(id);
        // Its open invitations end with it.
        let cancelled = state
            .invites
            .cancel_by(&Inviter::Phone { id: id.to_owned() });
        drop(state);
        if !cancelled.is_empty() {
            self.shared.tell(cancelled);
        }
        self.shared.emit(LinkEvent::PhonesChanged);
        match saved {
            Ok(_) => Ok(()),
            Err(err) => {
                // Still removed for as long as this hub runs, and saved
                // again by the next tick; the caller is told it is not on
                // disk yet.
                tracing::warn!("could not save the list of phones: {err}");
                Err(LinkError::Storage)
            }
        }
    }

    /// Invitation events raised while nobody listened (at start, before
    /// the Hub subscribed) go to the first receiver.
    fn subscribe(&self) -> broadcast::Receiver<LinkEvent> {
        let receiver = self.shared.events.subscribe();
        let waiting = std::mem::take(
            &mut *self
                .shared
                .link_waiting
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for event in waiting {
            let _ = self.shared.events.send(event);
        }
        receiver
    }

    async fn invite(
        &self,
        request: vesta_core::InviteRequest,
    ) -> Result<vesta_core::InvitationMade, LinkError> {
        let made = LinkHost::invite(
            self,
            Invite {
                name: request.name,
                role: request.role,
                guest_until: request.guest_until,
                by: request.by,
            },
        )
        .await?;
        let invitation = LinkHost::invitations(self)
            .into_iter()
            .find(|invitation| invitation.id == made.id)
            .ok_or(LinkError::InvitationsUnavailable)?;
        Ok(vesta_core::InvitationMade {
            invitation: invitation.api(),
            link: made.link,
        })
    }

    async fn invitations(&self) -> vesta_core::InvitationList {
        vesta_core::InvitationList {
            invitations: LinkHost::invitations(self)
                .iter()
                .map(Invitation::api)
                .collect(),
        }
    }

    async fn cancel_invitation(&self, id: &str, by: &Inviter) -> Result<(), LinkError> {
        self.cancel_invitation_as(id, Some(by.clone()))
            .map_err(LinkError::from)
    }

    async fn let_in(
        &self,
        id: &str,
        number: &str,
        by: &Inviter,
    ) -> Result<vesta_core::LetInResult, LinkError> {
        self.let_in_as(id, number, Some(by.clone()))
            .map(vesta_core::LetInResult::from)
            .map_err(LinkError::from)
    }

    async fn refuse_invitation(&self, id: &str, by: &Inviter) -> Result<(), LinkError> {
        self.refuse_invitation_as(id, Some(by.clone()))
            .map_err(LinkError::from)
    }

    async fn invited(&self, id: &str) -> Vec<String> {
        LinkHost::invited(self, id)
    }

    async fn phone(&self, id: &str) -> Option<Phone> {
        LinkHost::phone(self, id)
    }

    fn set_home_name(&self, name: &str) {
        LinkHost::set_home_name(self, name);
    }

    fn take_streams(&self) -> Option<mpsc::Receiver<PhoneStream>> {
        self.api_streams()
    }

    fn take_radios(&self) -> Option<mpsc::Receiver<LentRadio>> {
        self.radios
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

async fn accept_loop(
    endpoint: Endpoint,
    shared: Arc<Shared>,
    pools: Arc<Pools>,
    registry: Option<away_endpoint::Registry>,
) {
    while let Some(incoming) = endpoint.accept().await {
        // The gate, first: nothing is computed or sent for a sender before
        // this, not even a Retry.
        let slot = match arrival(incoming.remote_addr(), |key| {
            shared.may_come_through_relay(key)
        }) {
            Arrival::Ip { addr, home } => {
                // Make the sender prove it receives at its address (a QUIC
                // Retry): no state is kept for it, and a forged source
                // address never gets past this.
                if !incoming.remote_addr_validated() {
                    if let Err(err) = incoming.retry() {
                        err.into_incoming().refuse();
                    }
                    continue;
                }
                // Then bound what one source can hold, so stalled
                // handshakes from one device never use up everyone's room;
                // and senders off the home network have a pool of their
                // own, so they never use up the home network's.
                match pools.ip(&addr, home) {
                    Some(slot) => slot,
                    None => {
                        incoming.refuse();
                        continue;
                    }
                }
            }
            // One of the home's phones through a relay. The relay vouches
            // for the key (it checked the sender's signature); the
            // handshake proves it again.
            Arrival::Relayed(key) => match pools.relayed(key) {
                Some(slot) => slot,
                None => {
                    incoming.ignore();
                    continue;
                }
            },
            // Not a word back: a refusal would tell the sender the home is
            // there.
            Arrival::Ignored => {
                incoming.ignore();
                continue;
            }
        };
        let shared = shared.clone();
        let registry = registry.clone();
        tokio::spawn(async move {
            let Some(conn) = handshake(incoming).await else {
                return;
            };
            if conn.alpn() == ALPN_PAIR {
                serve_pair(&shared, &conn).await;
                drop(slot);
            } else if conn.alpn() == ALPN_RADIO {
                drop(slot);
                // The gate already refuses it on the endpoint for away.
                if registry.is_none() {
                    serve_radio(&shared, conn).await;
                } else {
                    conn.close(VarInt::from_u32(close::HOME_ONLY), b"");
                }
            } else {
                // A paired phone's connection is long-lived: it does not
                // count as pending.
                drop(slot);
                // Through the away endpoint: kept track of, so a switch
                // can tell these phones first.
                if let Some(registry) = &registry {
                    registry
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(conn.weak_handle());
                }
                serve_api(&shared, conn, registry.is_some()).await;
            }
        });
    }
}

/// Keeps `own` at the endpoint's current IP addresses for as long as the
/// link runs.
async fn follow_own_addrs(mut addrs: impl Watcher<Value = EndpointAddr>, shared: Weak<Shared>) {
    loop {
        let current = addrs.get();
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let now: Vec<IpAddr> = current.ip_addrs().map(|addr| addr.ip()).collect();
        *shared.own.write().unwrap_or_else(PoisonError::into_inner) = now;
        // The home-network addresses a code would carry: phones are told
        // when they change, so one the long way comes home to them.
        let hints = home_network_hints(current.ip_addrs().copied().collect());
        if let Some(info) = shared.publish_addrs(hints) {
            for conn in shared.connections() {
                tokio::spawn(away_endpoint::send_info(conn, info.clone(), false));
            }
        }
        drop(shared);
        if addrs.updated().await.is_err() {
            return;
        }
    }
}

/// Completes the TLS handshake (and the [`Gate`]) before handing the
/// connection out. This is the only way a connection is ever obtained:
/// there is no early-data path, so a replayed first flight never reaches a
/// request handler (QUIC early data stays buffered until the peer has
/// proved it is live by finishing the handshake).
async fn handshake(incoming: Incoming) -> Option<Connection> {
    let accepting = incoming.accept().ok()?;
    // A peer that stalls is dropped, and its slots with it.
    tokio::time::timeout(HANDSHAKE_TIMEOUT, accepting)
        .await
        .ok()?
        .ok()
}

async fn serve_pair(shared: &Shared, conn: &Connection) {
    let remote = conn.remote_id();
    let exchange = async {
        let (mut send, mut recv) = conn.accept_bi().await.ok()?;
        // Cannot be true after `handshake`; refuse rather than assume.
        if recv.is_0rtt() {
            return None;
        }
        let bytes = recv.read_to_end(MAX_REQUEST_BYTES).await.ok()?;
        let request = PairRequest::decode(&bytes)?;
        let response = shared.pair(remote, &request);
        let json = serde_json::to_vec(&response).ok()?;
        send.write_all(&json).await.ok()?;
        send.finish().ok()?;
        // The phone hangs up once it has read the answer.
        let _ = tokio::time::timeout(PAIR_LINGER, conn.closed()).await;
        Some(())
    };
    match tokio::time::timeout(shared.pair_timeout, exchange).await {
        Ok(Some(())) => conn.close(VarInt::from_u32(close::DONE), b""),
        _ => conn.close(VarInt::from_u32(close::BAD_REQUEST), b""),
    }
}

/// A phone lending its radio to one flow of the home (`radio::home`).
async fn serve_radio(shared: &Shared, conn: Connection) {
    let remote = conn.remote_id();
    let conn_id = conn.stable_id();
    let phone_id = {
        let now = shared.clock.now();
        let mut state = shared.lock();
        // The gate checked this a moment ago; the phone may have been
        // removed or demoted in between.
        let Some(phone) = Shared::admitted(&mut state, &remote, now) else {
            conn.close(VarInt::from_u32(close::NOT_PAIRED), b"");
            return;
        };
        if phone.role != PhoneRole::Admin {
            conn.close(VarInt::from_u32(close::NOT_ADMIN), b"");
            return;
        }
        // One lending per phone: a new one (the phone came back after a
        // blip) replaces the old.
        if let Some((_, old)) = state.lending.insert(remote, (conn_id, conn.clone())) {
            old.close(VarInt::from_u32(close::DONE), b"");
        }
        phone.id
    };
    // Cut off as soon as no path is on the home network any more.
    let at_home = tokio::spawn(keep_at_home(conn.clone(), shared.own.clone()));
    crate::radio::home::serve(&conn, phone_id, &shared.radios).await;
    at_home.abort();
    let mut state = shared.lock();
    if state
        .lending
        .get(&remote)
        .is_some_and(|(id, _)| *id == conn_id)
    {
        state.lending.remove(&remote);
    }
}

/// `away`: the connection came in on the home's endpoint for away.
async fn serve_api(shared: &Shared, conn: Connection, away: bool) {
    let remote = conn.remote_id();
    let conn_id = conn.stable_id();
    let (phone_id, guest_home_only, first_away) = {
        let now = shared.clock.now();
        let mut state = shared.lock();
        // The gate checked this a moment ago; the phone may have been
        // removed in between.
        let Some(phone) = Shared::admitted(&mut state, &remote, now) else {
            conn.close(VarInt::from_u32(close::NOT_PAIRED), b"");
            return;
        };
        let open = state.conns.entry(remote).or_default();
        if open.len() >= MAX_CONNS_PER_PHONE {
            conn.close(VarInt::from_u32(close::BUSY), b"");
            return;
        }
        open.push((conn_id, conn.clone()));
        // Memory only: the tick loop saves it, off this path.
        state.store.touch(&remote, now);
        // A phone let in by invitation is here: its invitation is done.
        if state.invites.connected(&remote) {
            shared.tell([]);
        }
        let first_away = (away && state.store.mark_used_away(&remote)).then(|| phone.clone());
        let guest_home_only = shared.guests_at_home_only(&phone);
        (phone.id, guest_home_only, first_away)
    };
    shared.emit(LinkEvent::PhonesChanged);
    // The admins hear the first time each phone uses the home from away.
    if let Some(phone) = first_away {
        shared.tell_hub(LinkEvent::UsedAway(phone));
    }
    // Where the home can be reached from away, so the phone can come back
    // from anywhere.
    tokio::spawn(away_endpoint::send_info(
        conn.clone(),
        shared.relays_info(),
        false,
    ));
    let at_home = (!away || guest_home_only)
        .then(|| tokio::spawn(keep_at_home(conn.clone(), shared.own.clone())));
    // The owner's real test: a line about this phone's path every 10 s,
    // until the connection ends (it is closed below), with its last line.
    if shared.measure {
        let own = shared.own.clone();
        let own: crate::measure::OwnAddrs =
            Arc::new(move || own.read().unwrap_or_else(PoisonError::into_inner).clone());
        tokio::spawn(crate::measure::follow(
            "home",
            if away { "away" } else { "home" },
            None,
            own,
            conn.clone(),
        ));
    }

    while let Ok((send, recv)) = conn.accept_bi().await {
        if recv.is_0rtt() {
            break;
        }
        let stream = PhoneStream::new(phone_id.clone(), ApiStream { recv, send }, away);
        // Nobody serving, or too many waiting: the stream is dropped,
        // which resets it for the phone.
        let _ = shared.streams.try_send(stream);
    }

    {
        let now = shared.clock.now();
        let mut state = shared.lock();
        if let Some(list) = state.conns.get_mut(&remote) {
            list.retain(|(id, _)| *id != conn_id);
            if list.is_empty() {
                state.conns.remove(&remote);
            }
        }
        state.store.touch(&remote, now);
    }
    if let Some(at_home) = at_home {
        at_home.abort();
    }
    conn.close(VarInt::from_u32(close::DONE), b"");
    shared.emit(LinkEvent::PhonesChanged);
}

/// Closes the window on time and ends guests' access at their end time,
/// even when nobody is looking at the panel.
async fn tick_loop(shared: Arc<Shared>) {
    let mut ticker = tokio::time::interval(TICK);
    loop {
        ticker.tick().await;
        let now = shared.clock.now();
        let mut guard = shared.lock();
        let state = &mut *guard;
        shared.advance(state, now);
        let mut changed = false;
        // Guests whose time is over leave the list and the file for good:
        // no later clock brings them back.
        for key in state.store.purge(now) {
            Shared::hang_up(state, &key);
            state.ended.remove(&key);
            changed = true;
        }
        // Guests who must wait (the clock cannot be trusted right now).
        let waiting = state.store.expired_keys(now);
        for key in &waiting {
            Shared::hang_up(state, key);
            changed |= state.ended.insert(*key);
        }
        let before = state.ended.len();
        state.ended.retain(|key| waiting.contains(key));
        changed |= state.ended.len() != before;
        // Last-seen times, the latest time seen, and any removal whose
        // save failed. At most one small write a minute when all is well.
        match state.store.flush(now) {
            Ok(()) => state.flush_failed = false,
            Err(err) => {
                if !state.flush_failed {
                    tracing::warn!("could not save the list of phones: {err}");
                }
                state.flush_failed = true;
            }
        }
        // The gate's copy follows the list, whatever changed it.
        shared.refresh_gate(state, now);
        // Invitations whose time is over, and their doors (each looks
        // again when told, announced or not).
        let open = state.invites.len();
        let ended = state.invites.sweep(now, shared.clock.monotonic());
        let swept = state.invites.len() != open;
        if let Err(err) = state.invites.flush(now) {
            tracing::debug!("could not save the invitations yet: {err}");
        }
        drop(guard);
        if swept {
            shared.tell(ended);
        }
        if changed {
            shared.emit(LinkEvent::PhonesChanged);
        }
    }
}

mod away_endpoint;
mod door;
mod invites;

use away_endpoint::AwayCtl;

// The phone's side of pairing (`PairRequest::encode`) is the `client`
// feature's.
#[cfg(all(test, feature = "client"))]
mod gate_tests;
#[cfg(all(test, feature = "client"))]
mod invite_tests;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// No code at all rather than one nobody can use: a home listening on
    /// every interface with nothing but this device's own addresses (no
    /// Wi-Fi or cable yet) offers no code; one with a home-network address
    /// does. A link bound to loopback on purpose (tests, the examples) is
    /// taken at its word.
    #[test]
    fn a_code_needs_an_address_a_phone_can_reach() {
        let addrs = |list: &[&str]| -> Vec<SocketAddr> {
            list.iter().map(|addr| addr.parse().unwrap()).collect()
        };
        assert!(!reachable_from_home_network(&[], true));
        assert!(!reachable_from_home_network(
            &addrs(&["127.0.0.1:4242", "[::1]:4242"]),
            true
        ));
        for reachable in ["192.168.1.20:4242", "[fd00::20]:4242", "10.0.2.15:4242"] {
            assert!(reachable_from_home_network(
                &addrs(&[reachable, "127.0.0.1:4242"]),
                true
            ));
        }
        assert!(reachable_from_home_network(
            &addrs(&["127.0.0.1:4242"]),
            false
        ));
    }

    #[test]
    fn one_source_cannot_hold_every_pending_slot() {
        let sources = Arc::new(Sources::default());
        let noisy = source_of(&"192.168.1.50:40000".parse().unwrap());
        // Another port of the same address is the same source.
        assert_eq!(noisy, source_of(&"192.168.1.50:40001".parse().unwrap()));
        let held: Vec<SourceSlot> = (0..MAX_PENDING_PER_SOURCE)
            .map(|_| sources.take(noisy).unwrap())
            .collect();
        assert!(sources.take(noisy).is_none(), "the noisy one waits");
        // Everyone else still gets in, and there is room left overall.
        let other = source_of(&"192.168.1.51:40000".parse().unwrap());
        assert!(sources.take(other).is_some());
        const { assert!(MAX_PENDING_PER_SOURCE * 4 <= MAX_PENDING) };
        // A finished handshake gives its slot back.
        drop(held);
        assert!(sources.take(noisy).is_some());
        assert!(sources.0.lock().unwrap().is_empty());
    }

    /// What iroh's network monitor reports is fed through a channel; the
    /// announcement follows every change without the home restarting.
    #[tokio::test]
    async fn the_announcement_follows_the_homes_addresses() {
        use crate::lookup::MemoryNetwork;

        let network = MemoryNetwork::new();
        let name = LookupSecret::generate().unwrap().name();
        let first: IpAddr = "192.168.1.20".parse().unwrap();
        let moved: IpAddr = "192.168.1.31".parse().unwrap();
        let v6: IpAddr = "fd00::31".parse().unwrap();
        let announcement: Arc<dyn Announcement> =
            Arc::from(network.announce(&name, 4000, &[first]).unwrap());
        let at = |ips: &[IpAddr]| -> Vec<SocketAddr> {
            ips.iter().map(|ip| SocketAddr::new(*ip, 4000)).collect()
        };
        assert_eq!(network.announced(&name), at(&[first]));

        let (ips, changes) = watch::channel(vec![first]);
        let wait_for = |want: Vec<SocketAddr>| {
            let network = network.clone();
            let name = name.clone();
            async move {
                for _ in 0..1000 {
                    if network.announced(&name) == want {
                        return;
                    }
                    tokio::task::yield_now().await;
                }
                panic!("announced {:?}, not {want:?}", network.announced(&name));
            }
        };
        let changing = async {
            // A new lease: the new address replaces the old one.
            ips.send_replace(vec![moved]);
            wait_for(at(&[moved])).await;
            // Cable out: nothing is announced.
            ips.send_replace(Vec::new());
            wait_for(Vec::new()).await;
            // Back, with IPv6 too.
            ips.send_replace(vec![moved, v6]);
            wait_for(at(&[moved, v6])).await;
            drop(ips);
        };
        tokio::join!(
            keep_announced(changes, Arc::downgrade(&announcement)),
            changing
        );

        announcement.stop().await;
        assert!(network.announced(&name).is_empty());
    }

    /// The gate sorts every sender before anything is done for it: IP
    /// senders by where they are, relayed ones by whether they are the
    /// home's phones, everything else dropped.
    #[test]
    fn the_gate_sorts_senders_before_anything_is_done_for_them() {
        let phone = iroh::SecretKey::generate().public();
        let stranger = iroh::SecretKey::generate().public();
        let url: iroh::RelayUrl = "https://relay.example.".parse().unwrap();
        let may_relay = |key: &EndpointId| *key == phone;
        let ip = |addr: &str| IncomingAddr::Ip(addr.parse().unwrap());

        assert_eq!(
            arrival(ip("192.168.1.20:4000"), may_relay),
            Arrival::Ip {
                addr: "192.168.1.20:4000".parse().unwrap(),
                home: true
            }
        );
        assert_eq!(
            arrival(ip("[fd00:1::2]:4000"), may_relay),
            Arrival::Ip {
                addr: "[fd00:1::2]:4000".parse().unwrap(),
                home: true
            }
        );
        for elsewhere in ["203.0.113.5:4000", "[2001:db8::10]:4000", "100.64.0.1:4000"] {
            assert_eq!(
                arrival(ip(elsewhere), may_relay),
                Arrival::Ip {
                    addr: elsewhere.parse().unwrap(),
                    home: false
                },
                "{elsewhere}"
            );
        }
        // A sender iroh could not place shows up as one of its own
        // addresses: never let through.
        assert_eq!(
            arrival(ip("[fd15:70a:510b:1::2a]:4000"), may_relay),
            Arrival::Ignored
        );
        let relayed = |endpoint_id| IncomingAddr::Relay {
            url: url.clone(),
            endpoint_id,
        };
        assert_eq!(arrival(relayed(phone), may_relay), Arrival::Relayed(phone));
        assert_eq!(arrival(relayed(stranger), may_relay), Arrival::Ignored);
    }

    /// Each pool is its own: senders off the home network and relayed
    /// phones fill theirs, and the home network still has all of its room.
    #[test]
    fn the_home_networks_room_is_its_own() {
        let pools = Pools::new();
        let mut held = Vec::new();
        // Distinct senders on the internet fill their pool...
        for n in 0..MAX_PENDING_INTERNET {
            let addr: SocketAddr = format!("203.0.113.{}:4000", n + 1).parse().unwrap();
            held.push(pools.ip(&addr, false).expect("room off the home network"));
        }
        let more: SocketAddr = "198.51.100.7:4000".parse().unwrap();
        assert!(
            pools.ip(&more, false).is_none(),
            "the internet's pool is full"
        );
        // ...and distinct relayed phones theirs.
        for _ in 0..MAX_PENDING_RELAYED {
            let key = iroh::SecretKey::generate().public();
            held.push(pools.relayed(key).expect("room through the relay"));
        }
        let key = iroh::SecretKey::generate().public();
        assert!(pools.relayed(key).is_none(), "the relayed pool is full");
        // The home network has every place it had before.
        for n in 0..MAX_PENDING {
            let addr: SocketAddr =
                format!("10.0.{}.{}:4000", n / MAX_PENDING_PER_SOURCE, n % 200 + 1)
                    .parse()
                    .unwrap();
            held.push(pools.ip(&addr, true).expect("the home network's room"));
        }
        let one_more: SocketAddr = "10.9.9.9:4000".parse().unwrap();
        assert!(pools.ip(&one_more, true).is_none());
        // Places come back when handshakes end.
        held.clear();
        assert!(pools.ip(&more, false).is_some());
        assert!(pools.relayed(key).is_some());
    }

    /// One phone's key through a relay holds a share of the relayed pool,
    /// not all of it.
    #[test]
    fn one_relayed_phone_cannot_hold_the_whole_pool() {
        let pools = Pools::new();
        let phone = iroh::SecretKey::generate().public();
        let held: Vec<Slot> = (0..MAX_PENDING_PER_KEY)
            .map(|_| pools.relayed(phone).unwrap())
            .collect();
        assert!(pools.relayed(phone).is_none());
        let other = iroh::SecretKey::generate().public();
        assert!(pools.relayed(other).is_some());
        const { assert!(MAX_PENDING_PER_KEY * 4 <= MAX_PENDING_RELAYED) };
        drop(held);
        assert!(pools.relayed(phone).is_some());
    }

    /// The gate's copy lets a key through only while it is listed, and a
    /// guest only until its end time, whatever the copy's age.
    #[test]
    fn a_guests_end_time_counts_at_once() {
        let now: Timestamp = "2026-01-01T12:00:00Z".parse().unwrap();
        let later: Timestamp = "2026-01-01T12:00:01Z".parse().unwrap();
        assert!(!relayable(None, now), "not listed");
        assert!(relayable(Some(None), now), "a member");
        assert!(relayable(Some(Some(later)), now), "a guest before its end");
        assert!(!relayable(Some(Some(now)), now), "a guest at its end");
        assert!(!relayable(Some(Some(now)), later), "a guest after its end");
    }

    /// Off the home network, pairing is refused the same way whether a
    /// window is open or not: the answer tells nothing about the panel.
    #[test]
    fn pairing_says_where_before_whether() {
        assert_eq!(may_pair(false, false), Err(PairRefusal::NotDirect));
        assert_eq!(may_pair(false, true), Err(PairRefusal::NotDirect));
        assert_eq!(may_pair(true, false), Err(PairRefusal::WindowClosed));
        assert_eq!(may_pair(true, true), Ok(()));
        assert_eq!(PairRefusal::NotDirect.code(), close::NOT_DIRECT);
        assert_eq!(PairRefusal::WindowClosed.code(), close::WINDOW_CLOSED);
    }

    /// A radio is lent only on the home's endpoint, on a direct path on the
    /// home network, by an admin's phone; where it comes from is said
    /// before who may.
    #[test]
    fn only_an_admin_at_home_lends_a_radio() {
        assert_eq!(may_lend(true, PhoneRole::Admin, true), Ok(()));
        for role in [PhoneRole::Member, PhoneRole::Guest] {
            assert_eq!(may_lend(true, role, true), Err(close::NOT_ADMIN));
        }
        for role in [PhoneRole::Admin, PhoneRole::Member, PhoneRole::Guest] {
            assert_eq!(may_lend(false, role, true), Err(close::HOME_ONLY), "away");
            assert_eq!(
                may_lend(true, role, false),
                Err(close::HOME_ONLY),
                "relayed"
            );
        }
    }

    /// The hook's address rule: at least one path, every one an IP address
    /// of the home network; a relay, the internet or iroh's own addresses
    /// fail it.
    #[test]
    fn only_paths_on_the_home_network_pass() {
        let ip = |addr: &str| TransportAddr::Ip(addr.parse().unwrap());
        let relay = TransportAddr::Relay("https://relay.example.".parse().unwrap());
        assert!(all_on_home_network([ip("192.168.1.20:4000")]));
        assert!(all_on_home_network([
            ip("127.0.0.1:4000"),
            ip("[fe80::1]:4000")
        ]));
        assert!(!all_on_home_network([]));
        assert!(!all_on_home_network([relay.clone()]));
        assert!(!all_on_home_network([ip("192.168.1.20:4000"), relay]));
        assert!(!all_on_home_network([ip("203.0.113.5:4000")]));
        assert!(!all_on_home_network([ip("[fd15:70a:510b:1::2a]:4000")]));
    }

    /// A guest kept at home may use paths on the home network, including a
    /// global IPv6 address in the home's own /64; nothing else.
    #[test]
    fn a_guest_at_home_keeps_to_the_home_network() {
        let own: Vec<IpAddr> = ["192.168.1.10", "2001:db8:aa:bb::10", "::1"]
            .iter()
            .map(|ip| ip.parse().unwrap())
            .collect();
        let ip = |addr: &str| TransportAddr::Ip(addr.parse().unwrap());
        assert!(on_this_home_network(&ip("192.168.1.30:4000"), &own));
        assert!(on_this_home_network(&ip("[fe80::3]:4000"), &own));
        assert!(on_this_home_network(&ip("[2001:db8:aa:bb::30]:4000"), &own));
        assert!(!on_this_home_network(
            &ip("[2001:db8:aa:cc::30]:4000"),
            &own
        ));
        assert!(!on_this_home_network(&ip("203.0.113.5:4000"), &own));
        assert!(!on_this_home_network(
            &ip("[fd15:70a:510b:1::2a]:4000"),
            &own
        ));
        // This device's loopback is no prefix of the home's.
        assert!(!on_this_home_network(&ip("[::2]:4000"), &own));
        let relay = TransportAddr::Relay("https://relay.example.".parse().unwrap());
        assert!(!on_this_home_network(&relay, &own));
    }

    /// The home's endpoint is for the home network only, whoever the phone
    /// is: one that reaches it from the internet would count as at home.
    /// From away, the other endpoint: everyone paired, guests kept at home
    /// excepted.
    #[test]
    fn the_home_endpoint_is_for_the_home_network_only() {
        for guest_home_only in [false, true] {
            assert!(may_use(true, guest_home_only, true));
            assert!(!may_use(true, guest_home_only, false));
        }
        assert!(may_use(false, false, false));
        assert!(may_use(false, false, true));
        assert!(!may_use(false, true, false));
        assert!(may_use(false, true, true));
    }

    /// A guest is at home while one path is: paths elsewhere next to it do
    /// not cut it off (iroh tries every address it knows, a relay too);
    /// once none is left at home, it is away.
    #[test]
    fn a_guest_is_at_home_while_one_path_is() {
        let own: Vec<IpAddr> = vec!["192.168.1.10".parse().unwrap()];
        let ip = |addr: &str| TransportAddr::Ip(addr.parse().unwrap());
        let relay = TransportAddr::Relay("https://relay.example.".parse().unwrap());
        assert!(at_home([ip("192.168.1.30:4000")], &own));
        assert!(at_home(
            [
                ip("192.168.1.30:4000"),
                relay.clone(),
                ip("[2001:db8:cc::30]:4000")
            ],
            &own
        ));
        assert!(!at_home([relay, ip("203.0.113.5:4000")], &own));
        assert!(!at_home([], &own));
    }

    #[test]
    fn an_ipv6_device_is_one_source_whatever_address_it_picks() {
        let a = source_of(&"[fd00:1:2:3::10]:4000".parse().unwrap());
        let b = source_of(&"[fd00:1:2:3:ffff:ffff:ffff:1]:4000".parse().unwrap());
        let other_net = source_of(&"[fd00:1:2:4::10]:4000".parse().unwrap());
        assert_eq!(a, b);
        assert_ne!(a, other_net);
        // An IPv4 address spelled as IPv6 is the same source as itself.
        assert_eq!(
            source_of(&"[::ffff:192.168.1.50]:4000".parse().unwrap()),
            source_of(&"192.168.1.50:4000".parse().unwrap())
        );
    }
}
