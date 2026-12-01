//! `vesta/radio/1`: an admin's phone lends its Bluetooth to one "Something
//! new" flow of its home (`docs/architecture/new-devices.md`, "The borrowed
//! radio"). The home's driver does the talking; the phone scans, connects
//! and passes bytes, under rules of its own that the home cannot widen.
//!
//! One connection per lending, opened by the phone to the home's endpoint
//! on the home network (the endpoint for away does not offer the protocol),
//! with one stream, framed both ways as `length (2 bytes, big endian) ‖
//! JSON`:
//!
//! 1. phone → home: `hello { session }`, the flow it lends the radio to;
//! 2. home → phone: `welcome { filter }` once the Hub bound the radio to
//!    that flow (otherwise the home closes the connection, `NOT_LENT`);
//! 3. home → phone: `ask { id, op }`; phone → home: `done { id, reply }` or
//!    `failed { id, error }`; `notify { sub, bytes }` whenever a
//!    characteristic the home subscribed to changes.
//!
//! **What the phone lends, whatever the home asks** ([`phone`], enforced in
//! this crate so every app inherits it):
//! - advertisements carrying a manufacturer id or a vendor service of the
//!   flow's filter, and only those parts of them; a filter naming a
//!   standard profile, or the company of a platform people carry
//!   ([`PERSONAL_PLATFORMS`]), ends the lending;
//! - one device at a time, never one that advertises or offers a standard
//!   profile beyond the generic ones (a keyboard, say): one that advertises
//!   it is not even connected to;
//! - only the characteristics of the filter's services, each subscribed to
//!   once; operations of at most [`MAX_OP_BYTES`];
//! - no pairing or bonding (there is no operation for it);
//! - at most [`LendLimits::ops`] operations and [`LendLimits::lasts`],
//!   which an app can only narrow; only on a direct path on the home
//!   network; and only until the app stops it, whatever the home does.
//!
//! Bytes travel as base64 and are never logged on either side: they may
//! carry the home's Wi-Fi password. Only kinds, sizes and outcomes are.

// Each side uses its half of this module.
#![cfg_attr(not(all(feature = "hub", feature = "client")), allow(dead_code))]

use std::fmt;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use vesta_core::account::{GattUuid, RadioError, RadioFilter};

#[cfg(feature = "hub")]
pub(crate) mod home;
#[cfg(feature = "client")]
pub mod phone;

#[cfg(feature = "client")]
pub use phone::{FoundService, Heard, LendEnd, LendError, Lending, Radio, RadioLink, lend};

/// The most bytes one write, read or notification carries (a GATT
/// attribute's value is at most 512 bytes: Bluetooth Core Specification,
/// Vol 3, Part F, 3.2.9).
pub const MAX_OP_BYTES: usize = 512;
/// Advertisements in one scan's answer, strongest first.
pub const MAX_ADVERTS: usize = 64;
/// Manufacturer ids, and services, in a filter.
pub const MAX_FILTER_ENTRIES: usize = 8;
/// The most one scan listens, whatever the home asks.
pub const MAX_SCAN: Duration = Duration::from_secs(30);
/// Standard profiles a device may offer besides its vendor's own services:
/// Generic Access, Generic Attribute and Device Information. A device that
/// advertises or offers any other (a keyboard's HID, `0x1812`, say) is
/// never connected to.
pub const GENERIC_SERVICES: [u32; 3] = [0x1800, 0x1801, 0x180A];
/// The services the Bluetooth SIG specifies as profiles
/// (`0x1800`–`0x18FF`: HID, heart rate, audio, ...), as opposed to the
/// 16-bit ones it gives member companies and standards bodies
/// (`0xFC00`–`0xFFFF`, Matter's `0xFFF6` among them) and vendors' own
/// 128-bit ones (Bluetooth SIG, Assigned Numbers, "16-bit UUIDs").
const PROFILES: std::ops::RangeInclusive<u32> = 0x1800..=0x18FF;
/// The 16-bit services the SIG gives member companies and standards
/// bodies: a filter may name them, as a vendor's own.
const MEMBER_SERVICES: std::ops::RangeInclusive<u32> = 0xFC00..=0xFFFF;
/// Company ids of the platforms people carry (phones, computers, watches,
/// earbuds): Microsoft, Apple, Samsung, Google (Bluetooth SIG, Assigned
/// Numbers, "Company Identifiers"). Their advertisements are people's own
/// devices, never something to set up: a filter naming one ends the
/// lending, whatever the home says. A floor, not a list of vendors.
pub const PERSONAL_PLATFORMS: [u16; 4] = [0x0006, 0x004C, 0x0075, 0x00E0];
/// Manufacturer data kept per manufacturer id (an advertisement and its
/// scan response hold at most 31 bytes each).
pub const MAX_MANUFACTURER_DATA: usize = 64;

/// Longest frame either way.
pub(crate) const MAX_FRAME: usize = 60 * 1024;
/// Longest `hello`.
pub(crate) const MAX_HELLO: usize = 512;
/// Longest session id the home takes in a `hello`.
pub(crate) const MAX_SESSION_CHARS: usize = 128;
/// Longest advertisement id (they are short numbers).
pub(crate) const MAX_ADVERT_ID: usize = 16;

/// How much one lending may do (`new-devices.md`, "The borrowed radio").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LendLimits {
    /// Operations the home may ask in all. Shelly's framing takes a few
    /// per request (a length, chunks of data, a length back, chunks back),
    /// and setting a device up polls it: a few thousand, not a few hundred.
    pub ops: u32,
    /// How long it lasts at most, used or not.
    pub lasts: Duration,
    /// The longest one scan listens.
    pub scan: Duration,
}

impl Default for LendLimits {
    fn default() -> Self {
        Self {
            ops: 2_000,
            lasts: Duration::from_secs(15 * 60),
            scan: MAX_SCAN,
        }
    }
}

// ---------------------------------------------------------------------------
// The wire
// ---------------------------------------------------------------------------

/// Bytes, as base64 on the wire. Never printed.
#[derive(Clone, PartialEq, Eq, Default)]
pub(crate) struct B64(pub(crate) Vec<u8>);

impl fmt::Debug for B64 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

impl Serialize for B64 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for B64 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        STANDARD
            .decode(text.as_bytes())
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

/// A UUID in its usual form on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WireUuid(pub(crate) GattUuid);

impl Serialize for WireUuid {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for WireUuid {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse()
            .map(Self)
            .map_err(|_| serde::de::Error::custom("not a UUID"))
    }
}

/// What the phone sends.
#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(crate) enum ToHome {
    Hello { session: String },
    Done { id: u32, reply: Reply },
    Failed { id: u32, error: WireError },
    Notify { sub: u32, bytes: B64 },
}

/// What the home sends.
#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(crate) enum ToPhone {
    Welcome { filter: WireFilter },
    Ask { id: u32, op: Op },
}

/// One operation the home asks.
#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Op {
    Scan {
        listen_ms: u32,
    },
    Connect {
        advert: String,
    },
    Write {
        link: u32,
        service: WireUuid,
        characteristic: WireUuid,
        bytes: B64,
    },
    Read {
        link: u32,
        service: WireUuid,
        characteristic: WireUuid,
    },
    /// `sub`: chosen by the home, so a notification that arrives before
    /// the answer already has somewhere to go.
    Subscribe {
        link: u32,
        sub: u32,
        service: WireUuid,
        characteristic: WireUuid,
    },
    Close {
        link: u32,
    },
}

impl Op {
    /// For the log: the kind only, never what it carries.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Scan { .. } => "scan",
            Self::Connect { .. } => "connect",
            Self::Write { .. } => "write",
            Self::Read { .. } => "read",
            Self::Subscribe { .. } => "subscribe",
            Self::Close { .. } => "close",
        }
    }
}

/// An operation's answer.
#[derive(Serialize, Deserialize)]
#[serde(tag = "r", rename_all = "snake_case")]
pub(crate) enum Reply {
    Adverts { adverts: Vec<WireAdvert> },
    Connected { link: u32, mtu: u16 },
    Ok,
    Bytes { bytes: B64 },
}

/// An advertisement, as the phone tells it: an id of its own making, and
/// only the parts the filter names.
#[derive(Serialize, Deserialize)]
pub(crate) struct WireAdvert {
    pub(crate) id: String,
    pub(crate) manufacturer_data: Vec<(u16, B64)>,
    pub(crate) services: Vec<WireUuid>,
    pub(crate) rssi: i16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WireError {
    Gone,
    OutOfReach,
    Timeout,
    Refused,
}

impl From<RadioError> for WireError {
    fn from(error: RadioError) -> Self {
        match error {
            RadioError::Gone => Self::Gone,
            RadioError::OutOfReach => Self::OutOfReach,
            RadioError::Timeout => Self::Timeout,
            RadioError::Refused => Self::Refused,
        }
    }
}

impl From<WireError> for RadioError {
    fn from(error: WireError) -> Self {
        match error {
            WireError::Gone => Self::Gone,
            WireError::OutOfReach => Self::OutOfReach,
            WireError::Timeout => Self::Timeout,
            WireError::Refused => Self::Refused,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WireFilter {
    pub(crate) manufacturer_ids: Vec<u16>,
    pub(crate) services: Vec<WireUuid>,
}

impl From<&RadioFilter> for WireFilter {
    fn from(filter: &RadioFilter) -> Self {
        Self {
            manufacturer_ids: filter.manufacturer_ids.clone(),
            services: filter.services.iter().copied().map(WireUuid).collect(),
        }
    }
}

impl WireFilter {
    /// The filter, if the phone lends anything for it: at least one entry,
    /// at most [`MAX_FILTER_ENTRIES`] of each, only vendors' services, and
    /// no platform people carry. A filter asking for more than the phone
    /// ever lends ends the lending.
    pub(crate) fn lendable(&self) -> Option<RadioFilter> {
        let services: Vec<GattUuid> = self.services.iter().map(|uuid| uuid.0).collect();
        let empty = self.manufacturer_ids.is_empty() && services.is_empty();
        if empty
            || self.manufacturer_ids.len() > MAX_FILTER_ENTRIES
            || services.len() > MAX_FILTER_ENTRIES
            || !services.iter().copied().all(filter_may_name)
            || self
                .manufacturer_ids
                .iter()
                .any(|id| PERSONAL_PLATFORMS.contains(id))
        {
            return None;
        }
        Some(RadioFilter {
            manufacturer_ids: self.manufacturer_ids.clone(),
            services,
        })
    }
}

/// A standard profile other than the generic ones: a device that
/// advertises or offers one is never connected to.
pub(crate) fn profile_beyond_generic(uuid: GattUuid) -> bool {
    uuid.number()
        .is_some_and(|number| PROFILES.contains(&number) && !GENERIC_SERVICES.contains(&number))
}

/// A service a filter may name: a vendor's own 128-bit one, or a 16-bit one
/// the SIG gave a member company or a standards body.
fn filter_may_name(uuid: GattUuid) -> bool {
    uuid.number()
        .is_none_or(|number| MEMBER_SERVICES.contains(&number))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn vendor() -> GattUuid {
        "5f6d4f53-5f52-5043-5f53-56435f49445f".parse().unwrap()
    }

    #[test]
    fn only_a_vendor_filter_is_lent_for() {
        let filter = |ids: Vec<u16>, services: Vec<GattUuid>| WireFilter {
            manufacturer_ids: ids,
            services: services.into_iter().map(WireUuid).collect(),
        };
        assert!(filter(vec![0x0ba9], vec![vendor()]).lendable().is_some());
        assert!(filter(vec![0x0ba9], vec![]).lendable().is_some());
        assert!(filter(vec![], vec![]).lendable().is_none(), "everything");
        assert!(
            filter(vec![0x0ba9], vec![vendor(), GattUuid::assigned(0x1812)])
                .lendable()
                .is_none(),
            "a keyboard"
        );
        assert!(filter(vec![1; 9], vec![]).lendable().is_none());
        // Matter's commissioning service is a standards body's: allowed.
        assert!(
            filter(vec![], vec![GattUuid::assigned(0xFFF6)])
                .lendable()
                .is_some()
        );
        // A generic profile is no vendor's either.
        assert!(
            filter(vec![], vec![GattUuid::assigned(0x180A)])
                .lendable()
                .is_none()
        );
        // People's own phones, computers and earbuds: never.
        for platform in PERSONAL_PLATFORMS {
            assert!(filter(vec![0x0ba9, platform], vec![]).lendable().is_none());
        }
    }

    #[test]
    fn profiles_beyond_the_generic_are_told_apart() {
        assert!(profile_beyond_generic(GattUuid::assigned(0x1812)), "HID");
        assert!(
            profile_beyond_generic(GattUuid::assigned(0x180F)),
            "battery"
        );
        for generic in [0x1800, 0x1801, 0x180A] {
            assert!(!profile_beyond_generic(GattUuid::assigned(generic)));
        }
        assert!(
            !profile_beyond_generic(GattUuid::assigned(0xFFF6)),
            "Matter"
        );
        assert!(!profile_beyond_generic(vendor()));
    }

    #[test]
    fn bytes_are_base64_and_never_printed() {
        let op = ToHome::Notify {
            sub: 1,
            bytes: B64(b"SECRET".to_vec()),
        };
        let json = serde_json::to_string(&op).unwrap();
        assert_eq!(json, r#"{"t":"notify","sub":1,"bytes":"U0VDUkVU"}"#);
        assert_eq!(format!("{:?}", B64(b"SECRET".to_vec())), "<6 bytes>");
        let back: ToHome = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, ToHome::Notify { bytes, .. } if bytes.0 == b"SECRET"));
        let uuid = serde_json::to_string(&WireUuid(vendor())).unwrap();
        assert_eq!(uuid, r#""5f6d4f53-5f52-5043-5f53-56435f49445f""#);
        assert!(serde_json::from_str::<WireUuid>(r#""nope""#).is_err());
    }
}
