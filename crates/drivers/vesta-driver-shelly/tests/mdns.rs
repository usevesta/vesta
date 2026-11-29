//! Looking for devices with real multicast DNS, in one process with VESTA's
//! own announcement. The home announces itself with `mdns-sd` too (one
//! daemon for as long as it runs, `vesta-link`), and every search here
//! starts a daemon of its own and stops it afterwards: they must share the
//! port and neither may stop the other.
//!
//! On a port of their own (not 5353), so the system's responder stays out
//! of it; the stand-ins for the home and the device announce on the
//! loopback interface only. Multicast is not always there (a CI container,
//! a machine without a network): the test then says why on standard error
//! and passes without checking more, unless `VESTA_REQUIRE_MULTICAST=1`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use mdns_sd::{IfKind, ServiceDaemon, ServiceEvent, ServiceInfo};
use vesta_driver_shelly::discovery::{Finder, Heard, Mdns};

/// The multicast DNS port this test uses (vesta-link's tests use 53531).
const PORT: u16 = 53_541;
/// The stand-in device's (made-up) port.
const DEVICE_PORT: u16 = 18_123;

/// A daemon that announces `service` on loopback only.
fn announce(service: &str, instance: &str, port: u16, txt: &[(&str, &str)]) -> ServiceDaemon {
    let daemon = ServiceDaemon::new_with_port(PORT).unwrap();
    daemon.disable_interface(IfKind::All).unwrap();
    daemon.enable_interface(IfKind::LoopbackV4).unwrap();
    let properties: HashMap<String, String> = txt
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let info = ServiceInfo::new(
        service,
        instance,
        &format!("{instance}.local."),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        port,
        properties,
    )
    .unwrap();
    daemon.register(info).unwrap();
    daemon
}

/// Whether `service` (the home's) still answers, with a daemon of its own.
async fn still_announced(service: &str) -> bool {
    let daemon = ServiceDaemon::new_with_port(PORT).unwrap();
    let events = daemon.browse(service).unwrap();
    let until = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut found = false;
    while let Ok(Ok(event)) = tokio::time::timeout_at(until, events.recv_async()).await {
        if matches!(event, ServiceEvent::ServiceResolved(_)) {
            found = true;
            break;
        }
    }
    let _ = daemon.shutdown();
    found
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_and_the_homes_own_announcement_share_multicast_dns() {
    let device = Heard {
        ip: Ipv4Addr::LOCALHOST,
        port: DEVICE_PORT,
    };
    // The home, announced for as long as it runs.
    let home = announce("_vestatest._tcp.local.", "home-0001", 4_242, &[]);
    // A device announcing itself, as a Shelly does.
    let plug = announce(
        "_shelly._tcp.local.",
        "shellyplusplugs-000000000001",
        DEVICE_PORT,
        &[("gen", "2"), ("app", "PlusPlugS")],
    );
    // A Gen1 device on the same service is never listed.
    let old = announce(
        "_shelly._tcp.local.",
        "shelly1-000000000001",
        DEVICE_PORT + 1,
        &[("gen", "1")],
    );

    let finder = Mdns::with_port(PORT);
    let first = finder.find(Duration::from_secs(4)).await;
    if !first.contains(&device) {
        let required = std::env::var("VESTA_REQUIRE_MULTICAST").is_ok_and(|v| v == "1");
        assert!(
            !required,
            "multicast DNS does not work here: found {first:?}"
        );
        eprintln!("skipped: multicast DNS does not work on this machine (found {first:?})");
        return;
    }
    assert!(
        !first.iter().any(|heard| heard.port == DEVICE_PORT + 1),
        "a Gen1 device was listed: {first:?}"
    );

    // Two searches at once (two screens), each with a daemon of its own.
    let (a, b) = tokio::join!(
        finder.find(Duration::from_secs(3)),
        finder.find(Duration::from_secs(3))
    );
    assert!(a.contains(&device) && b.contains(&device), "{a:?} {b:?}");

    // Every search stopped its daemon; the home's own announcement was not
    // stopped with them, and a search still works after them.
    assert!(
        still_announced("_vestatest._tcp.local.").await,
        "the home's announcement stopped"
    );
    assert!(finder.find(Duration::from_secs(3)).await.contains(&device));

    for daemon in [home, plug, old] {
        let _ = daemon.shutdown();
    }
}
