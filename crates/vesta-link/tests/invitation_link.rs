//! An invitation's link as every build but this crate's own unit tests
//! reads it: a relay inside a network, loopback included, is refused. The
//! crate's unit tests accept loopback (iroh's relay for tests is on
//! 127.0.0.1, `payload::LOOPBACK_RELAYS_IN_LINKS`); this file is compiled
//! against the library as the apps get it, so it pins that the exception
//! goes no further.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use jiff::Timestamp;
use vesta_link::away::RelayList;
use vesta_link::payload::{
    DEFAULT_PAIRING_DOMAIN, InvitationPayload, PairingSecret, PayloadError, read_link,
};

fn link(relays: &[&str]) -> String {
    InvitationPayload {
        door: vesta_link::SecretKey::generate().public(),
        secret: PairingSecret::generate().unwrap(),
        ends_at: Timestamp::from_second(1_800_000_000).unwrap(),
        relays: RelayList::parse(relays.iter().copied()).unwrap(),
    }
    .to_link(DEFAULT_PAIRING_DOMAIN)
    .unwrap()
}

#[test]
fn a_link_never_names_a_relay_inside_a_network() {
    for inside in [
        "https://127.0.0.1:4433",
        "https://[::1]:4433",
        "https://192.168.1.1",
        "https://10.0.0.1:443",
        "https://nas.local",
        "https://localhost:4433",
        "https://router",
    ] {
        let link = link(&["https://relay.example.org", inside]);
        assert_eq!(
            InvitationPayload::from_link(&link).unwrap_err(),
            PayloadError::Malformed,
            "{inside}"
        );
        assert!(read_link(&link).is_err(), "{inside}");
    }
    let good = link(&["https://relay.example.org", "https://8.8.4.4:8443"]);
    assert_eq!(InvitationPayload::from_link(&good).unwrap().relays.len(), 2);
}

#[test]
fn the_payload_form_alone_refuses_them_too() {
    let local = RelayList::parse(["https://127.0.0.1:4433"]).unwrap();
    assert!(RelayList::from_bytes(&local.to_bytes()).is_err());
}
