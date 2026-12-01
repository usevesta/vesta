//! The seam for other crates' tests (feature `test-relays`): nothing
//! changes until a test asks for the relay for tests; from then on, in that
//! process only, a link may name it. `invitation_link.rs` pins the rule
//! for every build that never asks, this feature compiled in or not.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use jiff::Timestamp;
use vesta_link::away::RelayList;
use vesta_link::payload::{
    DEFAULT_PAIRING_DOMAIN, InvitationPayload, PairingSecret, PayloadError, read_link,
};

#[test]
fn loopback_relays_only_once_a_test_uses_the_relay_for_tests() {
    let link = |relays: &[String]| {
        InvitationPayload {
            door: vesta_link::SecretKey::generate().public(),
            secret: PairingSecret::generate().unwrap(),
            ends_at: Timestamp::from_second(1_800_000_000).unwrap(),
            relays: RelayList::parse(relays.iter().map(String::as_str)).unwrap(),
        }
        .to_link(DEFAULT_PAIRING_DOMAIN)
        .unwrap()
    };
    let loopback = link(&["https://127.0.0.1:4433".to_owned()]);
    assert!(matches!(read_link(&loopback), Err(PayloadError::Malformed)));

    let relay = vesta_link::testing::relay();
    let theirs = link(&relay.to_strings());
    assert!(read_link(&theirs).is_ok());
    assert!(read_link(&loopback).is_ok());
}
