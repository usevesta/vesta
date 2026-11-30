//! The phone's side of reaching the home away from home
//! (`away-from-home.md`, section 5), against real relayed packets: iroh's
//! relay for tests on loopback (never n0's), a home whose second endpoint
//! uses it, and a phone's proxy whose plan-B endpoint uses it too.
//!
//! On one machine "at home" and "away" are told apart by what the phone is
//! given: the addresses it has cached (somewhere nobody answers stands for
//! a home network the phone is not on), and the kind of network its system
//! reports ([`NetworkKind`]).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use iroh::{RelayMap, RelayUrl, SecretKey};
use vesta_core::pairing::{PairingGrant, PhoneLink, PhoneRole};

use super::{LinkState, LinkStatus, NetworkKind, PhoneProxy, ProxyOptions, Retry, UiFiles};
use crate::away::RelayList;
use crate::client::{self, ClientOptions, FileKeyStore};
use crate::homes::{HOMES_FILE, Homes};
use crate::lookup::MemoryNetwork;
use crate::{LinkHost, LinkOptions};

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

fn temp_dir(prefix: &str) -> PathBuf {
    let name: String = SecretKey::generate().public().as_bytes()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dir = std::env::temp_dir().join(format!("{prefix}-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A home on loopback whose second endpoint holds the relay for tests.
async fn home(relays: &RelayMap) -> LinkHost {
    let dir = temp_dir("vesta-away-home");
    let mut options = LinkOptions::new(&dir, "Test home");
    options.bind = Some(loopback());
    options.away = Some(RelayList::new(relays.urls::<Vec<RelayUrl>>()).unwrap());
    options.relays = Some(relays.clone());
    let host = LinkHost::start(options).await.unwrap();
    let away = host.away_endpoint().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), away.online())
        .await
        .expect("the home reaches the test relay");
    host
}

/// A phone that joined the home at home.
struct Phone {
    dir: PathBuf,
    homes: Arc<Homes>,
    client: ClientOptions,
    network: MemoryNetwork,
}

impl Phone {
    async fn join(home: &LinkHost, relays: &RelayMap) -> Self {
        let dir = temp_dir("vesta-away-phone");
        let homes = Arc::new(Homes::open(&dir, FileKeyStore::new(dir.join("keys"))).unwrap());
        let client = ClientOptions {
            bind: Some(loopback()),
            test_relays: Some(relays.clone()),
        };
        let link = home
            .open_window(PairingGrant {
                role: PhoneRole::Member,
                guest_until: None,
            })
            .await
            .unwrap()
            .link;
        let joined = client::pair(&link, "Phone", &client).await.unwrap();
        homes.add(joined).unwrap();
        PhoneLink::close_window(home).await;
        Self {
            dir,
            homes,
            client,
            network: MemoryNetwork::new(),
        }
    }

    /// The phone's cached addresses for its home become `addrs`, as if
    /// the home network it was on is not the one it is on now.
    fn cache_only(&mut self, addrs: &[SocketAddr]) {
        let path = self.dir.join(HOMES_FILE);
        let mut file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        file["homes"][0]["addrs"] =
            serde_json::json!(addrs.iter().map(ToString::to_string).collect::<Vec<_>>());
        std::fs::write(&path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
        self.homes =
            Arc::new(Homes::open(&self.dir, FileKeyStore::new(self.dir.join("keys"))).unwrap());
    }

    async fn proxy(&self, network: NetworkKind) -> PhoneProxy {
        self.proxy_with(network, |_| {}).await
    }

    async fn proxy_with(
        &self,
        network: NetworkKind,
        tune: impl FnOnce(&mut ProxyOptions),
    ) -> PhoneProxy {
        let mut files = UiFiles::new();
        files.insert("index.html", "<!doctype html><title>ui</title>");
        let mut options = ProxyOptions::new(Arc::new(files));
        options.client = self.client.clone();
        // Long enough for iroh to get past a dead cached address: it sends
        // the first packets one address at a time.
        options.connect_timeout = Duration::from_secs(3);
        options.retry = Retry {
            first: Duration::from_millis(100),
            max: Duration::from_millis(400),
            min_gap: Duration::from_millis(50),
        };
        options.finder = Some(Arc::new(self.network.clone()));
        options.lookup_timeout = Duration::from_millis(300);
        options.lookup_retry = Retry {
            first: Duration::from_millis(100),
            max: Duration::from_millis(400),
            min_gap: Duration::from_millis(50),
        };
        options.head_start = Duration::from_millis(200);
        options.network = network;
        tune(&mut options);
        PhoneProxy::start(options, self.homes.clone())
            .await
            .unwrap()
    }
}

/// A UDP port on loopback that counts what reaches it: a cached
/// home-network address of a home network the phone is not on.
fn trap() -> (SocketAddr, Arc<AtomicUsize>) {
    let socket = UdpSocket::bind(loopback()).unwrap();
    let addr = socket.local_addr().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 2048];
        loop {
            match socket.recv_from(&mut buf) {
                Ok(_) => {
                    count.fetch_add(1, Ordering::SeqCst);
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => return,
            }
            if Arc::strong_count(&count) == 1 {
                return;
            }
        }
    });
    (addr, seen)
}

/// Whether the connection in use was made through the home's relays
/// (plan B). On one machine hole punching makes such a connection direct
/// almost at once, so "the long way" in the status may already be over.
fn through_relay(proxy: &PhoneProxy) -> Option<bool> {
    let upstream = proxy.inner.target().upstream.clone()?;
    let conn = upstream.conn().clone()?;
    Some(conn.through_relay())
}

async fn wait_for(proxy: &PhoneProxy, want: impl Fn(&LinkStatus) -> bool) -> LinkStatus {
    let mut status = proxy.status();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let now = status.borrow_and_update().clone();
            if want(&now) {
                return now;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .expect("the status in time")
}

/// On mobile data the phone reaches its home through the relay at once
/// (no head start, however long), and never knocks on a home-network
/// address; its requests reach the home. Once it hangs up, the relay hears
/// only from the home.
#[tokio::test]
async fn a_phone_on_mobile_data_reaches_its_home_the_long_way() {
    let seen = Arc::new(Seen::default());
    let (relays, _relay, _relay_guard) =
        iroh::test_utils::run_relay_server_with_access(true, seen.clone())
            .await
            .unwrap();
    let home = home(&relays).await;
    let mut streams = home.api_streams().unwrap();
    let mut phone = Phone::join(&home, &relays).await;
    let (cached, knocks) = trap();
    phone.cache_only(&[cached]);

    let started = std::time::Instant::now();
    let proxy = phone
        .proxy_with(NetworkKind::Mobile, |options| {
            options.head_start = Duration::from_secs(10);
        })
        .await;
    wait_for(&proxy, |s| s.state == LinkState::Connected).await;
    assert!(started.elapsed() < Duration::from_secs(8), "no head start");
    assert_eq!(through_relay(&proxy), Some(true), "through the relay");
    let upstream = proxy.inner.target().upstream.clone().unwrap();
    let tunnel = upstream.open(Duration::from_secs(5)).await.ok();
    assert!(tunnel.is_some(), "a stream to the home");
    tokio::time::timeout(Duration::from_secs(5), streams.recv())
        .await
        .expect("the stream reaches the home")
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        knocks.load(Ordering::SeqCst),
        0,
        "no packet to the cached address"
    );
    assert_eq!(seen.connected(), 2, "the home and the phone");

    proxy.shutdown().await;
    wait_until(|| seen.connected() == 1, "the phone leaves the relay").await;
    home.shutdown().await;
}

/// An admin switches "Use it away from home" off while a phone is
/// connected the long way: the phone keeps that the home has no relays any
/// more, and lets go of the relay; the relay hears from nobody.
#[tokio::test]
async fn switched_off_while_away_the_phone_lets_go_of_the_relay() {
    let seen = Arc::new(Seen::default());
    let (relays, _relay, _relay_guard) =
        iroh::test_utils::run_relay_server_with_access(true, seen.clone())
            .await
            .unwrap();
    let home = home(&relays).await;
    let mut phone = Phone::join(&home, &relays).await;
    let (cached, _knocks) = trap();
    phone.cache_only(&[cached]);
    let proxy = phone.proxy(NetworkKind::Mobile).await;
    wait_for(&proxy, |s| s.state == LinkState::Connected).await;
    assert_eq!(through_relay(&proxy), Some(true));

    home.set_away(None).await.unwrap();
    wait_until(|| seen.connected() == 0, "nobody on the relay").await;
    let kept = phone.homes.list()[0].home.relays.clone();
    assert_eq!(kept, Some(RelayList::default()), "kept as switched off");
    assert_ne!(proxy.status().borrow().state, LinkState::Connected);

    proxy.shutdown().await;
    home.shutdown().await;
}

async fn wait_until(done: impl Fn() -> bool, what: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

/// On Wi-Fi away from home (the cached addresses answer nothing), plan B
/// reaches the home after the head start; and when the phone finds itself
/// at home
/// (a home-network path in use), it makes a home-network connection to
/// the address the home told it and stops using the relay.
#[tokio::test]
async fn a_phone_the_long_way_comes_home() {
    let seen = Arc::new(Seen::default());
    let (relays, _relay, _relay_guard) =
        iroh::test_utils::run_relay_server_with_access(true, seen.clone())
            .await
            .unwrap();
    let home = home(&relays).await;
    let mut phone = Phone::join(&home, &relays).await;
    let (cached, _knocks) = trap();
    phone.cache_only(&[cached]);

    let proxy = phone.proxy(NetworkKind::Local).await;
    wait_for(&proxy, |s| s.state == LinkState::Connected).await;

    // Hole punching finds a path on this machine's network; the phone
    // comes home to the address the home told it, and plan B goes.
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let through_relay = proxy
                .inner
                .target()
                .upstream
                .clone()
                .and_then(|upstream| upstream.conn().clone())
                .is_some_and(|conn| conn.through_relay());
            if !through_relay && seen.connected() == 1 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "back home, and the relay hears only from the home: through relay {:?}, relay clients {}, long way {}, cached {:?}, home at {:?}, told {:?}",
            through_relay(&proxy),
            seen.connected(),
            proxy.status().borrow().long_way,
            phone.homes.list()[0].home.addrs,
            home.local_addrs(),
            "(private)",
        )
    });
    let status = proxy.status().borrow().clone();
    assert_eq!(status.state, LinkState::Connected);
    assert!(!status.long_way);
    let cached = phone.homes.list()[0].home.addrs.clone();
    assert!(
        home.local_addrs().iter().any(|addr| cached.contains(addr)),
        "the home's own address is remembered"
    );

    proxy.shutdown().await;
    home.shutdown().await;
}

/// A phone connected at home whose system says it is now on mobile data
/// drops the home-network connection at once and reaches the home the long
/// way, without waiting for the old one to time out.
#[tokio::test]
async fn leaving_the_wifi_moves_the_phone_to_plan_b_at_once() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = home(&relays).await;
    let phone = Phone::join(&home, &relays).await;
    // A head start the home network wins even on a busy machine.
    let proxy = phone
        .proxy_with(NetworkKind::Local, |options| {
            options.head_start = Duration::from_secs(3);
        })
        .await;
    let status = wait_for(&proxy, |s| s.state == LinkState::Connected).await;
    assert!(!status.long_way, "at home first");

    let before = through_relay(&proxy);
    assert_eq!(before, Some(false), "a home-network connection");
    proxy.set_network(NetworkKind::Mobile);
    let started = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(10), async {
        while through_relay(&proxy) != Some(true) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("plan B takes over");
    // Well under the 15 s a silent path needs to be given up.
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );

    proxy.shutdown().await;
    home.shutdown().await;
}

/// At home, with a head start the home network wins, the relay never
/// hears from the phone: not before, not while connected.
#[tokio::test]
async fn at_home_the_relay_never_hears_from_the_phone() {
    let seen = Arc::new(Seen::default());
    let (relays, _relay, _relay_guard) =
        iroh::test_utils::run_relay_server_with_access(true, seen.clone())
            .await
            .unwrap();
    let home = home(&relays).await;
    let phone = Phone::join(&home, &relays).await;
    let proxy = phone
        .proxy_with(NetworkKind::Local, |options| {
            options.head_start = Duration::from_secs(3);
        })
        .await;
    wait_for(&proxy, |s| s.state == LinkState::Connected).await;
    assert_eq!(through_relay(&proxy), Some(false));
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(seen.admitted(), 1, "only the home ever reached the relay");

    proxy.shutdown().await;
    home.shutdown().await;
}

/// A phone removed while it is away hears so, and lets go of the relay at
/// once, though its home stays on screen.
#[tokio::test]
async fn a_phone_removed_while_away_lets_go_of_the_relay() {
    let seen = Arc::new(Seen::default());
    let (relays, _relay, _relay_guard) =
        iroh::test_utils::run_relay_server_with_access(true, seen.clone())
            .await
            .unwrap();
    let home = home(&relays).await;
    let mut phone = Phone::join(&home, &relays).await;
    let (cached, _knocks) = trap();
    phone.cache_only(&[cached]);
    let proxy = phone.proxy(NetworkKind::Mobile).await;
    wait_for(&proxy, |s| s.state == LinkState::Connected).await;
    assert_eq!(seen.connected(), 2, "the home and the phone");

    let id = PhoneLink::phones(&home).await[0].id.clone();
    PhoneLink::remove_phone(&home, &id).await.unwrap();
    wait_for(&proxy, |s| s.state == LinkState::Removed).await;
    wait_until(|| seen.connected() == 1, "only the home on the relay").await;

    proxy.shutdown().await;
    home.shutdown().await;
}

/// On mobile data, with plan B finding nothing (the home was switched off
/// while this phone was not connected, so it still has the relays): no
/// packet to a home-network address, no lookup, and once plan B has found
/// nothing for longer than its patience, no relay hears from the phone
/// between its rare tries. Back on Wi-Fi it knocks and looks again, which
/// shows those two counts can move.
#[tokio::test]
async fn on_mobile_data_a_phone_that_finds_nothing_asks_nothing() {
    let seen = Arc::new(Seen::default());
    let (relays, _relay, _relay_guard) =
        iroh::test_utils::run_relay_server_with_access(true, seen.clone())
            .await
            .unwrap();
    let home = home(&relays).await;
    let mut phone = Phone::join(&home, &relays).await;
    let (cached, knocks) = trap();
    phone.cache_only(&[cached]);
    home.set_away(None).await.unwrap();
    wait_until(|| seen.connected() == 0, "the home leaves the relay").await;
    let before = seen.admitted();

    let proxy = phone
        .proxy_with(NetworkKind::Mobile, |options| {
            options.relay_patience = Duration::ZERO;
            options.relay_slow_retry = Duration::from_secs(3600);
        })
        .await;
    wait_until(|| seen.admitted() > before, "plan B tries the relay").await;
    wait_until(|| seen.connected() == 0, "and lets go of it").await;
    let tried = seen.admitted();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(seen.admitted(), tried, "no relay between rare tries");
    assert!(matches!(
        proxy.status().borrow().state,
        LinkState::Unreachable { .. }
    ));
    assert_eq!(
        knocks.load(Ordering::SeqCst),
        0,
        "no packet to the cached address"
    );
    assert_eq!(phone.network.lookups(), 0, "no lookup on mobile data");

    proxy.set_network(NetworkKind::Local);
    wait_until(
        || knocks.load(Ordering::SeqCst) > 0 && phone.network.lookups() > 0,
        "on Wi-Fi it knocks and looks",
    )
    .await;

    proxy.shutdown().await;
    home.shutdown().await;
}

/// Plan B is tried freely until it has found nothing for an hour, then
/// once every ten minutes.
#[test]
fn plan_b_slows_down_after_an_hour_of_nothing() {
    use tokio::time::Instant;
    let now = Instant::now();
    let hour = Duration::from_secs(3600);
    let ten = Duration::from_secs(600);
    let due = |since: Option<Duration>, last: Option<Duration>| {
        super::upstream::plan_b_due(
            since.map(|ago| now - ago),
            last.map(|ago| now - ago),
            now,
            hour,
            ten,
        )
    };
    assert!(due(None, None), "never tried");
    assert!(
        due(Some(Duration::from_secs(60)), Some(Duration::from_secs(1))),
        "failing for a minute"
    );
    assert!(
        !due(Some(hour), Some(Duration::from_secs(60))),
        "an hour: not a minute later"
    );
    assert!(due(Some(hour), Some(ten)), "an hour: ten minutes later");
}

#[test]
fn the_wait_for_a_refusal_grows_with_the_round_trip() {
    assert_eq!(
        client::refusal_wait(Duration::from_millis(2)),
        Duration::from_millis(300)
    );
    assert_eq!(
        client::refusal_wait(Duration::from_millis(200)),
        Duration::from_millis(600)
    );
    assert_eq!(
        client::refusal_wait(Duration::from_secs(5)),
        Duration::from_secs(3)
    );
}

/// Counts the relay's clients: everyone it admitted, and who is connected.
#[derive(Debug, Default)]
struct Seen {
    admitted: AtomicUsize,
    gone: AtomicUsize,
}

impl Seen {
    fn admitted(&self) -> usize {
        self.admitted.load(Ordering::SeqCst)
    }

    fn connected(&self) -> usize {
        self.admitted.load(Ordering::SeqCst) - self.gone.load(Ordering::SeqCst)
    }
}

impl iroh_relay::server::AccessControl for Seen {
    async fn on_connect(
        &self,
        _request: &iroh_relay::server::ClientRequest,
    ) -> iroh_relay::server::Access {
        self.admitted.fetch_add(1, Ordering::SeqCst);
        iroh_relay::server::Access::Allow
    }

    fn on_disconnect(
        &self,
        _endpoint_id: iroh::EndpointId,
        _connection_id: iroh_relay::server::ConnectionId,
    ) {
        self.gone.fetch_add(1, Ordering::SeqCst);
    }
}

/// How the two attempts (at home, plan B) combine: a refusal from the home
/// counts at once, even while the other attempt is still running; "busy"
/// says the home is there, so it beats "nobody answers".
#[tokio::test]
async fn the_better_outcome_of_two_attempts() {
    use super::upstream::first_ok;
    use crate::client::ConnectError;
    use std::future::{pending, ready};

    let refused = first_ok(ready(Err(ConnectError::NotPaired)), pending()).await;
    assert_eq!(refused.err(), Some(ConnectError::NotPaired));
    let refused = first_ok(pending(), ready(Err(ConnectError::NotPaired))).await;
    assert_eq!(refused.err(), Some(ConnectError::NotPaired));
    let busy = first_ok(
        ready(Err(ConnectError::Unreachable)),
        ready(Err(ConnectError::Busy)),
    )
    .await;
    assert_eq!(busy.err(), Some(ConnectError::Busy));
    let busy = first_ok(
        ready(Err(ConnectError::Busy)),
        ready(Err(ConnectError::Unreachable)),
    )
    .await;
    assert_eq!(busy.err(), Some(ConnectError::Busy));
    let nobody = first_ok(
        ready(Err(ConnectError::Unreachable)),
        ready(Err(ConnectError::Unreachable)),
    )
    .await;
    assert_eq!(nobody.err(), Some(ConnectError::Unreachable));
    // One that fails does not end the wait for the other.
    let later = first_ok(ready(Err(ConnectError::Unreachable)), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        Err(ConnectError::NotPaired)
    })
    .await;
    assert_eq!(later.err(), Some(ConnectError::NotPaired));
}
