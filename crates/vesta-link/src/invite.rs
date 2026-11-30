//! What both sides of an invitation compute
//! (`docs/architecture/invitations.md`, section 4, "The exchange"): the
//! door's commitment to its value, the six digits both sides show or
//! compare, and the tag by which a phone recognises a home it already has.
//!
//! Standard primitives only (SHA-256, HMAC-SHA256), each input prefixed
//! with its purpose and version, as `lookup` does.

// The home and the phone each use their half of it.
#![cfg_attr(not(all(feature = "hub", feature = "client")), allow(dead_code))]

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use iroh::EndpointId;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::RandomError;

/// Bytes of each side's random value.
pub const VALUE_LEN: usize = 16;

/// One side's random value in the exchange: `h` (the door's) or `p` (the
/// phone's).
pub type Value = [u8; VALUE_LEN];

const COMMIT: &[u8] = b"vesta invite commit v1";
const NUMBER: &[u8] = b"vesta invite number v1";
const HOME: &[u8] = b"vesta invite home v1";

/// A fresh value from the operating system's CSPRNG.
pub(crate) fn random_value() -> Result<Value, RandomError> {
    #[cfg(all(test, feature = "client"))]
    if let Some(value) = fixed::next() {
        return Ok(value);
    }
    let mut value = [0u8; VALUE_LEN];
    crate::os_random(&mut value)?;
    Ok(value)
}

/// Tests only: values [`random_value`] hands out instead of random ones,
/// in order, on the thread that set them (a test on tokio's
/// current-thread runtime runs the door and the phone there), so a test
/// of a party in the middle is decided by its inputs, not by one chance in
/// a million.
#[cfg(all(test, feature = "client"))]
pub(crate) mod fixed {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use super::Value;

    thread_local! {
        static VALUES: RefCell<VecDeque<Value>> = const { RefCell::new(VecDeque::new()) };
    }

    pub(crate) fn push(values: impl IntoIterator<Item = Value>) {
        VALUES.with(|queue| queue.borrow_mut().extend(values));
    }

    pub(super) fn next() -> Option<Value> {
        VALUES.with(|queue| queue.borrow_mut().pop_front())
    }
}

/// `c = SHA-256("vesta invite commit v1" ‖ h)`: what the door sends before
/// it sees the phone's value, binding it to `h`.
pub(crate) fn commitment(door_value: &Value) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(COMMIT);
    hash.update(door_value);
    hash.finalize().into()
}

/// Whether `door_value` is the one `commit` was made from (constant time).
pub(crate) fn opens(commit: &[u8; 32], door_value: &Value) -> bool {
    bool::from(commitment(door_value).ct_eq(commit))
}

/// The six digits: the first 4 bytes, big endian, of
/// `SHA-256("vesta invite number v1" ‖ door id ‖ phone key ‖ h ‖ p)`,
/// modulo one million.
pub(crate) fn number(
    door: &EndpointId,
    phone: &EndpointId,
    door_value: &Value,
    phone_value: &Value,
) -> Number {
    let mut hash = Sha256::new();
    hash.update(NUMBER);
    hash.update(door.as_bytes());
    hash.update(phone.as_bytes());
    hash.update(door_value);
    hash.update(phone_value);
    let digest: [u8; 32] = hash.finalize().into();
    let first = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    Number(first % 1_000_000)
}

/// `HMAC-SHA256(key = the home's opaque id, "vesta invite home v1" ‖ door
/// id)`: what a door says about its home. Only a phone that already has
/// the home (and so its opaque id) can recognise it.
pub(crate) fn home_tag(home_id: &str, door: &EndpointId) -> [u8; 32] {
    // HMAC takes keys of any length, so this never fails; the fallback only
    // keeps the function infallible.
    let Ok(mut mac) = <Hmac<Sha256> as KeyInit>::new_from_slice(home_id.as_bytes()) else {
        return [0; 32];
    };
    mac.update(HOME);
    mac.update(door.as_bytes());
    mac.finalize().into_bytes().into()
}

/// The six digits shown on the invited phone and typed by an admin.
/// `Display` writes them as two groups of three ("481 273"), for the
/// phone's screen; `Debug` never prints them, since the home's own copy is
/// shown to nobody.
#[derive(Clone, Copy)]
pub struct Number(u32);

impl Number {
    /// What an admin typed: exactly six digits, with any spaces between
    /// them. Anything else is not a number (and never counts as a wrong
    /// one).
    pub fn parse(typed: &str) -> Option<Self> {
        let mut value = 0u32;
        let mut digits = 0;
        for c in typed.trim().chars() {
            match c {
                ' ' | '\u{a0}' | '\u{202f}' => {}
                '0'..='9' if digits < 6 => {
                    value = value * 10 + (u32::from(c) - u32::from('0'));
                    digits += 1;
                }
                _ => return None,
            }
        }
        (digits == 6).then_some(Self(value))
    }

    /// Constant-time equality.
    pub fn ct_eq(&self, other: &Self) -> bool {
        bool::from(self.0.ct_eq(&other.0))
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:03} {:03}", self.0 / 1000, self.0 % 1000)
    }
}

impl fmt::Debug for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Number(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn key(byte: u8) -> EndpointId {
        iroh::SecretKey::from_bytes(&[byte; 32]).public()
    }

    /// Fixed vectors, computed independently with Python's `hashlib` and
    /// `hmac` from the same inputs (the two public keys are Ed25519's for
    /// the secret keys `[1; 32]` and `[2; 32]`).
    #[test]
    fn the_exchange_matches_independent_vectors() {
        let door = key(1);
        let phone = key(2);
        let h = [0x11; VALUE_LEN];
        let p = [0x22; VALUE_LEN];
        assert_eq!(
            hex(door.as_bytes()),
            "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c"
        );
        assert_eq!(
            hex(phone.as_bytes()),
            "8139770ea87d175f56a35466c34c7ecccb8d8a91b4ee37a25df60f5b8fc9b394"
        );
        assert_eq!(
            hex(&commitment(&h)),
            "979564d16befe2b76bc6f2a39b762d055daa2f0b6ccc277cd8c6239a1435b887"
        );
        assert_eq!(number(&door, &phone, &h, &p).to_string(), "025 532");
        assert_eq!(
            hex(&home_tag("home-id", &door)),
            "b889bccaf93ad6d58dcdb6cfcf3763f8ddae73add941055a254420f7d2e01b8c"
        );
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn a_commitment_opens_only_with_its_value() {
        let h = random_value().unwrap();
        let c = commitment(&h);
        assert!(opens(&c, &h));
        let mut other = h;
        other[0] ^= 1;
        assert!(!opens(&c, &other));
    }

    /// Every input changes the number: the door, the phone's key, and both
    /// values.
    #[test]
    fn the_number_depends_on_everything() {
        let (door, phone) = (key(1), key(2));
        let (h, p) = ([3; VALUE_LEN], [4; VALUE_LEN]);
        let base = number(&door, &phone, &h, &p);
        for other in [
            number(&key(5), &phone, &h, &p),
            number(&door, &key(5), &h, &p),
            number(&door, &phone, &[5; VALUE_LEN], &p),
            number(&door, &phone, &h, &[5; VALUE_LEN]),
        ] {
            assert!(!base.ct_eq(&other));
        }
        assert!(base.ct_eq(&number(&door, &phone, &h, &p)));
    }

    #[test]
    fn the_home_tag_depends_on_the_home_and_the_door() {
        let tag = home_tag("abc", &key(1));
        assert_ne!(tag, home_tag("abd", &key(1)));
        assert_ne!(tag, home_tag("abc", &key(2)));
        assert_eq!(tag, home_tag("abc", &key(1)));
    }

    #[test]
    fn a_typed_number_is_six_digits_and_nothing_else() {
        for (typed, shown) in [
            ("481273", "481 273"),
            ("481 273", "481 273"),
            (" 000 001 ", "000 001"),
            ("4 8 1 2 7 3", "481 273"),
            ("481\u{a0}273", "481 273"),
        ] {
            assert_eq!(Number::parse(typed).unwrap().to_string(), shown, "{typed}");
        }
        for not in [
            "",
            "48127",
            "4812730",
            "481-273",
            "48127a",
            "٤٨١٢٧٣",
            "481 27",
            "+481273",
        ] {
            assert!(Number::parse(not).is_none(), "{not}");
        }
        assert!(!format!("{:?}", Number::parse("481273").unwrap()).contains("481"));
    }
}
