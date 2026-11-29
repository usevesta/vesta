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

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use iroh::endpoint::{
    AfterHandshakeOutcome, Builder, Connection, EndpointHooks, Incoming, IncomingAddr,
    QuicTransportConfig, RecvStream, SendStream, VarInt, presets,
};
use iroh::{Endpoint, EndpointId, RelayMode, TransportAddr, Watcher};
use jiff::Timestamp;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Semaphore, broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use vesta_core::pairing::{
    LinkError, LinkEvent, PairingGrant, PairingTicket, Phone, PhoneLink, PhoneRole, PhoneStream,
};

use crate::lookup::{Announcement, Announcer, LookupSecret};
use crate::payload::{DEFAULT_PAIRING_DOMAIN, MAX_ADDR_HINTS, PairingPayload, is_home_network};
use crate::store::{
    LINK_FILE, PhoneStore, RenameError, StoreError, load_link_port, load_or_create_identity,
    load_or_create_lookup_secret, save_link_port,
};
use crate::window::{Moment, OpenError, OsSecrets, Pairing, Presented, WindowView};
use crate::wire::{ALPN_API, ALPN_PAIR, MAX_REQUEST_BYTES, PairRequest, PairResponse, close};

/// A whole "Add a phone" exchange must finish within this time.
const PAIR_TIMEOUT: Duration = Duration::from_secs(10);
/// After answering, how long the home waits for the phone to hang up.
const PAIR_LINGER: Duration = Duration::from_secs(5);
/// A handshake that has not finished by then is dropped.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Handshakes and pairing exchanges in progress at once; more are refused
/// before any cryptography is done for them.
const MAX_PENDING: usize = 64;
/// ...and how many of those one source address (one IPv4 address, one
/// IPv6 /64) may hold, so one device cannot use them all up.
const MAX_PENDING_PER_SOURCE: usize = 8;
/// Open connections per phone.
const MAX_CONNS_PER_PHONE: usize = 4;
/// Streams a phone may have open at once on one connection: one per
/// HTTP connection its app's proxy forwards (a WebView keeps about six,
/// plus the WebSocket). More wait on the phone's side until one ends.
const MAX_STREAMS_PER_CONN: u32 = 16;
/// API streams waiting for the Hub to serve them.
const STREAM_BACKLOG: usize = 64;
/// How often the window and guests' end times are checked without anyone
/// asking.
const TICK: Duration = Duration::from_millis(500);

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
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LinkHostError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("could not start listening for phones: {0}")]
    Bind(String),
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
    /// Guests whose end was already announced.
    ended: HashSet<EndpointId>,
    /// Keys removed in this run. The gate checks this first, so a removal
    /// holds even while the list of phones cannot be saved.
    denied: HashSet<EndpointId>,
    /// The last periodic save failed (logged once, not twice a second).
    flush_failed: bool,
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
    /// Given to every phone that joins; never logged.
    lookup: LookupSecret,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn emit(&self, event: LinkEvent) {
        // Nobody listening is fine.
        let _ = self.events.send(event);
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
    }
}

/// Decides right after the TLS handshake, when the remote key and the
/// protocol are known and before any stream exists.
#[derive(Clone)]
struct Gate(Arc<Shared>);

impl std::fmt::Debug for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Gate")
    }
}

impl EndpointHooks for Gate {
    async fn after_handshake<'a>(&'a self, conn: &'a Connection) -> AfterHandshakeOutcome {
        let shared = &self.0;
        let remote = conn.remote_id();
        let now = shared.clock.now();
        let mut state = shared.lock();

        // No shared limit of any kind here: whatever one stranger does
        // must not keep a real phone out (`pairing.md`, "cannot block
        // pairing"). What strangers can cost is bounded before the
        // handshake, per source address (`accept_loop`).
        if conn.alpn() == ALPN_PAIR {
            shared.advance(&mut state, now);
            if !state.pairing.is_open() {
                return reject(close::WINDOW_CLOSED);
            }
            if !from_home_network(conn) {
                return reject(close::NOT_DIRECT);
            }
            AfterHandshakeOutcome::Accept
        } else if conn.alpn() == ALPN_API && Shared::admitted(&mut state, &remote, now).is_some() {
            AfterHandshakeOutcome::Accept
        } else {
            reject(close::NOT_PAIRED)
        }
    }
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
    let paths = conn.paths();
    let mut any = false;
    for path in paths.iter() {
        match path.remote_addr() {
            TransportAddr::Ip(addr) if is_home_network(addr.ip()) => any = true,
            _ => return false,
        }
    }
    any
}

/// The home's side of the link. Keep it alive for as long as phones should
/// reach the home; dropping it stops listening.
pub struct LinkHost {
    shared: Arc<Shared>,
    endpoint: Endpoint,
    pairing_domain: String,
    /// Listens on every interface (the default), not on one address given
    /// in [`LinkOptions::bind`].
    everywhere: bool,
    streams: Mutex<Option<mpsc::Receiver<PhoneStream>>>,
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
    // Only addresses of the home network (or this device): a public
    // address in the code would invite pairing from outside.
    addrs.retain(|a| {
        is_home_network(a.ip())
            // Link-local IPv6 needs a zone the link cannot carry.
            && !matches!(a.ip(), IpAddr::V6(ip) if ip.is_unicast_link_local())
    });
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

/// Counts handshakes in progress per source; gives the slot back on drop.
#[derive(Default)]
struct Sources(Mutex<HashMap<Source, usize>>);

struct SourceSlot {
    sources: Arc<Sources>,
    source: Source,
}

impl Sources {
    fn take(self: &Arc<Self>, source: Source) -> Option<SourceSlot> {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let count = map.entry(source).or_insert(0);
        if *count >= MAX_PENDING_PER_SOURCE {
            return None;
        }
        *count += 1;
        Some(SourceSlot {
            sources: self.clone(),
            source,
        })
    }
}

impl Drop for SourceSlot {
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
        } = options;
        let dir = data_dir.clone();
        let (secret_key, store, last_port, lookup) = tokio::task::spawn_blocking(move || {
            let key = load_or_create_identity(&dir)?;
            let store = PhoneStore::open(&dir)?;
            let lookup = load_or_create_lookup_secret(&dir)?;
            // Only needed when the caller leaves the address to us.
            let last_port = match bind {
                Some(_) => Ok(None),
                None => load_link_port(&dir),
            };
            Ok::<_, StoreError>((key, store, last_port, lookup))
        })
        .await
        .map_err(|err| LinkHostError::Bind(err.to_string()))??;

        let (events, _) = broadcast::channel(64);
        let (streams_tx, streams_rx) = mpsc::channel(STREAM_BACKLOG);
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                store,
                pairing: Pairing::new(),
                conns: HashMap::new(),
                ended: HashSet::new(),
                denied: HashSet::new(),
                flush_failed: false,
            }),
            events,
            clock,
            home_name: Mutex::new(home_name),
            pair_timeout,
            streams: streams_tx,
            lookup,
        });

        // `Minimal`: no address lookup service at all, so nothing is
        // published or resolved. Relays are off explicitly as well.
        let builder = || {
            Endpoint::builder(presets::Minimal)
                .secret_key(secret_key.clone())
                .relay_mode(RelayMode::Disabled)
                .clear_address_lookup()
                .alpns(vec![ALPN_PAIR.to_vec(), ALPN_API.to_vec()])
                .transport_config(
                    QuicTransportConfig::builder()
                        .max_concurrent_bidi_streams(VarInt::from_u32(MAX_STREAMS_PER_CONN))
                        // Phones never open one-way streams.
                        .max_concurrent_uni_streams(VarInt::from_u32(0))
                        .build(),
                )
                .hooks(Gate(shared.clone()))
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
        let mut tasks = vec![
            tokio::spawn(accept_loop(endpoint.clone(), shared.clone())),
            tokio::spawn(tick_loop(shared.clone())),
        ];
        let announcement = announcer.and_then(|announcer| {
            let (announcement, follow) = announce(&endpoint, &shared.lookup, announcer.as_ref())?;
            tasks.push(follow);
            Some(announcement)
        });
        Ok(Self {
            shared,
            endpoint,
            pairing_domain,
            everywhere,
            streams: Mutex::new(Some(streams_rx)),
            announcement: Mutex::new(announcement),
            tasks,
        })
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
        let saved = state.store.remove(id);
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

    fn subscribe(&self) -> broadcast::Receiver<LinkEvent> {
        self.shared.events.subscribe()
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
}

async fn accept_loop(endpoint: Endpoint, shared: Arc<Shared>) {
    let pending = Arc::new(Semaphore::new(MAX_PENDING));
    let sources = Arc::new(Sources::default());
    while let Some(incoming) = endpoint.accept().await {
        // First make the sender prove it receives at its address (a QUIC
        // Retry): no state is kept for it, and a forged source address
        // never gets past this.
        if !incoming.remote_addr_validated() {
            if let Err(err) = incoming.retry() {
                err.into_incoming().refuse();
            }
            continue;
        }
        // Then bound what one source can hold, so stalled handshakes from
        // one device never use up everyone's room.
        let IncomingAddr::Ip(addr) = incoming.remote_addr() else {
            incoming.refuse();
            continue;
        };
        let Some(slot) = sources.take(source_of(&addr)) else {
            incoming.refuse();
            continue;
        };
        let Ok(permit) = pending.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let shared = shared.clone();
        tokio::spawn(async move {
            let Some(conn) = handshake(incoming).await else {
                return;
            };
            if conn.alpn() == ALPN_PAIR {
                serve_pair(&shared, &conn).await;
                drop((permit, slot));
            } else {
                // A paired phone's connection is long-lived: it does not
                // count as pending.
                drop((permit, slot));
                serve_api(&shared, conn).await;
            }
        });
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

async fn serve_api(shared: &Shared, conn: Connection) {
    let remote = conn.remote_id();
    let conn_id = conn.stable_id();
    let phone_id = {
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
        phone.id
    };
    shared.emit(LinkEvent::PhonesChanged);

    while let Ok((send, recv)) = conn.accept_bi().await {
        if recv.is_0rtt() {
            break;
        }
        let stream = PhoneStream::new(phone_id.clone(), ApiStream { recv, send });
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
        if changed {
            shared.emit(LinkEvent::PhonesChanged);
        }
    }
}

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
