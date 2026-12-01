//! What travels inside the two protocols, after TLS has authenticated both
//! keys.

// Each side uses its half of this module.
#![cfg_attr(not(all(feature = "hub", feature = "client")), allow(dead_code))]

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use iroh::EndpointId;
use iroh::endpoint::{RecvStream, SendStream};
use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use vesta_core::pairing::PhoneRole;

use crate::invite::{VALUE_LEN, Value};
use crate::lookup::LookupSecret;
use crate::payload::{PairingSecret, SECRET_LEN};

/// "Add a phone". Accepted only while a pairing window is open.
pub const ALPN_PAIR: &[u8] = b"vesta/pair/1";
/// A paired phone talking to its home.
pub const ALPN_API: &[u8] = b"vesta/api/1";
/// A phone holding an invitation, talking to the invitation's door
/// (`docs/architecture/invitations.md`, section 4). Only a door accepts it.
pub const ALPN_INVITE: &[u8] = b"vesta/invite/1";
/// An admin's phone lending its Bluetooth to one "Something new" flow of
/// its home (`docs/architecture/new-devices.md`, "The borrowed radio").
/// Only the home's endpoint on the home network accepts it.
pub const ALPN_RADIO: &[u8] = b"vesta/radio/1";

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
    /// Only an admin's phone lends its radio.
    pub const NOT_ADMIN: u32 = 9;
    /// The home did not take the radio: no flow of this phone's by that
    /// name, or it ended.
    pub const NOT_LENT: u32 = 10;
    /// The phone stopped lending: the home asked for more than the phone
    /// ever lends (its own rules).
    pub const OUTSIDE_RULES: u32 = 11;
}

/// `vesta/invite/1`: one bidirectional stream per request, framed both
/// ways as `length (2 bytes, big endian) ‖ body`.
///
/// - Requests are bytes, never text: `kind (1) ‖ …`, so the secret has no
///   text form to leak. [`Request::Look`] and [`Request::Claim`] carry the
///   invitation's secret; [`Request::Status`] carries nothing (the door
///   knows the phone that answered by the key TLS proved);
///   [`Request::Nonce`] carries the phone's value, on a claim's stream.
/// - Answers are JSON ([`DoorAnswer`]).
pub(crate) mod invite {
    pub const LOOK: u8 = 1;
    pub const CLAIM: u8 = 2;
    pub const STATUS: u8 = 3;
    pub const NONCE: u8 = 4;
    /// Longest request body.
    pub const MAX_REQUEST: usize = 1 + 16;
    /// Longest answer body.
    pub const MAX_ANSWER: usize = 4096;
}

/// A request to a door.
pub(crate) enum Request {
    Look(PairingSecret),
    Claim(PairingSecret),
    Status,
    Nonce(Value),
}

impl Request {
    #[cfg(feature = "client")]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(invite::MAX_REQUEST);
        match self {
            Self::Look(secret) => {
                out.push(invite::LOOK);
                out.extend_from_slice(secret.expose());
            }
            Self::Claim(secret) => {
                out.push(invite::CLAIM);
                out.extend_from_slice(secret.expose());
            }
            Self::Status => out.push(invite::STATUS),
            Self::Nonce(value) => {
                out.push(invite::NONCE);
                out.extend_from_slice(value);
            }
        }
        out
    }

    /// Strict: the kind, and exactly the bytes that kind carries.
    #[cfg(feature = "hub")]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (&kind, rest) = bytes.split_first()?;
        match kind {
            invite::LOOK | invite::CLAIM => {
                let secret: [u8; SECRET_LEN] = rest.try_into().ok()?;
                let secret = PairingSecret::from_bytes(secret);
                Some(if kind == invite::LOOK {
                    Self::Look(secret)
                } else {
                    Self::Claim(secret)
                })
            }
            invite::STATUS if rest.is_empty() => Some(Self::Status),
            invite::NONCE => Some(Self::Nonce(rest.try_into().ok()?)),
            _ => None,
        }
    }
}

/// A door's answer, as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub(crate) enum DoorAnswer {
    /// What the invitation is for. Uses nothing up.
    Offer {
        /// `invite::home_tag` of the home's opaque id and the door.
        home_tag: Bytes<32>,
        home_name: String,
        role: PhoneRole,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        guest_until: Option<Timestamp>,
        /// When it can no longer be answered.
        ends_at: Timestamp,
    },
    /// The door's commitment to its value, before it sees the phone's.
    Committed { commit: Bytes<32> },
    /// The door's value, once the claim is saved.
    Revealed { value: Bytes<VALUE_LEN> },
    /// The phone that answered is waiting for an admin; the door's value
    /// again, for a phone that lost [`DoorAnswer::Revealed`].
    Waiting { value: Bytes<VALUE_LEN> },
    /// Let in: what a phone needs to use the home, sent to the phone that
    /// answered only. The first time it learns the home's key.
    LetIn {
        home: EndpointId,
        home_id: String,
        home_name: String,
        role: PhoneRole,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        guest_until: Option<Timestamp>,
        lookup: LookupSecret,
        /// The home's relays, read leniently like a pairing answer's.
        relays: Vec<String>,
    },
    /// An admin did not let it in, or three numbers were wrong.
    NotLetIn,
    /// Another phone answered it first (or this one already did).
    Used,
    /// Its time is over.
    Ended,
    /// Not for this key (one of the home's phones, or a removed one).
    Refused,
}

/// Fixed-length bytes as base64url text in JSON.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bytes<const N: usize>(pub [u8; N]);

impl<const N: usize> std::fmt::Debug for Bytes<N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bytes<{N}>(<redacted>)")
    }
}

impl<const N: usize> Serialize for Bytes<N> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&URL_SAFE_NO_PAD.encode(self.0))
    }
}

impl<'de, const N: usize> Deserialize<'de> for Bytes<N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = URL_SAFE_NO_PAD
            .decode(text.as_bytes())
            .map_err(serde::de::Error::custom)?;
        let bytes: [u8; N] = bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("wrong length"))?;
        Ok(Self(bytes))
    }
}

/// Writes one frame.
pub(crate) async fn write_frame(send: &mut SendStream, body: &[u8]) -> Option<()> {
    let len = u16::try_from(body.len()).ok()?;
    let mut frame = Vec::with_capacity(2 + body.len());
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(body);
    send.write_all(&frame).await.ok()
}

/// Reads one frame of at most `max` bytes.
pub(crate) async fn read_frame(recv: &mut RecvStream, max: usize) -> Option<Vec<u8>> {
    let mut len = [0u8; 2];
    recv.read_exact(&mut len).await.ok()?;
    let len = usize::from(u16::from_be_bytes(len));
    if len > max {
        return None;
    }
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await.ok()?;
    Some(body)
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
