//! A phone's side: joining a home from the link in the QR code, and
//! connecting to it afterwards.
//!
//! The phone makes a new key for every home, talks only to the home key
//! printed in the QR code, and never sends its private key anywhere.
//!
//! Where the key rests is behind [`KeyStore`]. Two implementations live
//! here: [`FileKeyStore`] (a `0600` file per home: the fallback
//! `pairing.md` allows where there is no OS keystore, e.g. headless Linux)
//! and [`SealedFileKeyStore`] (a file per home sealed by a [`KeySealer`],
//! whose own key the OS keystore holds and never lets out: the Android
//! app's Keystore). Stores that keep the key in the OS keystore itself
//! (the macOS keychain) are the app's (`apps/tauri`).

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use iroh::endpoint::{
    Connection, ConnectionError, NetReportConfig, QuicTransportConfig, RecvStream, SendStream,
    VarInt, presets,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey, TransportAddr};
use jiff::Timestamp;
use vesta_core::pairing::PhoneRole;

use crate::RandomError;
use crate::away::{RelayList, is_global};
use crate::lookup::LookupSecret;
use crate::payload::{PairingPayload, PayloadError, is_home_network};
use crate::wire::{
    ALPN_API, ALPN_PAIR, LinkInfo, MAX_INFO_BYTES, MAX_RESPONSE_BYTES, PairRequest, PairResponse,
    close,
};

pub mod invitation;

/// Longest home name this phone shows; a longer one from the home is cut.
/// The home's own limit.
pub const MAX_HOME_NAME_CHARS: usize = vesta_core::MAX_HOME_NAME_CHARS;

/// How long the phone waits for the home at each step (see
/// [`connect_within`] for a different wait).
pub const STEP_TIMEOUT: Duration = Duration::from_secs(10);

/// What the app stores about a home after joining it. The phone's key is
/// not in here: it goes to the [`KeyStore`]. The one secret kept here is
/// the home's lookup secret (`pairing.md`, "Data at rest"), which opens
/// nothing: it only lets this phone recognise the home's name on the home
/// network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    /// The home's public key: its address, and the only key this phone
    /// ever connects to for this home.
    pub hub: EndpointId,
    /// Opaque name of the home, stable if its key ever changes.
    pub home_id: String,
    /// What to call it on screen.
    pub home_name: String,
    pub role: PhoneRole,
    /// Guests: when access ends.
    pub expires_at: Option<Timestamp>,
    /// Where the home answered last (from the QR code at first).
    pub addrs: Vec<SocketAddr>,
    /// What the home's name on the home network is derived from, to find
    /// it when its addresses stop working. `None` only for homes joined
    /// before homes carried one (`homes.json` version 1): those are never
    /// looked up.
    pub lookup: Option<LookupSecret>,
    /// The home's relays, the one it was on first, to reach it away from
    /// home (`away-from-home.md`). `None`: the home never said (an older
    /// home, or an entry from before); empty: it cannot be reached away
    /// from home now (an admin switched it off).
    pub relays: Option<RelayList>,
}

/// The result of [`pair`]: the home, and this phone's key for it.
pub struct Joined {
    pub home: Home,
    /// This phone's private key for this home only. Hand it to a
    /// [`KeyStore`] and drop it.
    pub key: SecretKey,
}

impl fmt::Debug for Joined {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Joined")
            .field("home", &self.home)
            .field("key", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PairError {
    #[error(transparent)]
    Link(#[from] PayloadError),
    /// "Someone else used this code".
    #[error("someone else used this code")]
    AlreadyUsed,
    /// Wrong or expired code: scan the one on the panel now.
    #[error("this code is not valid any more")]
    Refused,
    /// The "Add a phone" screen is not open on the panel.
    #[error("the home is not adding phones right now")]
    WindowClosed,
    /// Pairing only works on the home network.
    #[error("adding a phone only works at home")]
    NotDirect,
    #[error("the home is busy; try again in a moment")]
    Busy,
    /// The home did not answer (not on the home network?).
    #[error("could not reach the home")]
    Unreachable,
    #[error("the home answered something this version does not understand")]
    Protocol,
    #[error(transparent)]
    Random(#[from] RandomError),
}

/// How the phone's endpoint is made. The default is right for apps; tests
/// bind to loopback.
#[derive(Debug, Clone, Default)]
pub struct ClientOptions {
    /// Local address to bind. `None`: any interface, any port.
    pub bind: Option<SocketAddr>,
    /// Tests only: the relay map the plan-B endpoint uses instead of the
    /// home's list (iroh's relay for tests, with its own port for address
    /// discovery), trusted without checking its self-signed certificate.
    #[cfg(test)]
    pub(crate) test_relays: Option<iroh::RelayMap>,
}

/// Joins the home in `link` (the text of the QR code) and returns what the
/// app must store. A new key is made for this home; if anything fails it
/// is simply dropped.
///
/// The home keeps the phone as soon as it accepts the request: there is no
/// later step in which the phone could withdraw. An app that may fail to
/// keep the key (an OS keystore) uses [`prepare`] and [`pair_prepared`]
/// instead and keeps the key in between, before the home hears of it.
pub async fn pair(
    link: &str,
    suggested_name: &str,
    options: &ClientOptions,
) -> Result<Joined, PairError> {
    pair_prepared(prepare(link)?, suggested_name, options).await
}

/// A pairing link read, and this phone's new key for that home, before the
/// home is asked anything ([`prepare`]).
pub struct Pending {
    payload: PairingPayload,
    key: SecretKey,
}

impl fmt::Debug for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pending")
            .field("hub", &self.payload.hub)
            .finish_non_exhaustive()
    }
}

impl Pending {
    /// The home's public key, from the code.
    pub fn hub(&self) -> EndpointId {
        self.payload.hub
    }

    /// This phone's new key for that home: keep it before
    /// [`pair_prepared`] asks the home to accept it.
    pub fn key(&self) -> &SecretKey {
        &self.key
    }
}

/// Reads the link in the code and makes this phone's key for that home,
/// without talking to it. A link that is not a VESTA code, or that points
/// nowhere on a home network, fails here.
pub fn prepare(link: &str) -> Result<Pending, PairError> {
    let mut payload = PairingPayload::from_link(link)?;
    // Only addresses of a home network are ever dialled or remembered: a
    // code that points somewhere on the internet is not a home.
    payload.addrs.retain(|addr| is_home_network(addr.ip()));
    if payload.addrs.is_empty() {
        return Err(PairError::NotDirect);
    }
    let key = crate::new_secret_key()?;
    Ok(Pending { payload, key })
}

/// Asks the home in `pending` to accept this phone with its key. Once this
/// returns [`Joined`], the home lists the phone.
pub async fn pair_prepared(
    pending: Pending,
    suggested_name: &str,
    options: &ClientOptions,
) -> Result<Joined, PairError> {
    let Pending { payload, key } = pending;
    let endpoint = endpoint(key.clone(), options)
        .await
        .map_err(|_| PairError::Unreachable)?;
    let result = pair_on(&endpoint, &payload, suggested_name, STEP_TIMEOUT).await;
    endpoint.close().await;
    let (home_id, home_name, role, expires_at, lookup, relays) = result?;
    // Read leniently: what this phone cannot use is dropped, never a
    // reason to fail the pairing the home has already accepted.
    let relays = relays.map(|relays| RelayList::received(&relays, on_loopback(&payload.addrs)));
    Ok(Joined {
        home: Home {
            hub: payload.hub,
            home_id,
            // Shown on this phone ("This phone was removed from (name)"):
            // whatever the other side sent, nothing invisible or endless.
            // Empty when nothing is left; the app shows its own word then.
            home_name: vesta_core::clean_name(&home_name, MAX_HOME_NAME_CHARS).unwrap_or_default(),
            role,
            expires_at,
            addrs: payload.addrs,
            lookup: Some(lookup),
            relays,
        },
        key,
    })
}

/// What a home says when this phone joins it.
type Paired = (
    String,
    String,
    PhoneRole,
    Option<Timestamp>,
    LookupSecret,
    Option<Vec<String>>,
);

async fn pair_on(
    endpoint: &Endpoint,
    payload: &PairingPayload,
    suggested_name: &str,
    timeout: Duration,
) -> Result<Paired, PairError> {
    // Only the key from the QR code: iroh's TLS refuses any other.
    let addr = hub_addr(payload.hub, &payload.addrs);
    let conn = step(timeout, endpoint.connect(addr, ALPN_PAIR))
        .await?
        .map_err(|_| PairError::Unreachable)?;

    let request = PairRequest {
        secret: payload.secret.clone(),
        suggested_name: suggested_name.to_owned(),
    }
    .encode();
    let exchange = async {
        let (mut send, mut recv) = conn.open_bi().await.ok()?;
        send.write_all(&request).await.ok()?;
        send.finish().ok()?;
        recv.read_to_end(MAX_RESPONSE_BYTES).await.ok()
    };
    let Some(bytes) = step(timeout, exchange).await? else {
        // The home hung up: its close code says why.
        let reason = step(timeout, conn.closed()).await?;
        return Err(match close_code(&reason) {
            Some(close::WINDOW_CLOSED) => PairError::WindowClosed,
            Some(close::NOT_DIRECT) => PairError::NotDirect,
            Some(close::BUSY) => PairError::Busy,
            Some(_) => PairError::Protocol,
            None => PairError::Unreachable,
        });
    };
    conn.close(VarInt::from_u32(close::DONE), b"");

    // A home of an older version sends no lookup secret: refused here as
    // something this version does not understand.
    match serde_json::from_slice(&bytes).map_err(|_| PairError::Protocol)? {
        PairResponse::Paired {
            home_id,
            home_name,
            role,
            expires_at,
            lookup,
            relays,
        } => Ok((home_id, home_name, role, expires_at, lookup, relays)),
        PairResponse::AlreadyUsed => Err(PairError::AlreadyUsed),
        PairResponse::Refused => Err(PairError::Refused),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectError {
    /// "This phone was removed from (home name)" (or its time as a guest
    /// ended).
    #[error("this phone is not part of the home any more")]
    NotPaired,
    #[error("the home is busy; try again in a moment")]
    Busy,
    #[error("could not reach the home")]
    Unreachable,
}

/// An open connection to a home, on `vesta/api/1`. Made per home and only
/// while needed.
#[derive(Debug)]
pub struct HomeConnection {
    endpoint: Endpoint,
    conn: Connection,
    /// Plan B: made through the home's relays, on an endpoint that outlives
    /// it (the proxy's, kept while the phone is away). Otherwise the
    /// connection owns its endpoint.
    through_relay: bool,
}

impl Drop for HomeConnection {
    /// A connection made at home owns its endpoint: closed in the
    /// background when the connection is dropped without [`close`]
    /// (it ended, or the task holding it was ended), never aborted.
    ///
    /// [`close`]: HomeConnection::close
    fn drop(&mut self) {
        if !self.through_relay
            && !self.endpoint.is_closed()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let endpoint = self.endpoint.clone();
            runtime.spawn(async move { endpoint.close().await });
        }
    }
}

impl HomeConnection {
    /// Opens one stream: one proxied HTTP connection travels on it.
    pub async fn open_stream(&self) -> Result<(SendStream, RecvStream), ConnectError> {
        match self.conn.open_bi().await {
            Ok(streams) => Ok(streams),
            Err(err) => Err(connect_error(&err)),
        }
    }

    /// The next thing the home says about itself on this connection
    /// ([`LinkInfo`]: where it can be reached away from home). `None` once
    /// the connection is gone. Anything unreadable, or slower than a few
    /// seconds to arrive, is skipped.
    pub(crate) async fn next_info(&self) -> Option<LinkInfo> {
        loop {
            let mut stream = self.conn.accept_uni().await.ok()?;
            let read =
                tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(MAX_INFO_BYTES))
                    .await;
            let Ok(Ok(bytes)) = read else {
                continue;
            };
            if let Ok(info) = serde_json::from_slice(&bytes) {
                return Some(info);
            }
        }
    }

    /// Resolves when the connection ends, with why.
    pub async fn closed(&self) -> ConnectError {
        connect_error(&self.conn.closed().await)
    }

    /// [`HomeConnection::closed`], and whether the home said it can no
    /// longer be reached away from home (an admin switched it off).
    pub(crate) async fn ended(&self) -> (ConnectError, bool) {
        let reason = self.conn.closed().await;
        let away_off = close_code(&reason) == Some(close::AWAY_OFF);
        (connect_error(&reason), away_off)
    }

    /// The home closed this connection saying it can no longer be reached
    /// away from home.
    pub(crate) fn switched_off(&self) -> bool {
        self.conn
            .close_reason()
            .is_some_and(|reason| close_code(&reason) == Some(close::AWAY_OFF))
    }

    /// Where the home answers on this connection: worth remembering for
    /// the next one. The path in use first (the cache is tried in this
    /// order), home-network addresses only, as everywhere else.
    pub fn remote_addrs(&self) -> Vec<SocketAddr> {
        let mut addrs = Vec::new();
        let paths = self.conn.paths();
        let mut paths: Vec<_> = paths.iter().collect();
        paths.sort_by_key(|path| !path.is_selected());
        for path in paths {
            if let TransportAddr::Ip(addr) = path.remote_addr()
                && is_home_network(addr.ip())
                && !addrs.contains(addr)
            {
                addrs.push(*addr);
            }
        }
        addrs
    }

    pub async fn close(&self) {
        self.conn.close(VarInt::from_u32(close::DONE), b"");
        if !self.through_relay {
            self.endpoint.close().await;
        }
    }

    /// The system says the network changed: iroh looks at its paths again.
    pub(crate) async fn network_change(&self) {
        self.endpoint.network_change().await;
    }

    /// This phone's own IP addresses for the endpoint of this connection.
    pub(crate) fn own_ips(&self) -> Vec<IpAddr> {
        self.endpoint
            .addr()
            .ip_addrs()
            .map(|addr| addr.ip())
            .collect()
    }

    /// Made through the home's relays (plan B), not on the home network.
    pub(crate) fn through_relay(&self) -> bool {
        self.through_relay
    }

    /// The endpoint the connection was made on.
    pub(crate) fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// The path in use goes through a relay right now ("the long way").
    pub(crate) fn on_relay_path(&self) -> bool {
        self.conn
            .paths()
            .iter()
            .any(|path| path.is_selected() && path.is_relay())
    }

    pub(crate) fn connection(&self) -> &Connection {
        &self.conn
    }
}

/// The phone's endpoint for plan B, one per home while the phone is away:
/// its key for that home, the home's relays alone (its own home relay is
/// one of them, so no other relay learns its key), no address lookup, no
/// TLS session tickets (nothing can go as early data), no captive-portal
/// check, and relay names resolved by the system's resolver only, keeping
/// only global addresses (a home cannot point the phone inside a network
/// by a name either).
pub(crate) async fn away_endpoint(
    key: SecretKey,
    relays: &RelayList,
    options: &ClientOptions,
) -> Result<Endpoint, String> {
    #[cfg(test)]
    let test = crate::relays_for_tests(options.test_relays.as_ref());
    #[cfg(not(test))]
    let test = crate::relays_for_tests(None);
    let map = test.clone().unwrap_or_else(|| relays.relay_map());
    let system = iroh::dns::DnsResolver::builder()
        .with_system_defaults()
        .with_fallback_mode(iroh::dns::FallbackMode::Never)
        .build();
    let mut report = NetReportConfig::default();
    report.captive_portal_check = false;
    let mut builder = Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .relay_mode(RelayMode::Custom(map))
        .dns_resolver(iroh::dns::DnsResolver::custom(GlobalOnly(system)))
        .net_report_config(report)
        .max_tls_tickets(0)
        .clear_address_lookup()
        .transport_config(
            QuicTransportConfig::builder()
                .max_concurrent_uni_streams(VarInt::from_u32(2))
                .build(),
        );
    builder = crate::trusting_test_relay(builder, test.is_some());
    if let Some(addr) = options.bind {
        builder = builder
            .clear_ip_transports()
            .bind_addr(addr)
            .map_err(|err| err.to_string())?;
    }
    builder.bind().await.map_err(|err| err.to_string())
}

/// Connects to `home` through `relays` from the plan-B `endpoint`. The
/// wait for a refusal grows with the round trip, since a relay adds to it.
pub(crate) async fn connect_through(
    endpoint: &Endpoint,
    home: &Home,
    relays: &[RelayUrl],
    timeout: Duration,
) -> Result<HomeConnection, ConnectError> {
    if relays.is_empty() {
        return Err(ConnectError::Unreachable);
    }
    let addr = EndpointAddr::from_parts(home.hub, relays.iter().cloned().map(TransportAddr::Relay));
    let conn = match tokio::time::timeout(timeout, endpoint.connect(addr, ALPN_API)).await {
        Ok(Ok(conn)) => conn,
        _ => return Err(ConnectError::Unreachable),
    };
    let rtt = conn
        .paths()
        .iter()
        .find(|path| path.is_selected())
        .map(|path| path.rtt())
        .unwrap_or_default();
    if let Ok(reason) = tokio::time::timeout(refusal_wait(rtt), conn.closed()).await {
        return Err(connect_error(&reason));
    }
    Ok(HomeConnection {
        endpoint: endpoint.clone(),
        conn,
        through_relay: true,
    })
}

/// How long to wait for a refusal after connecting: 300 ms on the home
/// network, three round trips through a relay, never more than 3 s.
pub(crate) fn refusal_wait(rtt: Duration) -> Duration {
    (rtt * 3).clamp(Duration::from_millis(300), Duration::from_secs(3))
}

/// A resolver that keeps only global addresses: a relay's name that
/// resolves inside a network is as good as no answer.
#[derive(Debug, Clone)]
struct GlobalOnly(iroh::dns::DnsResolver);

/// How long one lookup through [`GlobalOnly`] may take.
const DNS_TIMEOUT: Duration = Duration::from_secs(5);

type DnsAnswer<T> = std::pin::Pin<
    Box<dyn Future<Output = Result<iroh::dns::BoxIter<T>, iroh::dns::DnsError>> + Send + 'static>,
>;

impl iroh::dns::Resolver for GlobalOnly {
    fn lookup_ipv4(&self, host: String) -> DnsAnswer<std::net::Ipv4Addr> {
        let inner = self.0.clone();
        Box::pin(async move {
            let found = inner.lookup_ipv4(host, DNS_TIMEOUT).await?;
            let kept: Vec<std::net::Ipv4Addr> = found
                .filter_map(|ip| match ip {
                    IpAddr::V4(ip) if is_global(IpAddr::V4(ip)) => Some(ip),
                    _ => None,
                })
                .collect();
            Ok(Box::new(kept.into_iter()) as iroh::dns::BoxIter<_>)
        })
    }

    fn lookup_ipv6(&self, host: String) -> DnsAnswer<std::net::Ipv6Addr> {
        let inner = self.0.clone();
        Box::pin(async move {
            let found = inner.lookup_ipv6(host, DNS_TIMEOUT).await?;
            let kept: Vec<std::net::Ipv6Addr> = found
                .filter_map(|ip| match ip {
                    IpAddr::V6(ip) if is_global(IpAddr::V6(ip)) => Some(ip),
                    _ => None,
                })
                .collect();
            Ok(Box::new(kept.into_iter()) as iroh::dns::BoxIter<_>)
        })
    }

    fn lookup_txt(&self, host: String) -> DnsAnswer<iroh::dns::TxtRecordData> {
        let inner = self.0.clone();
        Box::pin(async move {
            let found: Vec<iroh::dns::TxtRecordData> =
                inner.lookup_txt(host, DNS_TIMEOUT).await?.collect();
            Ok(Box::new(found.into_iter()) as iroh::dns::BoxIter<_>)
        })
    }

    fn clear_cache(&self) {
        self.0.clear_cache();
    }

    fn reset(&self) -> Box<dyn iroh::dns::Resolver> {
        self.0.reset();
        Box::new(self.clone())
    }
}

/// Connects to a home this phone has joined, with its key for that home.
pub async fn connect(
    home: &Home,
    key: SecretKey,
    options: &ClientOptions,
) -> Result<HomeConnection, ConnectError> {
    connect_within(home, key, options, STEP_TIMEOUT).await
}

/// [`connect`], giving up on reaching the home after `timeout` instead of
/// [`STEP_TIMEOUT`] (a proxy retrying in the background may want less).
pub async fn connect_within(
    home: &Home,
    key: SecretKey,
    options: &ClientOptions,
    timeout: Duration,
) -> Result<HomeConnection, ConnectError> {
    // At home: home-network addresses only, whatever was stored.
    let addrs: Vec<SocketAddr> = home
        .addrs
        .iter()
        .copied()
        .filter(|addr| is_home_network(addr.ip()))
        .collect();
    if addrs.is_empty() {
        return Err(ConnectError::Unreachable);
    }
    let attempt = Attempt {
        endpoint: endpoint(key, options)
            .await
            .map_err(|_| ConnectError::Unreachable)?,
        kept: false,
    };
    let addr = hub_addr(home.hub, &addrs);
    let connecting = tokio::time::timeout(timeout, attempt.endpoint.connect(addr, ALPN_API)).await;
    let Ok(Ok(conn)) = connecting else {
        // Nobody answered, so nobody waits for a goodbye: the attempt's
        // endpoint is closed in the background.
        return Err(ConnectError::Unreachable);
    };
    // The home decides right after the handshake; a refusal arrives as a
    // close. Give it a moment before calling the connection usable.
    if let Ok(reason) = tokio::time::timeout(Duration::from_millis(300), conn.closed()).await {
        attempt.keep().close().await;
        return Err(connect_error(&reason));
    }
    Ok(HomeConnection {
        endpoint: attempt.keep(),
        conn,
        through_relay: false,
    })
}

/// The endpoint of an attempt at home, closed in the background unless the
/// attempt keeps it: when nobody answered (iroh's close waits for the
/// unanswered handshake to time out, and the caller wants to try again
/// sooner), and when the attempt is given up on halfway (it lost a race to
/// plan B, or its task was ended), where dropping the endpoint would abort
/// it without a goodbye.
struct Attempt {
    endpoint: Endpoint,
    kept: bool,
}

impl Attempt {
    fn keep(mut self) -> Endpoint {
        self.kept = true;
        self.endpoint.clone()
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if !self.kept
            && !self.endpoint.is_closed()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let endpoint = self.endpoint.clone();
            runtime.spawn(async move { endpoint.close().await });
        }
    }
}

fn connect_error(reason: &ConnectionError) -> ConnectError {
    match close_code(reason) {
        Some(close::NOT_PAIRED | close::REMOVED) => ConnectError::NotPaired,
        Some(close::BUSY) => ConnectError::Busy,
        _ => ConnectError::Unreachable,
    }
}

fn close_code(reason: &ConnectionError) -> Option<u32> {
    match reason {
        ConnectionError::ApplicationClosed(frame) => {
            u32::try_from(frame.error_code.into_inner()).ok()
        }
        _ => None,
    }
}

/// Whether a home answers on this device only (development and tests): a
/// relay on loopback is accepted only from such a home.
pub(crate) fn on_loopback(addrs: &[SocketAddr]) -> bool {
    !addrs.is_empty() && addrs.iter().all(|addr| addr.ip().is_loopback())
}

fn hub_addr(hub: EndpointId, addrs: &[SocketAddr]) -> EndpointAddr {
    EndpointAddr::from_parts(hub, addrs.iter().copied().map(TransportAddr::Ip))
}

/// The phone's endpoint: no relays, no address lookup, nothing published.
async fn endpoint(key: SecretKey, options: &ClientOptions) -> Result<Endpoint, String> {
    let mut builder = Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .relay_mode(RelayMode::Disabled)
        .clear_address_lookup()
        // The home opens one-way streams only to say where it can be
        // reached (`LinkInfo`), one at a time.
        .transport_config(
            QuicTransportConfig::builder()
                .max_concurrent_uni_streams(VarInt::from_u32(2))
                .build(),
        );
    if let Some(addr) = options.bind {
        builder = builder
            .clear_ip_transports()
            .bind_addr(addr)
            .map_err(|err| err.to_string())?;
    }
    builder.bind().await.map_err(|err| err.to_string())
}

async fn step<T>(timeout: Duration, future: impl Future<Output = T>) -> Result<T, PairError> {
    tokio::time::timeout(timeout, future)
        .await
        .map_err(|_| PairError::Unreachable)
}

#[derive(Debug, thiserror::Error)]
pub enum KeyStoreError {
    #[error("could not read or write this phone's key for the home")]
    Io(#[from] std::io::Error),
    /// The stored key is unusable: the app says "Add this phone again".
    #[error("this phone's key for the home is damaged")]
    Damaged,
}

/// Where this phone's per-home keys rest. One key per home, named by the
/// home's public key.
pub trait KeyStore: Send + Sync {
    fn save(&self, hub: &EndpointId, key: &SecretKey) -> Result<(), KeyStoreError>;
    /// `None`: this phone has no key for that home ("Add this phone again").
    fn load(&self, hub: &EndpointId) -> Result<Option<SecretKey>, KeyStoreError>;
    /// "Remove this home". Removing a key that is not there is fine.
    fn remove(&self, hub: &EndpointId) -> Result<(), KeyStoreError>;
}

/// A store chosen at run time (the app picks one per platform).
impl<K: KeyStore + ?Sized> KeyStore for Box<K> {
    fn save(&self, hub: &EndpointId, key: &SecretKey) -> Result<(), KeyStoreError> {
        (**self).save(hub, key)
    }
    fn load(&self, hub: &EndpointId) -> Result<Option<SecretKey>, KeyStoreError> {
        (**self).load(hub)
    }
    fn remove(&self, hub: &EndpointId) -> Result<(), KeyStoreError> {
        (**self).remove(hub)
    }
}

/// Seals and opens this phone's per-home keys with a key that never leaves
/// the OS keystore (on Android an AES key in the Android Keystore, which
/// is not exported and is not in any backup). A sealed key copied to
/// another device, or kept after the app's data was cleared, opens
/// nothing there: the app says "Add this phone again".
pub trait KeySealer: Send + Sync {
    /// Seals a home key for storage. Authenticated encryption: a sealed key
    /// that was changed does not open.
    fn seal(&self, key: &[u8; 32]) -> Result<Vec<u8>, KeyStoreError>;
    /// Opens what [`KeySealer::seal`] made. [`KeyStoreError::Damaged`]
    /// when it never will (the keystore's key is gone or the sealed key was
    /// changed); [`KeyStoreError::Io`] for a failure that may pass.
    fn open(&self, sealed: &[u8]) -> Result<[u8; 32], KeyStoreError>;
}

/// Keys as files sealed by a [`KeySealer`], one per home, in a directory of
/// the app's private data (written atomically, `0600` on unix, like
/// [`FileKeyStore`]). The file alone is useless: opening it takes the
/// sealer's key, which the OS keystore holds.
pub struct SealedFileKeyStore<S> {
    dir: PathBuf,
    sealer: S,
}

impl<S> fmt::Debug for SealedFileKeyStore<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealedFileKeyStore")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

/// Largest sealed key read back: the sealers in use add a nonce and a tag
/// (a few dozen bytes); anything far larger is not one of ours.
const MAX_SEALED_BYTES: u64 = 4096;

impl<S: KeySealer> SealedFileKeyStore<S> {
    pub fn new(dir: impl Into<PathBuf>, sealer: S) -> Self {
        Self {
            dir: dir.into(),
            sealer,
        }
    }

    fn path(&self, hub: &EndpointId) -> PathBuf {
        self.dir.join(format!("{hub}.sealed"))
    }
}

impl<S: KeySealer> KeyStore for SealedFileKeyStore<S> {
    fn save(&self, hub: &EndpointId, key: &SecretKey) -> Result<(), KeyStoreError> {
        crate::create_private_dir(&self.dir)?;
        let mut bytes = key.to_bytes();
        let sealed = self.sealer.seal(&bytes);
        bytes.fill(0);
        Ok(crate::write_private(&self.path(hub), &sealed?)?)
    }

    fn load(&self, hub: &EndpointId) -> Result<Option<SecretKey>, KeyStoreError> {
        let path = self.path(hub);
        let sealed = match std::fs::metadata(&path) {
            Ok(meta) if meta.len() > MAX_SEALED_BYTES => return Err(KeyStoreError::Damaged),
            Ok(_) => std::fs::read(&path),
            Err(err) => Err(err),
        };
        match sealed {
            Ok(sealed) => {
                let mut bytes = self.sealer.open(&sealed)?;
                let key = SecretKey::from_bytes(&bytes);
                bytes.fill(0);
                Ok(Some(key))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn remove(&self, hub: &EndpointId) -> Result<(), KeyStoreError> {
        match std::fs::remove_file(self.path(hub)) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

/// Keys as `0600` files in a directory of the app's private data. **Not**
/// an OS keystore: see the module documentation.
#[derive(Debug, Clone)]
pub struct FileKeyStore {
    dir: PathBuf,
}

impl FileKeyStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self, hub: &EndpointId) -> PathBuf {
        self.dir.join(format!("{hub}.key"))
    }
}

impl KeyStore for FileKeyStore {
    fn save(&self, hub: &EndpointId, key: &SecretKey) -> Result<(), KeyStoreError> {
        crate::create_private_dir(&self.dir)?;
        let mut bytes = key.to_bytes();
        let result = crate::write_private(&self.path(hub), &bytes);
        bytes.fill(0);
        Ok(result?)
    }

    fn load(&self, hub: &EndpointId) -> Result<Option<SecretKey>, KeyStoreError> {
        match std::fs::read(self.path(hub)) {
            Ok(mut bytes) => {
                let key: Result<[u8; 32], _> = bytes.as_slice().try_into();
                bytes.fill(0);
                let key = key.map_err(|_| KeyStoreError::Damaged)?;
                Ok(Some(SecretKey::from_bytes(&key)))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn remove(&self, hub: &EndpointId) -> Result<(), KeyStoreError> {
        match std::fs::remove_file(self.path(hub)) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn file_key_store_keeps_one_private_key_per_home() {
        let mut suffix = [0u8; 8];
        crate::os_random(&mut suffix).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "vesta-link-keys-{}",
            suffix
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ));
        let store = FileKeyStore::new(&dir);
        let home_a = crate::new_secret_key().unwrap().public();
        let home_b = crate::new_secret_key().unwrap().public();
        let key_a = crate::new_secret_key().unwrap();
        let key_b = crate::new_secret_key().unwrap();

        assert!(store.load(&home_a).unwrap().is_none());
        store.save(&home_a, &key_a).unwrap();
        store.save(&home_b, &key_b).unwrap();
        assert_eq!(
            store.load(&home_a).unwrap().unwrap().public(),
            key_a.public()
        );
        assert_eq!(
            store.load(&home_b).unwrap().unwrap().public(),
            key_b.public()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(store.path(&home_a))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        store.remove(&home_a).unwrap();
        store.remove(&home_a).unwrap();
        assert!(store.load(&home_a).unwrap().is_none());
        assert!(store.load(&home_b).unwrap().is_some());

        std::fs::write(store.path(&home_a), b"short").unwrap();
        assert!(matches!(store.load(&home_a), Err(KeyStoreError::Damaged)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Stands in for the OS keystore: "seals" with a fixed pad and a
    /// check byte, so a changed or foreign file does not open.
    struct TestSealer {
        pad: u8,
    }

    impl KeySealer for TestSealer {
        fn seal(&self, key: &[u8; 32]) -> Result<Vec<u8>, KeyStoreError> {
            let mut sealed: Vec<u8> = key.iter().map(|b| b ^ self.pad).collect();
            sealed.push(self.pad);
            Ok(sealed)
        }
        fn open(&self, sealed: &[u8]) -> Result<[u8; 32], KeyStoreError> {
            match sealed.split_last() {
                Some((check, body)) if *check == self.pad && body.len() == 32 => {
                    let mut key = [0u8; 32];
                    for (out, b) in key.iter_mut().zip(body) {
                        *out = b ^ self.pad;
                    }
                    Ok(key)
                }
                _ => Err(KeyStoreError::Damaged),
            }
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let mut suffix = [0u8; 8];
        crate::os_random(&mut suffix).unwrap();
        std::env::temp_dir().join(format!(
            "vesta-link-{name}-{}",
            suffix
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ))
    }

    #[test]
    fn sealed_file_key_store_keeps_nothing_usable_without_the_sealer() {
        let dir = temp_dir("sealed");
        let store = SealedFileKeyStore::new(&dir, TestSealer { pad: 0x5a });
        let home = crate::new_secret_key().unwrap().public();
        let key = crate::new_secret_key().unwrap();

        assert!(store.load(&home).unwrap().is_none());
        store.save(&home, &key).unwrap();
        assert_eq!(store.load(&home).unwrap().unwrap().public(), key.public());
        // The file holds the sealed key, never the key itself.
        let on_disk = std::fs::read(store.path(&home)).unwrap();
        assert!(!on_disk.windows(32).any(|w| w == key.to_bytes()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(store.path(&home))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Another device's (or a reset keystore's) key opens nothing: the
        // app says "Add this phone again".
        let elsewhere = SealedFileKeyStore::new(&dir, TestSealer { pad: 0x33 });
        assert!(matches!(elsewhere.load(&home), Err(KeyStoreError::Damaged)));
        let homes_err = crate::homes::HomesError::Key(KeyStoreError::Damaged);
        assert!(homes_err.needs_adding_again());

        // A changed file, or one far too large, does not open either.
        std::fs::write(store.path(&home), b"changed").unwrap();
        assert!(matches!(store.load(&home), Err(KeyStoreError::Damaged)));
        std::fs::write(store.path(&home), vec![0u8; 8192]).unwrap();
        assert!(matches!(store.load(&home), Err(KeyStoreError::Damaged)));

        store.remove(&home).unwrap();
        store.remove(&home).unwrap();
        assert!(store.load(&home).unwrap().is_none());

        // Chosen at run time, behind a box.
        let boxed: Box<dyn KeyStore> = Box::new(store);
        boxed.save(&home, &key).unwrap();
        assert_eq!(boxed.load(&home).unwrap().unwrap().public(), key.public());
        boxed.remove(&home).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn debug_of_a_joined_home_hides_the_key() {
        let key = crate::new_secret_key().unwrap();
        let joined = Joined {
            home: Home {
                hub: key.public(),
                home_id: "home".to_owned(),
                home_name: "Home".to_owned(),
                role: PhoneRole::Member,
                expires_at: None,
                addrs: Vec::new(),
                lookup: Some(LookupSecret::from_bytes([7; 32])),
                relays: None,
            },
            key,
        };
        let shown = format!("{joined:?}");
        assert!(shown.contains("key: \"<redacted>\""));
        assert!(shown.contains("LookupSecret(<redacted>)"));
    }
}
