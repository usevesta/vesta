//! The pairing link shown as a QR code on the wall panel.
//!
//! ```text
//! https://<pairing domain>/p#<base64url(payload)>
//! payload = version (1) ‖ hub EndpointId (32) ‖ secret (16) ‖ LAN address hints
//! hint    = 4 ‖ IPv4 (4) ‖ port (2, big endian)
//!         | 6 ‖ IPv6 (16) ‖ port (2, big endian)
//! ```
//!
//! The part after `#` never reaches a server. The link holds the pairing
//! secret, so it is never logged and `Debug` never prints it.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use iroh::EndpointId;
use subtle::ConstantTimeEq;

use crate::RandomError;

/// The only payload version this build writes and reads.
pub const PAYLOAD_VERSION: u8 = 1;
/// Where the QR code's link points by default: a static page of the project
/// that only explains how to install VESTA (`pairing.md`, "QR payload").
pub const DEFAULT_PAIRING_DOMAIN: &str = "pair.usevesta.com";
/// Bytes of a pairing secret (128 bits).
pub const SECRET_LEN: usize = 16;
/// A link never carries more address hints than this.
pub const MAX_ADDR_HINTS: usize = 8;

const KEY_LEN: usize = 32;
const FIXED_LEN: usize = 1 + KEY_LEN + SECRET_LEN;
const HINT_V4: u8 = 4;
const HINT_V6: u8 = 6;
/// Longest payload: fixed part plus [`MAX_ADDR_HINTS`] IPv6 hints.
const MAX_PAYLOAD_LEN: usize = FIXED_LEN + MAX_ADDR_HINTS * 19;

/// The single-use secret in a pairing link: 128 bits from the OS CSPRNG.
/// Compared in constant time, never printed.
#[derive(Clone)]
pub struct PairingSecret([u8; SECRET_LEN]);

impl PairingSecret {
    /// A fresh secret from the operating system's CSPRNG.
    pub fn generate() -> Result<Self, RandomError> {
        let mut bytes = [0u8; SECRET_LEN];
        crate::os_random(&mut bytes)?;
        Ok(Self(bytes))
    }

    pub fn from_bytes(bytes: [u8; SECRET_LEN]) -> Self {
        Self(bytes)
    }

    /// The raw bytes, for the wire and the link only.
    pub(crate) fn expose(&self) -> &[u8; SECRET_LEN] {
        &self.0
    }

    /// Constant-time equality.
    pub fn ct_eq(&self, other: &Self) -> subtle::Choice {
        self.0.ct_eq(&other.0)
    }
}

impl fmt::Debug for PairingSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairingSecret(<redacted>)")
    }
}

/// Everything a phone needs to join a home, as carried by the QR code.
#[derive(Clone)]
pub struct PairingPayload {
    /// The home's public key: the only key the phone will talk to.
    pub hub: EndpointId,
    pub secret: PairingSecret,
    /// Where the home answers on the home network.
    pub addrs: Vec<SocketAddr>,
}

impl fmt::Debug for PairingPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingPayload")
            .field("hub", &"<redacted>")
            .field("secret", &"<redacted>")
            .field("addrs", &self.addrs.len())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PayloadError {
    #[error("not a pairing link")]
    NotALink,
    #[error("the pairing link is damaged")]
    Malformed,
    #[error("the pairing link was made by a newer version")]
    UnknownVersion,
    #[error("the pairing link holds too many addresses")]
    TooManyAddrs,
    #[error("the pairing domain is not a host name")]
    InvalidDomain,
}

impl PairingPayload {
    /// The binary payload. Only the first [`MAX_ADDR_HINTS`] addresses are
    /// kept, so the QR code stays easy to scan.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MAX_PAYLOAD_LEN);
        out.push(PAYLOAD_VERSION);
        out.extend_from_slice(self.hub.as_bytes());
        out.extend_from_slice(self.secret.expose());
        for addr in self.addrs.iter().take(MAX_ADDR_HINTS) {
            match addr.ip() {
                IpAddr::V4(ip) => {
                    out.push(HINT_V4);
                    out.extend_from_slice(&ip.octets());
                }
                IpAddr::V6(ip) => {
                    out.push(HINT_V6);
                    out.extend_from_slice(&ip.octets());
                }
            }
            out.extend_from_slice(&addr.port().to_be_bytes());
        }
        out
    }

    /// Strict: every byte must belong to the format.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PayloadError> {
        let (&version, rest) = bytes.split_first().ok_or(PayloadError::Malformed)?;
        if version != PAYLOAD_VERSION {
            return Err(PayloadError::UnknownVersion);
        }
        let (key, rest) = take::<KEY_LEN>(rest)?;
        let hub = EndpointId::from_bytes(&key).map_err(|_| PayloadError::Malformed)?;
        let (secret, mut rest) = take::<SECRET_LEN>(rest)?;

        let mut addrs = Vec::new();
        while let Some((&kind, tail)) = rest.split_first() {
            if addrs.len() == MAX_ADDR_HINTS {
                return Err(PayloadError::TooManyAddrs);
            }
            let (ip, tail) = match kind {
                HINT_V4 => {
                    let (ip, tail) = take::<4>(tail)?;
                    (IpAddr::V4(Ipv4Addr::from(ip)), tail)
                }
                HINT_V6 => {
                    let (ip, tail) = take::<16>(tail)?;
                    (IpAddr::V6(Ipv6Addr::from(ip)), tail)
                }
                _ => return Err(PayloadError::Malformed),
            };
            let (port, tail) = take::<2>(tail)?;
            let port = u16::from_be_bytes(port);
            if port == 0 {
                return Err(PayloadError::Malformed);
            }
            addrs.push(SocketAddr::new(ip, port));
            rest = tail;
        }
        Ok(Self {
            hub,
            secret: PairingSecret(secret),
            addrs,
        })
    }

    /// `https://<domain>/p#<payload>`: the text of the QR code.
    pub fn to_link(&self, domain: &str) -> Result<String, PayloadError> {
        if !is_host(domain) {
            return Err(PayloadError::InvalidDomain);
        }
        Ok(format!(
            "https://{domain}/p#{}",
            URL_SAFE_NO_PAD.encode(self.to_bytes())
        ))
    }

    /// Reads a scanned link. The domain is not checked against a list: it
    /// is a convenience for opening the app, never a security check (the
    /// phone only ever talks to the key inside the payload).
    pub fn from_link(link: &str) -> Result<Self, PayloadError> {
        let rest = link
            .trim()
            .strip_prefix("https://")
            .ok_or(PayloadError::NotALink)?;
        let (host, rest) = rest.split_once('/').ok_or(PayloadError::NotALink)?;
        if !is_host(host) {
            return Err(PayloadError::NotALink);
        }
        let fragment = rest.strip_prefix("p#").ok_or(PayloadError::NotALink)?;
        // Longest base64url text of a valid payload; refuse before decoding.
        if fragment.is_empty() || fragment.len() > MAX_PAYLOAD_LEN.div_ceil(3) * 4 {
            return Err(PayloadError::Malformed);
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(fragment)
            .map_err(|_| PayloadError::Malformed)?;
        Self::from_bytes(&bytes)
    }
}

/// An address that can only belong to the home network or to this device:
/// private IPv4 (RFC 1918), IPv6 unique-local, link-local, loopback.
/// Pairing is only offered to, and only attempted at, such addresses, so a
/// photographed code is useless from the internet even if the router
/// forwards the port or lets IPv6 through.
///
/// Never iroh's own mapped addresses ([`is_iroh_mapped`]), although they
/// are unique-local: no device has one, and iroh reports one only for a
/// sender it could not place.
pub fn is_home_network(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(v4) => is_home_network(IpAddr::V4(v4)),
            None => {
                (ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local())
                    && !is_iroh_mapped(IpAddr::V6(ip))
            }
        },
    }
}

/// The unique-local range iroh 1.5 numbers its own stand-in addresses in
/// (`socket/mapped_addrs.rs`: `fd15:70a:510b::/48`). They stand for a
/// relayed sender or a custom transport inside iroh, and
/// `Incoming::remote_addr` falls back to one when it cannot tell where a
/// connection comes from: never a device on the home network.
pub(crate) fn is_iroh_mapped(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(_) => false,
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd15, 0x070a, 0x510b],
    }
}

/// `ip` is a global IPv6 address in the same /64 as one of `own` (a home
/// network with global IPv6 addresses: its devices share that prefix, and
/// nobody outside has an address in it).
pub(crate) fn in_own_prefix(ip: IpAddr, own: &[IpAddr]) -> bool {
    let IpAddr::V6(ip) = ip else {
        return false;
    };
    if ip.to_ipv4_mapped().is_some() || ip.is_unspecified() || is_iroh_mapped(IpAddr::V6(ip)) {
        return false;
    }
    own.iter().any(|own| match own {
        IpAddr::V6(own) => {
            !own.is_unspecified()
                && !own.is_loopback()
                && !is_iroh_mapped(IpAddr::V6(*own))
                && own.segments()[..4] == ip.segments()[..4]
        }
        IpAddr::V4(_) => false,
    })
}

/// An address a home may tell its phones to come home to, as its code
/// would carry it: on the home network, with a port, and not link-local
/// IPv6 (which needs a zone an address cannot carry).
pub(crate) fn is_home_hint(addr: &SocketAddr) -> bool {
    is_home_network(addr.ip())
        && !addr.ip().is_unspecified()
        && addr.port() != 0
        && !matches!(addr.ip(), IpAddr::V6(ip) if ip.is_unicast_link_local())
}

fn take<const N: usize>(bytes: &[u8]) -> Result<([u8; N], &[u8]), PayloadError> {
    let (head, tail) = bytes
        .split_first_chunk::<N>()
        .ok_or(PayloadError::Malformed)?;
    Ok((*head, tail))
}

/// A plain host name, optionally with a port: nothing that could smuggle a
/// path, credentials or a second fragment into the link.
fn is_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn payload(addrs: &[&str]) -> PairingPayload {
        PairingPayload {
            hub: crate::new_secret_key().unwrap().public(),
            secret: PairingSecret::from_bytes([7; SECRET_LEN]),
            addrs: addrs.iter().map(|a| a.parse().unwrap()).collect(),
        }
    }

    #[test]
    fn only_home_network_addresses_count_as_home() {
        for home in [
            "10.0.0.7",
            "172.16.4.2",
            "172.31.255.254",
            "192.168.1.20",
            "169.254.10.1",
            "127.0.0.1",
            "::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "::ffff:192.168.1.20",
        ] {
            assert!(is_home_network(home.parse().unwrap()), "{home}");
        }
        for elsewhere in [
            "203.0.113.5",
            "8.8.8.8",
            "172.32.0.1",
            "100.64.0.1",
            "0.0.0.0",
            "2001:db8::10",
            "2a00:1450::1",
            "::",
            "::ffff:203.0.113.5",
        ] {
            assert!(!is_home_network(elsewhere.parse().unwrap()), "{elsewhere}");
        }
    }

    /// iroh's stand-in addresses for relayed senders and custom transports
    /// are unique-local, and still never the home network: a gate that took
    /// one for a device at home would let a sender it could not place in.
    #[test]
    fn irohs_own_addresses_are_never_the_home_network() {
        for mapped in [
            "fd15:70a:510b::1",
            "fd15:70a:510b:1::2a",
            "fd15:70a:510b:3:ffff:ffff:ffff:ffff",
        ] {
            let ip = mapped.parse().unwrap();
            assert!(is_iroh_mapped(ip), "{mapped}");
            assert!(!is_home_network(ip), "{mapped}");
        }
        // Its neighbours are ordinary unique-local addresses.
        for neighbour in ["fd15:70a:510c::1", "fd15:70b:510b::1", "fd16:70a:510b::1"] {
            let ip = neighbour.parse().unwrap();
            assert!(!is_iroh_mapped(ip), "{neighbour}");
            assert!(is_home_network(ip), "{neighbour}");
        }
    }

    #[test]
    fn link_round_trips() {
        let original = payload(&["192.0.2.10:4433", "[2001:db8::10]:4433"]);
        let link = original.to_link(DEFAULT_PAIRING_DOMAIN).unwrap();
        assert!(link.starts_with("https://pair.usevesta.com/p#"));
        // base64url without padding: safe inside a URL fragment.
        let fragment = link.split_once('#').unwrap().1;
        assert!(
            fragment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );

        let read = PairingPayload::from_link(&link).unwrap();
        assert_eq!(read.hub, original.hub);
        assert!(bool::from(read.secret.ct_eq(&original.secret)));
        assert_eq!(read.addrs, original.addrs);
    }

    #[test]
    fn link_without_hints_round_trips() {
        let original = payload(&[]);
        let read = PairingPayload::from_link(&original.to_link("example.org").unwrap()).unwrap();
        assert_eq!(read.hub, original.hub);
        assert!(read.addrs.is_empty());
        assert_eq!(original.to_bytes().len(), FIXED_LEN);
    }

    #[test]
    fn every_truncation_is_refused() {
        let bytes = payload(&["192.0.2.10:4433", "[2001:db8::10]:4433"]).to_bytes();
        // The only shorter prefixes that are valid end exactly after the
        // secret or after a whole hint.
        let valid = [FIXED_LEN, FIXED_LEN + 7, bytes.len()];
        for len in 0..bytes.len() {
            let result = PairingPayload::from_bytes(&bytes[..len]);
            assert_eq!(result.is_ok(), valid.contains(&len), "length {len}");
        }
    }

    #[test]
    fn unknown_version_is_refused() {
        let mut bytes = payload(&[]).to_bytes();
        bytes[0] = 2;
        assert_eq!(
            PairingPayload::from_bytes(&bytes).unwrap_err(),
            PayloadError::UnknownVersion
        );
        bytes[0] = 0;
        assert_eq!(
            PairingPayload::from_bytes(&bytes).unwrap_err(),
            PayloadError::UnknownVersion
        );
    }

    #[test]
    fn garbage_is_refused() {
        let mut bytes = payload(&["192.0.2.10:4433"]).to_bytes();
        // Unknown hint kind.
        bytes[FIXED_LEN] = 9;
        assert_eq!(
            PairingPayload::from_bytes(&bytes).unwrap_err(),
            PayloadError::Malformed
        );
        // Trailing byte after a whole hint.
        let mut bytes = payload(&["192.0.2.10:4433"]).to_bytes();
        bytes.push(0);
        assert!(PairingPayload::from_bytes(&bytes).is_err());
        // Port 0.
        let mut bytes = payload(&["192.0.2.10:4433"]).to_bytes();
        let len = bytes.len();
        bytes[len - 2..].fill(0);
        assert!(PairingPayload::from_bytes(&bytes).is_err());
        // Too many hints.
        let mut bytes = payload(&[]).to_bytes();
        for _ in 0..=MAX_ADDR_HINTS {
            bytes.extend_from_slice(&[HINT_V4, 192, 0, 2, 1, 0x11, 0x51]);
        }
        assert_eq!(
            PairingPayload::from_bytes(&bytes).unwrap_err(),
            PayloadError::TooManyAddrs
        );
        assert!(PairingPayload::from_bytes(&[]).is_err());
        assert!(PairingPayload::from_bytes(&[0xff; 200]).is_err());
    }

    #[test]
    fn links_that_are_not_ours_are_refused() {
        let good = payload(&[]).to_link("example.org").unwrap();
        let fragment = good.split_once('#').unwrap().1;
        for bad in [
            String::new(),
            "hello".to_owned(),
            format!("http://example.org/p#{fragment}"),
            format!("https://example.org/q#{fragment}"),
            format!("https://example.org/p?x=1#{fragment}"),
            format!("https://user@example.org/p#{fragment}"),
            format!("https:///p#{fragment}"),
            "https://example.org/p#".to_owned(),
            "https://example.org/p#not base64!".to_owned(),
            format!("https://example.org/p#{fragment}="),
            format!("https://example.org/p#{}", "A".repeat(4000)),
        ] {
            assert!(PairingPayload::from_link(&bad).is_err(), "{bad}");
        }
        assert_eq!(
            payload(&[]).to_link("exa mple/..").unwrap_err(),
            PayloadError::InvalidDomain
        );
    }

    #[test]
    fn only_the_first_hints_are_written() {
        let addrs: Vec<String> = (1..=12).map(|i| format!("192.0.2.{i}:4433")).collect();
        let refs: Vec<&str> = addrs.iter().map(String::as_str).collect();
        let read = PairingPayload::from_bytes(&payload(&refs).to_bytes()).unwrap();
        assert_eq!(read.addrs.len(), MAX_ADDR_HINTS);
    }

    #[test]
    fn debug_never_prints_the_secret_or_the_key() {
        let p = payload(&["192.0.2.10:4433"]);
        let text = format!("{p:?} {:?}", p.secret);
        assert!(!text.contains("07"), "{text}");
        assert!(!text.contains(&p.hub.to_string()), "{text}");
        assert!(text.contains("redacted"));
    }

    #[test]
    fn secrets_are_random_and_compared_in_constant_time() {
        let a = PairingSecret::generate().unwrap();
        let b = PairingSecret::generate().unwrap();
        assert!(!bool::from(a.ct_eq(&b)));
        assert!(bool::from(a.ct_eq(&a.clone())));
    }
}
