//! What travels inside the two protocols, after TLS has authenticated both
//! keys.

// Each side uses its half of this module.
#![cfg_attr(not(all(feature = "hub", feature = "client")), allow(dead_code))]

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use vesta_core::pairing::PhoneRole;

use crate::lookup::LookupSecret;
use crate::payload::{PairingSecret, SECRET_LEN};

/// "Add a phone". Accepted only while a pairing window is open.
pub const ALPN_PAIR: &[u8] = b"vesta/pair/1";
/// A paired phone talking to its home.
pub const ALPN_API: &[u8] = b"vesta/api/1";

/// Application close codes. The phone turns them into plain sentences;
/// none of them says anything about the secret.
pub(crate) mod close {
    /// The exchange finished.
    pub const DONE: u32 = 0;
    /// No pairing window is open.
    pub const WINDOW_CLOSED: u32 = 1;
    /// Pairing only works over a direct path on the home network.
    pub const NOT_DIRECT: u32 = 2;
    /// Too many unknown devices are knocking; try again in a moment.
    pub const BUSY: u32 = 3;
    /// This key is not (or no longer) a phone of this home.
    pub const NOT_PAIRED: u32 = 4;
    /// The request could not be read.
    pub const BAD_REQUEST: u32 = 5;
    /// The phone was removed, or its time as a guest ended.
    pub const REMOVED: u32 = 6;
    /// A guest's phone off the home network, while guests are for use at
    /// home only (`GuestReach::AtHome`).
    pub const HOME_ONLY: u32 = 7;
    /// The home can no longer be reached away from home: an admin switched
    /// it off. The phone keeps that, even if what the home told it first
    /// did not arrive.
    pub const AWAY_OFF: u32 = 8;
}

/// Longest suggested name on the wire, in bytes. The hub trims it to
/// `MAX_PHONE_NAME_CHARS` characters anyway.
pub(crate) const MAX_NAME_BYTES: usize = 256;
pub(crate) const MAX_REQUEST_BYTES: usize = SECRET_LEN + MAX_NAME_BYTES;
pub(crate) const MAX_RESPONSE_BYTES: usize = 4096;

/// `secret (16 bytes) ‖ suggested name (UTF-8, the rest of the stream)`.
/// Not a serde type on purpose: the secret has no text form to leak.
pub(crate) struct PairRequest {
    pub secret: PairingSecret,
    pub suggested_name: String,
}

impl PairRequest {
    #[cfg(feature = "client")]
    pub fn encode(&self) -> Vec<u8> {
        let mut name = self.suggested_name.as_str();
        while name.len() > MAX_NAME_BYTES {
            // Cut at a character boundary.
            let mut end = MAX_NAME_BYTES;
            while !name.is_char_boundary(end) {
                end -= 1;
            }
            name = &name[..end];
        }
        let mut out = Vec::with_capacity(SECRET_LEN + name.len());
        out.extend_from_slice(self.secret.expose());
        out.extend_from_slice(name.as_bytes());
        out
    }

    #[cfg(feature = "hub")]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (secret, name) = bytes.split_first_chunk::<SECRET_LEN>()?;
        if name.len() > MAX_NAME_BYTES {
            return None;
        }
        Some(Self {
            secret: PairingSecret::from_bytes(*secret),
            suggested_name: std::str::from_utf8(name).ok()?.to_owned(),
        })
    }
}

/// The home's answer, as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub(crate) enum PairResponse {
    Paired {
        home_id: String,
        home_name: String,
        role: PhoneRole,
        /// Guests: when their access ends.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at: Option<Timestamp>,
        /// What the home's name on the home network is derived from
        /// (`lookup`), so this phone finds the home when its address
        /// changes. Required: a phone of this version refuses an answer
        /// without it ("the home answered something this version does not
        /// understand") rather than join a home it could never find again.
        /// An older phone ignores it and pairs as before.
        lookup: LookupSecret,
        /// The home's relays, the one it is on first, so the phone can reach
        /// it away from home (`away-from-home.md`). `None` from a home of an
        /// older version; empty when the home cannot be reached away (an
        /// admin switched it off). Plain text on the wire: the phone reads it
        /// leniently (`RelayList::received`), so a list it cannot use never
        /// fails a pairing. An older phone ignores the field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relays: Option<Vec<String>>,
    },
    /// Another phone already used this code.
    AlreadyUsed,
    /// Wrong or expired code, or the home could not save the phone.
    Refused,
}

/// What the home tells a connected phone about itself, as JSON, on a
/// one-way stream it opens right after admitting the connection and again
/// whenever it changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LinkInfo {
    /// Counts up with every change, so a phone that reads two of them out
    /// of order keeps the later one.
    pub seq: u64,
    /// The home's relays, the one it is on first; empty when it cannot be
    /// reached away from home. Read leniently, like the pairing answer's.
    pub relays: Vec<String>,
    /// Where the home answers on the home network (what its code carries):
    /// a phone connected the long way comes home to these. As text, read
    /// leniently like `relays`: what the phone cannot use is dropped, never
    /// the whole message (`LinkInfo::home_addrs`).
    #[serde(default)]
    pub addrs: Vec<String>,
}

impl LinkInfo {
    /// The addresses a phone may keep: those a home's code could carry
    /// (`payload::is_home_hint`), loopback only from a home on loopback,
    /// and no more than a code holds.
    pub(crate) fn home_addrs(&self, home_on_loopback: bool) -> Vec<std::net::SocketAddr> {
        let mut addrs = Vec::new();
        for addr in &self.addrs {
            let Ok(addr) = addr.parse::<std::net::SocketAddr>() else {
                continue;
            };
            if crate::payload::is_home_hint(&addr)
                && (home_on_loopback || !addr.ip().is_loopback())
                && !addrs.contains(&addr)
            {
                addrs.push(addr);
            }
            if addrs.len() == crate::payload::MAX_ADDR_HINTS {
                break;
            }
        }
        addrs
    }
}

/// Longest [`LinkInfo`] on the wire.
pub(crate) const MAX_INFO_BYTES: usize = 4096;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// What a home says about its addresses is read leniently: one entry
    /// the phone cannot use never costs it the relays in the same message,
    /// and only what a code could carry is kept.
    #[test]
    fn a_homes_addresses_are_read_leniently() {
        let info: LinkInfo = serde_json::from_str(
            r#"{"seq":3,"relays":["relay.example"],"addrs":["192.168.1.20:4000","not an address","[fe80::1]:4000","203.0.113.5:4000","10.0.0.2:0","127.0.0.1:4000","[fd00::2]:4000","192.168.1.20:4000","some newer form"]}"#,
        )
        .unwrap();
        assert_eq!(info.relays, ["relay.example"]);
        let want: Vec<std::net::SocketAddr> = vec![
            "192.168.1.20:4000".parse().unwrap(),
            "[fd00::2]:4000".parse().unwrap(),
        ];
        assert_eq!(info.home_addrs(false), want);
        assert!(
            info.home_addrs(true)
                .contains(&"127.0.0.1:4000".parse().unwrap())
        );
        // From a home before this field: none.
        let older: LinkInfo = serde_json::from_str(r#"{"seq":1,"relays":[]}"#).unwrap();
        assert!(older.home_addrs(false).is_empty());
    }

    /// A home and a phone of different versions: a newer phone refuses an
    /// answer without the lookup secret (`PairError::Protocol`, "the home
    /// answered something this version does not understand"); an older
    /// phone reads a newer home's answer and ignores the secret.
    #[test]
    fn the_lookup_secret_is_required_and_ignored_by_older_phones() {
        let older_home = r#"{"result":"paired","home_id":"h","home_name":"Home","role":"member"}"#;
        assert!(serde_json::from_str::<PairResponse>(older_home).is_err());

        let newer_home = serde_json::to_string(&PairResponse::Paired {
            home_id: "h".to_owned(),
            home_name: "Home".to_owned(),
            role: PhoneRole::Member,
            expires_at: None,
            lookup: LookupSecret::from_bytes([3; 32]),
            relays: None,
        })
        .unwrap();
        // The answer as an older phone reads it.
        #[derive(Deserialize)]
        #[serde(tag = "result", rename_all = "snake_case")]
        enum Before {
            Paired { home_id: String, role: PhoneRole },
        }
        let Before::Paired { home_id, role } = serde_json::from_str(&newer_home).unwrap();
        assert_eq!((home_id.as_str(), role), ("h", PhoneRole::Member));
        let back: PairResponse = serde_json::from_str(&newer_home).unwrap();
        assert!(matches!(back, PairResponse::Paired { lookup, .. } if lookup.expose() == &[3; 32]));
    }
}
