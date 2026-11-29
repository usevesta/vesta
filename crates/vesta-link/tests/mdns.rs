//! The lookup with real multicast DNS (`lookup::Mdns`, feature `mdns`) on
//! this machine's networks: a home announced on every interface, a phone
//! looking it up. On a port of their own (not 5353), so the system's own
//! responder stays out of it; the packets still go out on the local
//! network, as link-local multicast, under random names.
//!
//! Multicast is not always there (a CI container, a machine without a
//! network, a sandbox without the Local Network permission). Each test
//! first checks that a lookup of its own home comes back; when it does not,
//! the test says why on standard error and passes without checking more.
//! Set `VESTA_REQUIRE_MULTICAST=1` to make that a failure instead. The same
//! logic runs without multicast in `tests/lookup.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

use support::phone::{Phone, connected, home_sees_the_phone, name_of, options};
use support::{HomeDouble, TestClock, temp_dir};
use vesta_link::homes::HomeEntry;
use vesta_link::lookup::{Finder, LookupSecret, Mdns};
use vesta_link::proxy::LinkState;

/// The multicast DNS port these tests use.
const PORT: u16 = 53_531;
/// How long a test waits for its home to be found at all.
const FIRST_LOOKUP: Duration = Duration::from_secs(6);

fn mdns() -> Mdns {
    Mdns::with_port(PORT)
}

/// The port the home's link listens on, as it remembers it.
fn link_port(home: &HomeDouble) -> u16 {
    vesta_link::store::load_link_port(&home.dir)
        .unwrap()
        .expect("the port is remembered")
}

/// A home announced with multicast DNS that picks its own address (every
/// interface, as a real one), and a phone added to it.
async fn announced_home() -> (HomeDouble, Phone, HomeEntry) {
    let home = HomeDouble::announced_in(
        temp_dir("vesta-home"),
        "Test home",
        None,
        TestClock::new(),
        Arc::new(mdns()),
    )
    .await;
    let phone = Phone::new();
    let entry = phone.join(&home).await;
    (home, phone, entry)
}

/// Whether the home can be found here. `false`: multicast does not work on
/// this machine, and the caller stops (or fails, if multicast is required).
async fn found_at_all(home: &HomeDouble, entry: &HomeEntry) -> bool {
    let why = match mdns().check().await {
        Err(err) => err.to_string(),
        Ok(()) => match mdns().find(&name_of(entry), FIRST_LOOKUP).await {
            Ok(found)
                if found
                    .iter()
                    .any(|addr| home.host.local_addrs().contains(addr)) =>
            {
                return true;
            }
            Ok(found) => format!("a lookup of the home found {found:?}"),
            Err(err) => err.to_string(),
        },
    };
    let required = std::env::var("VESTA_REQUIRE_MULTICAST").is_ok_and(|v| v == "1");
    assert!(!required, "multicast DNS does not work here: {why}");
    eprintln!("skipped: multicast DNS does not work on this machine ({why})");
    false
}

#[tokio::test]
async fn a_phone_whose_cached_address_is_wrong_finds_the_home_with_multicast_dns() {
    let (home, mut phone, entry) = announced_home().await;
    if !found_at_all(&home, &entry).await {
        home.stop().await;
        return;
    }
    phone.forget_where();
    let mut options = options(Arc::new(mdns()));
    options.lookup_timeout = Duration::from_secs(3);
    let proxy = phone.proxy(options).await;
    connected(&proxy).await;
    home_sees_the_phone(&home).await;
    // The address it was found at is cached, first.
    phone.tries_the_home_first(&entry, &home);
    home.stop().await;
}

#[tokio::test]
async fn a_home_that_had_to_take_another_port_is_found_with_multicast_dns() {
    let (home, phone, entry) = announced_home().await;
    if !found_at_all(&home, &entry).await {
        home.stop().await;
        return;
    }
    let old = link_port(&home);
    let dir = home.dir.clone();
    let clock = home.clock.clone();
    home.stop().await;
    drop(home);
    // Something else took the port while the home was off.
    let mut squatter = None;
    for _ in 0..200 {
        if let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, old)) {
            squatter = Some(socket);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let _squatter = squatter.expect("the old port is let go");
    let home = HomeDouble::announced_in(dir, "Test home", None, clock, Arc::new(mdns())).await;
    assert_ne!(link_port(&home), old);
    phone.knows_none_of(&entry, &home);

    let mut options = options(Arc::new(mdns()));
    options.lookup_timeout = Duration::from_secs(3);
    let proxy = phone.proxy(options).await;
    connected(&proxy).await;
    home_sees_the_phone(&home).await;
    // The new port is cached, first.
    phone.tries_the_home_first(&entry, &home);
    home.stop().await;
}

#[tokio::test]
async fn a_wrong_secret_finds_nothing_on_the_network() {
    let (home, _phone, entry) = announced_home().await;
    if !found_at_all(&home, &entry).await {
        home.stop().await;
        return;
    }
    let wrong = LookupSecret::generate().unwrap().name();
    let found = mdns().find(&wrong, Duration::from_secs(2)).await.unwrap();
    assert!(found.is_empty(), "{found:?}");
    home.stop().await;
}

#[tokio::test]
async fn shutdown_stops_announcing_on_the_network() {
    let (home, _phone, entry) = announced_home().await;
    if !found_at_all(&home, &entry).await {
        home.stop().await;
        return;
    }
    home.stop().await;
    // A fresh lookup has no cache: only a live answer would count.
    let found = mdns()
        .find(&name_of(&entry), Duration::from_secs(3))
        .await
        .unwrap();
    assert!(found.is_empty(), "still answered after shutdown: {found:?}");
}

#[tokio::test]
async fn while_the_cache_works_nothing_is_looked_up_on_the_network() {
    // Counted on the phone's side: a finder that counts, around the real one.
    struct Counting(Mdns, std::sync::atomic::AtomicUsize);
    #[async_trait::async_trait]
    impl Finder for Counting {
        async fn find(
            &self,
            name: &vesta_link::lookup::LookupName,
            timeout: Duration,
        ) -> Result<Vec<SocketAddr>, vesta_link::lookup::LookupError> {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.0.find(name, timeout).await
        }
    }
    let (home, phone, _entry) = announced_home().await;
    let counting = Arc::new(Counting(mdns(), Default::default()));
    let proxy = phone.proxy(options(counting.clone())).await;
    connected(&proxy).await;
    assert_eq!(proxy.status().borrow().state, LinkState::Connected);
    assert_eq!(counting.1.load(std::sync::atomic::Ordering::SeqCst), 0);
    home.stop().await;
}
