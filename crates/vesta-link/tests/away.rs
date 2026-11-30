//! What a phone keeps to reach its home away from home
//! (`docs/architecture/away-from-home.md`): the home's relays, learnt when
//! it joins and on every connection, kept in `homes.json`, and changed at
//! once when the home's change (an admin switches it off or on).
//!
//! The relay here is one nobody answers for (`127.0.0.1:1`): the home is
//! told it, phones are told it, and nothing reaches beyond this machine.
//! Reaching the home through a real relay is tested inside the crate with
//! iroh's relay for tests (`src/host/gate_tests.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use support::HomeDouble;
use support::phone::{Phone, connected};
use vesta_link::away::RelayList;
use vesta_link::homes::HomeEntry;
use vesta_link::lookup::MemoryNetwork;

/// Waits until this phone's entry for its home satisfies `want`.
async fn entry_where(phone: &Phone, want: impl Fn(&HomeEntry) -> bool) -> HomeEntry {
    // The phone writes what the home says at most every 5 s.
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let entry = phone.homes.list().into_iter().next().unwrap();
            if want(&entry) {
                return entry;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the phone's entry changes in time")
}

#[tokio::test]
async fn the_phone_keeps_where_its_home_can_be_reached() {
    let home = HomeDouble::start("Test home").await;
    let list = RelayList::parse(["https://127.0.0.1:1"]).unwrap();
    home.host.set_away(Some(list.clone())).await.unwrap();

    // Told when it joins.
    let phone = Phone::new();
    let entry = phone.join(&home).await;
    assert_eq!(entry.home.relays, Some(list.clone()));

    // An admin switches it off while the phone is connected: told at once.
    let proxy = phone
        .proxy(support::phone::options(Arc::new(MemoryNetwork::new())))
        .await;
    connected(&proxy).await;
    home.host.set_away(None).await.unwrap();
    entry_where(&phone, |entry| {
        entry.home.relays == Some(RelayList::default())
    })
    .await;

    // And on again.
    home.host.set_away(Some(list.clone())).await.unwrap();
    entry_where(&phone, |entry| entry.home.relays == Some(list.clone())).await;

    proxy.shutdown().await;
    home.stop().await;
}

/// A phone whose entry says nothing about relays (joined before homes
/// told them) learns them on its next connection.
#[tokio::test]
async fn a_phone_from_before_learns_the_relays_on_its_next_connection() {
    let home = HomeDouble::start("Test home").await;
    let list = RelayList::parse(["https://127.0.0.1:1"]).unwrap();
    home.host.set_away(Some(list.clone())).await.unwrap();
    let mut phone = Phone::new();
    phone.join(&home).await;
    phone.rewrite(|entry| {
        entry.as_object_mut().unwrap().remove("relays");
    });
    assert_eq!(phone.homes.list()[0].home.relays, None);

    let proxy = phone
        .proxy(support::phone::options(Arc::new(MemoryNetwork::new())))
        .await;
    connected(&proxy).await;
    entry_where(&phone, |entry| entry.home.relays == Some(list.clone())).await;

    proxy.shutdown().await;
    home.stop().await;
}
