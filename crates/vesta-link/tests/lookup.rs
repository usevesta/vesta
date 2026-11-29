//! A phone finds its home again when the home's address or port changes:
//! homes announced on an in-memory network (`lookup::MemoryNetwork`), real
//! iroh endpoints on loopback, and the phone's proxy looking the home up
//! when its cached addresses fail. No multicast, no relays, no internet;
//! `tests/mdns.rs` runs the same with real multicast DNS.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use support::phone::{Phone, connected, home_sees_the_phone, loopback, name_of, record, wait_for};
use support::{HomeDouble, TestClock, temp_dir};
use vesta_core::pairing::PhoneLink;
use vesta_link::lookup::{Finder, LookupSecret, MemoryNetwork};
use vesta_link::proxy::{LinkState, ProxyOptions};

fn options(network: &MemoryNetwork) -> ProxyOptions {
    support::phone::options(Arc::new(network.clone()))
}

#[tokio::test]
async fn the_home_announces_its_name_where_it_listens_and_stops_on_shutdown() {
    let network = MemoryNetwork::new();
    let home = HomeDouble::announced_in(
        temp_dir("vesta-home"),
        "Test home",
        Some(loopback()),
        TestClock::new(),
        Arc::new(network.clone()),
    )
    .await;
    let phone = Phone::new();
    let entry = phone.join(&home).await;
    let name = name_of(&entry);
    assert_eq!(network.announced(&name), [home.bound()]);
    // The name says nothing about VESTA, the home or its key.
    let id = home.host.id().to_string();
    for label in [name.service_type(), name.instance(), name.host()] {
        assert!(!label.contains("vesta"), "{label}");
        assert!(!label.contains(&id[..6]), "{label}");
    }
    // Another secret, another name: nothing.
    let wrong = LookupSecret::generate().unwrap().name();
    let found = network.find(&wrong, Duration::from_secs(1)).await.unwrap();
    assert!(found.is_empty());

    home.stop().await;
    assert!(network.announced(&name).is_empty(), "shutdown says goodbye");

    // A home dropped without a shutdown stops as well.
    let home = HomeDouble::announced_in(
        home.dir.clone(),
        "Test home",
        Some(loopback()),
        TestClock::new(),
        Arc::new(network.clone()),
    )
    .await;
    assert_eq!(network.announced(&name).len(), 1, "the same name again");
    drop(home);
    assert!(network.announced(&name).is_empty());
}

#[tokio::test]
async fn a_phone_whose_cached_address_is_wrong_finds_the_home_by_name() {
    let network = MemoryNetwork::new();
    let home = HomeDouble::announced_in(
        temp_dir("vesta-home"),
        "Test home",
        Some(loopback()),
        TestClock::new(),
        Arc::new(network.clone()),
    )
    .await;
    let mut phone = Phone::new();
    let entry = phone.join(&home).await;
    phone.forget_where();
    assert!(!phone.cached(&entry).contains(&home.bound()));

    let proxy = phone.proxy(options(&network)).await;
    connected(&proxy).await;
    home_sees_the_phone(&home).await;
    assert_eq!(network.lookups(), 1, "one lookup was enough");
    // Where it answered is cached, first.
    phone.tries_the_home_first(&entry, &home);
    home.stop().await;
}

#[tokio::test]
async fn the_lookup_does_not_run_while_the_cached_addresses_work() {
    let network = MemoryNetwork::new();
    let home = HomeDouble::announced_in(
        temp_dir("vesta-home"),
        "Test home",
        Some(loopback()),
        TestClock::new(),
        Arc::new(network.clone()),
    )
    .await;
    let phone = Phone::new();
    let entry = phone.join(&home).await;
    let proxy = phone.proxy(options(&network)).await;
    connected(&proxy).await;
    home_sees_the_phone(&home).await;

    // Away and back: a new connection, from the cache again.
    proxy.switch_home(None).await.unwrap();
    proxy.switch_home(Some(entry.home.hub)).await.unwrap();
    connected(&proxy).await;
    assert_eq!(network.lookups(), 0, "the cache worked: nobody was asked");
    home.stop().await;
}

/// A home that comes back at `then` after starting at `first`, while the
/// phone's proxy runs: found by name, still paired, and the address it
/// answers at now is the one the phone tries first.
async fn comes_back_elsewhere(first: SocketAddr, then: SocketAddr) {
    let network = MemoryNetwork::new();
    let clock = TestClock::new();
    let home = HomeDouble::announced_in(
        temp_dir("vesta-home"),
        "Test home",
        Some(first),
        clock.clone(),
        Arc::new(network.clone()),
    )
    .await;
    let phone = Phone::new();
    let entry = phone.join(&home).await;
    let proxy = phone.proxy(options(&network)).await;
    connected(&proxy).await;
    phone.tries_the_home_first(&entry, &home);
    let old = home.host.local_addrs();

    // A power cut, and the router hands out another address.
    let dir = home.dir.clone();
    home.stop().await;
    drop(home);
    wait_for(&proxy, |s| s.state != LinkState::Connected).await;
    // Held while the home starts again, so it cannot get the same port back.
    let _held = hold(&old).await;
    let home = HomeDouble::announced_in(
        dir,
        "Test home",
        Some(then),
        clock,
        Arc::new(network.clone()),
    )
    .await;
    assert!(
        !home
            .host
            .local_addrs()
            .iter()
            .any(|addr| old.contains(addr)),
        "somewhere else"
    );
    phone.knows_none_of(&entry, &home);

    connected(&proxy).await;
    home_sees_the_phone(&home).await;
    assert!(network.lookups() >= 1);
    phone.tries_the_home_first(&entry, &home);
    assert_eq!(
        home.host.phones().await.len(),
        1,
        "still paired, never added again"
    );
    home.stop().await;
}

/// Takes the addresses a stopped home listened on, once the system has
/// let go of them.
async fn hold(addrs: &[SocketAddr]) -> Vec<UdpSocket> {
    let mut held = Vec::new();
    for addr in addrs {
        for attempt in 0.. {
            match UdpSocket::bind(addr) {
                Ok(socket) => {
                    held.push(socket);
                    break;
                }
                Err(_) if attempt < 200 => tokio::time::sleep(Duration::from_millis(25)).await,
                Err(err) => panic!("{addr} was not let go: {err}"),
            }
        }
    }
    held
}

/// IPv6 loopback, when this machine has it (otherwise the test says so).
fn ipv6_loopback() -> Option<SocketAddr> {
    if UdpSocket::bind("[::1]:0").is_ok() {
        Some("[::1]:0".parse().unwrap())
    } else {
        eprintln!("skipped: this machine has no IPv6 loopback");
        None
    }
}

#[tokio::test]
async fn a_home_that_comes_back_on_another_port_is_found_while_the_phone_runs() {
    comes_back_elsewhere(loopback(), loopback()).await;
}

#[tokio::test]
async fn a_home_that_moves_from_ipv4_to_ipv6_is_found_while_the_phone_runs() {
    if let Some(v6) = ipv6_loopback() {
        comes_back_elsewhere(loopback(), v6).await;
    }
}

#[tokio::test]
async fn a_home_that_moves_from_ipv6_to_ipv4_is_found_while_the_phone_runs() {
    if let Some(v6) = ipv6_loopback() {
        comes_back_elsewhere(v6, loopback()).await;
    }
}

#[tokio::test]
async fn a_wrong_secret_finds_nothing() {
    let network = MemoryNetwork::new();
    let home = HomeDouble::announced_in(
        temp_dir("vesta-home"),
        "Test home",
        Some(loopback()),
        TestClock::new(),
        Arc::new(network.clone()),
    )
    .await;
    let mut phone = Phone::new();
    phone.join(&home).await;
    phone.forget_where();
    let wrong = LookupSecret::generate().unwrap();
    phone.rewrite(|entry| entry["lookup"] = serde_json::to_value(&wrong).unwrap());

    let proxy = phone.proxy(options(&network)).await;
    let seen = record(&proxy);
    wait_for(
        &proxy,
        |s| matches!(s.state, LinkState::Unreachable { attempts } if attempts >= 3),
    )
    .await;
    assert!(network.lookups() >= 2, "it kept looking, with backoff");
    assert!(!seen.lock().unwrap().contains(&LinkState::Connected));
    home.stop().await;
}

/// An iroh endpoint of someone else on the network, with its own key, that
/// would take any connection: counts the handshakes that complete.
struct Impostor {
    endpoint: iroh::Endpoint,
    completed: Arc<AtomicUsize>,
}

impl Impostor {
    async fn start() -> Self {
        let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .secret_key(vesta_link::SecretKey::generate())
            .relay_mode(iroh::RelayMode::Disabled)
            .alpns(vec![
                vesta_link::ALPN_API.to_vec(),
                vesta_link::ALPN_PAIR.to_vec(),
            ])
            .clear_ip_transports()
            .bind_addr(loopback())
            .unwrap()
            .bind()
            .await
            .unwrap();
        let completed = Arc::new(AtomicUsize::new(0));
        let accepting = endpoint.clone();
        let count = completed.clone();
        tokio::spawn(async move {
            while let Some(incoming) = accepting.accept().await {
                let count = count.clone();
                tokio::spawn(async move {
                    if let Ok(accepting) = incoming.accept()
                        && accepting.await.is_ok()
                    {
                        count.fetch_add(1, Ordering::SeqCst);
                    }
                });
            }
        });
        Self {
            endpoint,
            completed,
        }
    }

    fn addr(&self) -> SocketAddr {
        self.endpoint
            .bound_sockets()
            .into_iter()
            .find(|addr| addr.port() != 0)
            .unwrap()
    }
}

#[tokio::test]
async fn a_forged_answer_never_lets_the_phone_talk_to_another_endpoint() {
    let network = MemoryNetwork::new();
    let clock = TestClock::new();
    let home = HomeDouble::announced_in(
        temp_dir("vesta-home"),
        "Test home",
        Some(loopback()),
        clock.clone(),
        Arc::new(network.clone()),
    )
    .await;
    let mut phone = Phone::new();
    let entry = phone.join(&home).await;
    let name = name_of(&entry);

    // The home is off; someone on the network answers for its name with an
    // endpoint of their own (and a public address, never dialled).
    let dir = home.dir.clone();
    home.stop().await;
    drop(home);
    let impostor = Impostor::start().await;
    let public: SocketAddr = "203.0.113.9:4000".parse().unwrap();
    network.answer(&name, &[impostor.addr(), public]);
    phone.forget_where();

    let proxy = phone.proxy(options(&network)).await;
    let seen = record(&proxy);
    wait_for(
        &proxy,
        |s| matches!(s.state, LinkState::Unreachable { attempts } if attempts >= 3),
    )
    .await;
    assert!(
        network.lookups() >= 2,
        "the answer was used, more than once"
    );
    assert_eq!(
        impostor.completed.load(Ordering::SeqCst),
        0,
        "no connection with the impostor ever completed"
    );
    let states = seen.lock().unwrap().clone();
    assert!(
        !states
            .iter()
            .any(|s| matches!(s, LinkState::Connected | LinkState::Removed)),
        "never connected, never told it was removed: {states:?}"
    );
    let cached = phone.cached(&entry);
    assert!(!cached.contains(&impostor.addr()) && !cached.contains(&public));

    // The real home comes back elsewhere, the forged answer still there:
    // the phone reaches the home, and only the home's address is cached.
    let home = HomeDouble::announced_in(
        dir,
        "Test home",
        Some(loopback()),
        clock,
        Arc::new(network.clone()),
    )
    .await;
    connected(&proxy).await;
    home_sees_the_phone(&home).await;
    assert_eq!(impostor.completed.load(Ordering::SeqCst), 0);
    phone.tries_the_home_first(&entry, &home);
    let cached = phone.cached(&entry);
    assert!(!cached.contains(&impostor.addr()), "{cached:?}");
    home.stop().await;
}

#[tokio::test]
async fn a_removed_phone_that_finds_its_home_by_name_hears_it_was_removed() {
    let network = MemoryNetwork::new();
    let home = HomeDouble::announced_in(
        temp_dir("vesta-home"),
        "Test home",
        Some(loopback()),
        TestClock::new(),
        Arc::new(network.clone()),
    )
    .await;
    let mut phone = Phone::new();
    phone.join(&home).await;
    let id = home.host.phones().await[0].id.clone();
    home.host.remove_phone(&id).await.unwrap();
    phone.forget_where();

    let proxy = phone.proxy(options(&network)).await;
    let status = wait_for(&proxy, |s| s.state.is_final()).await;
    assert_eq!(status.state, LinkState::Removed, "the truth, found by name");
    assert_eq!(network.lookups(), 1);
    home.stop().await;
}

#[tokio::test]
async fn a_phone_without_a_secret_is_never_looked_up() {
    // A home joined before homes carried a lookup secret.
    let network = MemoryNetwork::new();
    let home = HomeDouble::announced_in(
        temp_dir("vesta-home"),
        "Test home",
        Some(loopback()),
        TestClock::new(),
        Arc::new(network.clone()),
    )
    .await;
    let mut phone = Phone::new();
    phone.join(&home).await;
    phone.forget_where();
    phone.rewrite(|entry| {
        entry.as_object_mut().unwrap().remove("lookup");
    });
    let proxy = phone.proxy(options(&network)).await;
    wait_for(
        &proxy,
        |s| matches!(s.state, LinkState::Unreachable { attempts } if attempts >= 2),
    )
    .await;
    assert_eq!(network.lookups(), 0);
    home.stop().await;
}

/// The home's name and its name on the network have nothing to do with
/// each other: renaming the home (the first run, or later) changes nothing
/// that is announced, every phone gets the same lookup secret whenever it
/// joins, and no label carries the name.
#[tokio::test]
async fn renaming_the_home_changes_nothing_on_the_network() {
    let network = MemoryNetwork::new();
    let home = HomeDouble::announced_in(
        temp_dir("vesta-home"),
        "Test home",
        Some(loopback()),
        TestClock::new(),
        Arc::new(network.clone()),
    )
    .await;
    let before = Phone::new();
    let first = before.join(&home).await;
    let name = name_of(&first);
    let announced = network.announced(&name);

    home.host.set_home_name("Beach house");
    let after = Phone::new();
    let second = after.join(&home).await;
    assert_eq!(
        second.home.home_name, "Beach house",
        "a phone joining now hears it"
    );
    assert_eq!(second.home.lookup, first.home.lookup, "the same secret");
    assert_eq!(network.announced(&name), announced, "the same announcement");
    for labels in network.names() {
        assert_eq!(labels, name);
        for label in [labels.service_type(), labels.instance(), labels.host()] {
            // Random letters may hold a short word by chance; five letters
            // or more, about once in a million.
            for word in ["beach", "house"] {
                assert!(!label.contains(word), "{label} carries {word}");
            }
        }
    }
    home.stop().await;
}
