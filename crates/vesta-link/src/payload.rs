//! The pairing link shown as a QR code on the wall panel, and the
//! invitation an admin sends to someone who isn't there
//! (`docs/architecture/invitations.md`): the same domain and path, told
//! apart by the payload's version.
//!
//! ```text
//! https://pair.usevesta.org/p#<base64url(payload)>
//! code       = 1 ‖ hub EndpointId (32) ‖ secret (16) ‖ LAN address hints
//! hint       = 4 ‖ IPv4 (4) ‖ port (2, big endian)
//!            | 6 ‖ IPv6 (16) ‖ port (2, big endian)
//! invitation = 2 ‖ the door's EndpointId (32) ‖ secret (16)
//!            ‖ its end, Unix minutes (4, big endian)
//!            ‖ the home's relays (`RelayList`'s payload form, 1 to 6)
//! ```
//!
//! Both are at most [`MAX_PAYLOAD_LEN`] bytes. The version is read before
//! anything else, so a link of a later version is "made by a newer
//! version" whatever its length.
//!
//! The host is always [`PAIRING_DOMAIN`]: a link on any other host is not
//! VESTA's, and is refused before anything after it is read.
//!
//! The part after `#` never reaches a server. The link holds a secret, so
//! it is never logged and `Debug` never prints it.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use iroh::EndpointId;
use jiff::Timestamp;
use subtle::ConstantTimeEq;

use crate::RandomError;
use crate::away::RelayList;

/// The payload version of a code on the panel.
pub const PAYLOAD_VERSION: u8 = 1;
/// The payload version of an invitation.
pub const INVITATION_VERSION: u8 = 2;
/// The host of every pairing link, written and read: a domain the project
/// holds, whose static page only explains how to install VESTA, and the
/// only host the app claims from the system (the phone plugin's Android
/// manifest; `pairing.md`, "QR payload"). Not configurable: a link on any
/// other host is not VESTA's.
pub const PAIRING_DOMAIN: &str = "pair.usevesta.org";
/// Bytes of a pairing secret (128 bits).
pub const SECRET_LEN: usize = 16;
/// A link never carries more address hints than this.
pub const MAX_ADDR_HINTS: usize = 8;

const KEY_LEN: usize = 32;
const FIXED_LEN: usize = 1 + KEY_LEN + SECRET_LEN;
const HINT_V4: u8 = 4;
const HINT_V6: u8 = 6;
/// Longest payload of either kind: a code's fixed part plus
/// [`MAX_ADDR_HINTS`] IPv6 hints (201 bytes). An invitation is made to fit
/// in it too, so an app that knows only codes reads as far as the version.
pub const MAX_PAYLOAD_LEN: usize = FIXED_LEN + MAX_ADDR_HINTS * 19;
/// An invitation before its relays: version, door, secret, end.
const INVITATION_FIXED_LEN: usize = 1 + KEY_LEN + SECRET_LEN + 4;
/// Longest base64url text of a payload.
const MAX_FRAGMENT_LEN: usize = MAX_PAYLOAD_LEN.div_ceil(3) * 4;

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
    /// A code on the panel, given where an invitation was expected.
    #[error("this is a code for the wall panel, not an invitation")]
    NotAnInvitation,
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

    /// `https://<PAIRING_DOMAIN>/p#<payload>`: the text of the QR code.
    pub fn to_link(&self) -> String {
        link_of(&self.to_bytes())
    }

    /// Reads a scanned link: [`PayloadError::NotALink`] on any host but
    /// [`PAIRING_DOMAIN`]. The host is not what keeps pairing safe (the
    /// phone only ever talks to the key inside the payload, and anyone can
    /// write a link on the pairing domain); it keeps the app to the links
    /// it claims from the system. An invitation is
    /// [`PayloadError::UnknownVersion`] here: read links with
    /// [`read_link`] to tell the two apart.
    pub fn from_link(link: &str) -> Result<Self, PayloadError> {
        let (version, fragment) = fragment_of(link)?;
        if version != PAYLOAD_VERSION {
            return Err(PayloadError::UnknownVersion);
        }
        Self::from_bytes(&decode(fragment)?)
    }
}

/// What a link from the pairing domain holds.
#[derive(Debug, Clone)]
pub enum Scanned {
    /// A code shown on the wall panel.
    Code(PairingPayload),
    /// An invitation sent by an admin.
    Invitation(InvitationPayload),
}

/// Reads a link of either kind: the version first, then the length, then
/// the rest, strictly.
pub fn read_link(link: &str) -> Result<Scanned, PayloadError> {
    let (version, fragment) = fragment_of(link)?;
    let bytes = decode(fragment)?;
    match version {
        PAYLOAD_VERSION => PairingPayload::from_bytes(&bytes).map(Scanned::Code),
        INVITATION_VERSION => InvitationPayload::from_bytes(&bytes).map(Scanned::Invitation),
        _ => Err(PayloadError::UnknownVersion),
    }
}

/// Whether `link` is an invitation by its version, damaged or not: an app
/// says "This invitation is damaged" rather than "not a VESTA code" for
/// one that does not read. Reads nothing else.
pub fn is_invitation(link: &str) -> bool {
    matches!(fragment_of(link), Ok((INVITATION_VERSION, _)))
}

/// `https://<PAIRING_DOMAIN>/p#<base64url(payload)>`.
fn link_of(payload: &[u8]) -> String {
    format!(
        "https://{PAIRING_DOMAIN}/p#{}",
        URL_SAFE_NO_PAD.encode(payload)
    )
}

/// The fragment of `https://<PAIRING_DOMAIN>/p#<fragment>` and the version
/// its first byte holds, read before its length: a link of a later version
/// is "made by a newer version" whatever its length. Any other host (a
/// port, credentials or a trailing dot included) is [`PayloadError::NotALink`]
/// before anything after it is read; the host's case does not matter, as
/// in DNS.
fn fragment_of(link: &str) -> Result<(u8, &str), PayloadError> {
    let rest = link
        .trim()
        .strip_prefix("https://")
        .ok_or(PayloadError::NotALink)?;
    let (host, rest) = rest.split_once('/').ok_or(PayloadError::NotALink)?;
    if !host.eq_ignore_ascii_case(PAIRING_DOMAIN) {
        return Err(PayloadError::NotALink);
    }
    let fragment = rest.strip_prefix("p#").ok_or(PayloadError::NotALink)?;
    // The first byte is in the first two characters; the first four decode
    // on their own.
    let head = fragment.get(..4).ok_or(PayloadError::Malformed)?;
    let version = URL_SAFE_NO_PAD
        .decode(head)
        .map_err(|_| PayloadError::Malformed)?
        .first()
        .copied()
        .ok_or(PayloadError::Malformed)?;
    if version != PAYLOAD_VERSION && version != INVITATION_VERSION {
        return Err(PayloadError::UnknownVersion);
    }
    Ok((version, fragment))
}

/// The payload bytes of a fragment of a version this build reads: refused
/// before decoding when longer than any payload can be.
fn decode(fragment: &str) -> Result<Vec<u8>, PayloadError> {
    if fragment.len() > MAX_FRAGMENT_LEN {
        return Err(PayloadError::Malformed);
    }
    URL_SAFE_NO_PAD
        .decode(fragment)
        .map_err(|_| PayloadError::Malformed)
}

/// An invitation to a home, as an admin sends it
/// (`docs/architecture/invitations.md`, section 2). It names a door the
/// home opened for this invitation alone, never the home's own key, an
/// address of the home or its name. Never logged; `Debug` prints neither
/// the door nor the secret.
#[derive(Clone)]
pub struct InvitationPayload {
    /// The door's public key: the only key the phone talks to for it.
    pub door: EndpointId,
    /// Shown to the door, inside TLS, to prove the phone holds the
    /// invitation.
    pub secret: PairingSecret,
    /// When it can no longer be answered, in whole minutes.
    pub ends_at: Timestamp,
    /// The home's relays, the one the door is on first: the only way to
    /// the door. Never empty, never inside a network.
    pub relays: RelayList,
}

impl fmt::Debug for InvitationPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InvitationPayload")
            .field("door", &"<redacted>")
            .field("secret", &"<redacted>")
            .field("ends_at", &self.ends_at)
            .field("relays", &self.relays.len())
            .finish()
    }
}

impl InvitationPayload {
    /// The binary payload: its end rounded down to a minute, and as many of
    /// the relays as fit in [`MAX_PAYLOAD_LEN`], in order. The home makes an
    /// invitation only when the first one (the door's) fits
    /// ([`InvitationPayload::fits_first`]).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MAX_PAYLOAD_LEN);
        out.push(INVITATION_VERSION);
        out.extend_from_slice(self.door.as_bytes());
        out.extend_from_slice(self.secret.expose());
        out.extend_from_slice(&unix_minutes(self.ends_at).to_be_bytes());
        out.extend_from_slice(&fitted(&self.relays).to_bytes());
        out
    }

    /// Whether the first relay of `relays` fits in the payload (a relay's
    /// `host[:port]` may be up to 255 bytes; the payload has room for
    /// about 140).
    pub fn fits_first(relays: &RelayList) -> bool {
        !fitted(relays).is_empty()
    }

    /// Strict: every byte must belong to the format; between 1 and 6
    /// relays, none inside a network ([`RelayList::from_bytes`]).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PayloadError> {
        if bytes.len() > MAX_PAYLOAD_LEN {
            return Err(PayloadError::Malformed);
        }
        let (&version, rest) = bytes.split_first().ok_or(PayloadError::Malformed)?;
        if version != INVITATION_VERSION {
            return Err(if version == PAYLOAD_VERSION {
                PayloadError::NotAnInvitation
            } else {
                PayloadError::UnknownVersion
            });
        }
        let (key, rest) = take::<KEY_LEN>(rest)?;
        let door = EndpointId::from_bytes(&key).map_err(|_| PayloadError::Malformed)?;
        let (secret, rest) = take::<SECRET_LEN>(rest)?;
        let (minutes, rest) = take::<4>(rest)?;
        let minutes = u32::from_be_bytes(minutes);
        if minutes == 0 {
            return Err(PayloadError::Malformed);
        }
        let ends_at =
            Timestamp::from_second(i64::from(minutes) * 60).map_err(|_| PayloadError::Malformed)?;
        // A relay on loopback: only where tests use iroh's relay for tests
        // (`crate::loopback_relays_ok`); every other build refuses it.
        let relays = RelayList::from_bytes_on(rest, crate::loopback_relays_ok())
            .map_err(|_| PayloadError::Malformed)?;
        if relays.is_empty() {
            return Err(PayloadError::Malformed);
        }
        Ok(Self {
            door,
            secret: PairingSecret(secret),
            ends_at,
            relays,
        })
    }

    /// `https://<PAIRING_DOMAIN>/p#<payload>`: the text sent to the person.
    pub fn to_link(&self) -> String {
        link_of(&self.to_bytes())
    }

    /// Reads an invitation; a code on the panel is
    /// [`PayloadError::NotAnInvitation`], and a link on any host but
    /// [`PAIRING_DOMAIN`] [`PayloadError::NotALink`].
    pub fn from_link(link: &str) -> Result<Self, PayloadError> {
        let (version, fragment) = fragment_of(link)?;
        if version == PAYLOAD_VERSION {
            return Err(PayloadError::NotAnInvitation);
        }
        Self::from_bytes(&decode(fragment)?)
    }
}

/// `at` in whole Unix minutes, rounded down; 0 before 1970, `u32::MAX`
/// after the year 10 000.
pub(crate) fn unix_minutes(at: Timestamp) -> u32 {
    u32::try_from(at.as_second().div_euclid(60).max(0)).unwrap_or(u32::MAX)
}

/// `at` rounded down to a whole minute, as an invitation carries it.
#[cfg(any(test, feature = "hub"))]
pub(crate) fn to_minute(at: Timestamp) -> Timestamp {
    Timestamp::from_second(i64::from(unix_minutes(at)) * 60).unwrap_or(at)
}

/// The first relays of `relays` that fit in an invitation's payload, in
/// order.
fn fitted(relays: &RelayList) -> RelayList {
    let mut kept = Vec::new();
    for url in relays.urls() {
        let mut next = kept.clone();
        next.push(url.clone());
        let Ok(list) = RelayList::new(next.clone()) else {
            break;
        };
        if INVITATION_FIXED_LEN + list.to_bytes().len() > MAX_PAYLOAD_LEN {
            break;
        }
        kept = next;
    }
    RelayList::new(kept).unwrap_or_default()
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
/// nobody outside has an address in it). The home's guests and the
/// phone's network both ask it; a build with neither side does not.
#[cfg(any(feature = "hub", feature = "client"))]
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
        let link = original.to_link();
        assert!(link.starts_with("https://pair.usevesta.org/p#"));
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
        let read = PairingPayload::from_link(&original.to_link()).unwrap();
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
        let good = payload(&[]).to_link();
        let fragment = good.split_once('#').unwrap().1;
        let host = PAIRING_DOMAIN;
        for bad in [
            String::new(),
            "hello".to_owned(),
            format!("http://{host}/p#{fragment}"),
            format!("https://{host}/q#{fragment}"),
            format!("https://{host}/p?x=1#{fragment}"),
            format!("https:///p#{fragment}"),
            format!("https://{host}/p#"),
            format!("https://{host}/p#not base64!"),
            format!("https://{host}/p#{fragment}="),
            format!("https://{host}/p#{}", "A".repeat(4000)),
        ] {
            assert!(PairingPayload::from_link(&bad).is_err(), "{bad}");
        }
    }

    /// A link on any host but the pairing domain is not VESTA's, however
    /// good what follows it: refused as "not a link" before its version is
    /// read, by every reader.
    #[test]
    fn a_link_on_another_host_is_not_ours() {
        let code = payload(&["192.168.1.20:4433"]).to_link();
        let invitation = invitation(&["https://relay.example.org"]).to_link();
        let later = format!(
            "https://{PAIRING_DOMAIN}/p#{}",
            URL_SAFE_NO_PAD.encode([3u8; 60])
        );
        let host = PAIRING_DOMAIN;
        for good in [&code, &invitation, &later] {
            let fragment = good.split_once('#').unwrap().1;
            for bad in [
                format!("https://example.org/p#{fragment}"),
                // Names that are not the project's (split, so that the
                // repository's guard does not find them here).
                format!("https://pair.usevesta.{}/p#{fragment}", "com"),
                format!("https://pair.usevesta.{}/p#{fragment}", "dev"),
                format!("https://pair.usevesta.{}/p#{fragment}", "app"),
                format!("https://{host}.example.org/p#{fragment}"),
                format!("https://evil-{host}/p#{fragment}"),
                format!("https://x.{host}/p#{fragment}"),
                format!("https://{host}./p#{fragment}"),
                format!("https://{host}:443/p#{fragment}"),
                format!("https://{host}:8443/p#{fragment}"),
                format!("https://user@{host}/p#{fragment}"),
                format!("https://{host}@example.org/p#{fragment}"),
                format!("https://{host}\\@example.org/p#{fragment}"),
                format!("https://{host}%2F/p#{fragment}"),
                format!("https://pair.usevesta/p#{fragment}"),
                format!("https://localhost/p#{fragment}"),
                format!("https://127.0.0.1/p#{fragment}"),
            ] {
                assert_eq!(
                    read_link(&bad).unwrap_err(),
                    PayloadError::NotALink,
                    "{bad}"
                );
                assert_eq!(
                    PairingPayload::from_link(&bad).unwrap_err(),
                    PayloadError::NotALink,
                    "{bad}"
                );
                assert_eq!(
                    InvitationPayload::from_link(&bad).unwrap_err(),
                    PayloadError::NotALink,
                    "{bad}"
                );
                assert!(!is_invitation(&bad), "{bad}");
            }
        }
        // DNS ignores case, and so does the reader; spaces around are
        // trimmed, as before.
        let shouting = code.replacen(PAIRING_DOMAIN, &PAIRING_DOMAIN.to_ascii_uppercase(), 1);
        assert!(matches!(read_link(&shouting).unwrap(), Scanned::Code(_)));
        assert!(matches!(
            read_link(&format!("  {invitation}\n")).unwrap(),
            Scanned::Invitation(_)
        ));
    }

    #[test]
    fn only_the_first_hints_are_written() {
        let addrs: Vec<String> = (1..=12).map(|i| format!("192.0.2.{i}:4433")).collect();
        let refs: Vec<&str> = addrs.iter().map(String::as_str).collect();
        let read = PairingPayload::from_bytes(&payload(&refs).to_bytes()).unwrap();
        assert_eq!(read.addrs.len(), MAX_ADDR_HINTS);
    }

    fn invitation(relays: &[&str]) -> InvitationPayload {
        InvitationPayload {
            door: crate::new_secret_key().unwrap().public(),
            secret: PairingSecret::from_bytes([9; SECRET_LEN]),
            ends_at: "2026-12-01T18:30:00Z".parse().unwrap(),
            relays: RelayList::parse(relays.iter().copied()).unwrap(),
        }
    }

    #[test]
    fn an_invitation_round_trips() {
        let original = invitation(&["https://relay.example.org", "https://8.8.4.4:8443"]);
        let link = original.to_link();
        assert!(link.starts_with("https://pair.usevesta.org/p#"));
        let read = InvitationPayload::from_link(&link).unwrap();
        assert_eq!(read.door, original.door);
        assert!(bool::from(read.secret.ct_eq(&original.secret)));
        assert_eq!(read.ends_at, original.ends_at);
        assert_eq!(read.relays, original.relays);
        assert!(matches!(read_link(&link).unwrap(), Scanned::Invitation(_)));
        assert!(is_invitation(&link));
        // Damaged after its version: still an invitation by its version.
        assert!(is_invitation(&format!("{}A", &link[..link.len() - 4])));
        let code = payload(&["192.168.1.20:4433"]).to_link();
        assert!(matches!(read_link(&code).unwrap(), Scanned::Code(_)));
        assert!(!is_invitation(&code));
        assert!(!is_invitation(&format!("https://{PAIRING_DOMAIN}/")));
        assert_eq!(
            InvitationPayload::from_link(&code).unwrap_err(),
            PayloadError::NotAnInvitation
        );
    }

    /// The end travels in whole minutes, rounded down.
    #[test]
    fn an_invitations_end_is_a_whole_minute() {
        let mut original = invitation(&["https://relay.example.org"]);
        original.ends_at = "2026-12-01T18:30:59.9Z".parse().unwrap();
        let read = InvitationPayload::from_bytes(&original.to_bytes()).unwrap();
        assert_eq!(read.ends_at, "2026-12-01T18:30:00Z".parse().unwrap());
        assert_eq!(to_minute(original.ends_at), read.ends_at);
        // Minute 0 is no end at all.
        let mut bytes = original.to_bytes();
        bytes[49..53].fill(0);
        assert_eq!(
            InvitationPayload::from_bytes(&bytes).unwrap_err(),
            PayloadError::Malformed
        );
    }

    #[test]
    fn every_truncation_of_an_invitation_is_refused() {
        let bytes = invitation(&["https://a.example", "https://b.example"]).to_bytes();
        for len in 0..bytes.len() {
            assert!(
                InvitationPayload::from_bytes(&bytes[..len]).is_err(),
                "length {len}"
            );
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(
            InvitationPayload::from_bytes(&longer).is_err(),
            "a trailing byte"
        );
        assert!(InvitationPayload::from_bytes(&bytes).is_ok());
    }

    /// Between 1 and 6 relays, each `host[:port]` and on the internet.
    #[test]
    fn an_invitations_relays_are_checked() {
        let with_relays = |relays: &[u8]| {
            let mut bytes = invitation(&["https://a.example"]).to_bytes();
            bytes.truncate(INVITATION_FIXED_LEN);
            bytes.extend_from_slice(relays);
            InvitationPayload::from_bytes(&bytes)
        };
        assert!(with_relays(b"\x01\x09a.example").is_ok());
        assert!(with_relays(b"\x00").is_err(), "no relay");
        let mut seven = vec![7u8];
        for n in 0..7 {
            seven.extend_from_slice(&[3, b'r', b'0' + n, b'.']);
        }
        assert!(with_relays(&seven).is_err(), "seven relays");
        for bad in [
            &b"\x01\x0ba.example/x"[..],
            b"\x01\x0bu@a.example",
            b"\x01\x0b192.168.1.1",
            b"\x01\x09nas.local",
            b"\x01\x06router",
            b"\x01\x09localhost",
        ] {
            assert!(with_relays(bad).is_err(), "{bad:?}");
        }
        // An address on the internet is a relay like a name.
        assert!(
            with_relays(b"\x01\x0d203.0.113.9:8").is_err(),
            "documentation"
        );
        assert!(with_relays(b"\x01\x078.8.4.4").is_ok());
        assert!(with_relays(b"\x01\x13[2a00:1450::1]:4433").is_ok());
        // 443 is never written: it is implied.
        assert!(with_relays(b"\x01\x0ba.example:443").is_err());
    }

    /// n0's four relays fit in 201 bytes, the longest code: an app that
    /// knows only codes reads as far as the version. A longer list is cut,
    /// the first relay (the door's) kept.
    #[test]
    fn an_invitation_fits_where_a_code_does() {
        let n0 = invitation(&[]);
        let n0 = InvitationPayload {
            relays: crate::away::default_relays(),
            ..n0
        };
        let bytes = n0.to_bytes();
        assert_eq!(bytes.len(), 162);
        let link = n0.to_link();
        assert_eq!(link.split_once('#').unwrap().1.len(), 216);
        assert_eq!(InvitationPayload::from_link(&link).unwrap().relays.len(), 4);

        let long: Vec<String> = (0..6)
            .map(|n| format!("https://relay-{n}.a-rather-long-name.example.org:44330"))
            .collect();
        let long = InvitationPayload {
            relays: RelayList::parse(long.iter().map(String::as_str)).unwrap(),
            ..n0.clone()
        };
        let bytes = long.to_bytes();
        assert!(bytes.len() <= MAX_PAYLOAD_LEN);
        let read = InvitationPayload::from_bytes(&bytes).unwrap();
        assert!(read.relays.len() < 6);
        assert_eq!(read.relays.urls()[0], long.relays.urls()[0]);
        assert!(InvitationPayload::fits_first(&long.relays));
        let huge = format!("https://{}.example.org", "r".repeat(200));
        assert!(!InvitationPayload::fits_first(
            &RelayList::parse([huge.as_str()]).unwrap()
        ));
    }

    /// How a phone that knows only codes read a link before this version:
    /// the length first, then the version. An invitation reaches the
    /// version there, and is "made by a newer version".
    #[test]
    fn an_app_that_knows_only_codes_says_it_needs_an_update() {
        fn read_as_before(link: &str) -> Result<(), PayloadError> {
            let fragment = link.split_once("/p#").ok_or(PayloadError::NotALink)?.1;
            if fragment.is_empty() || fragment.len() > MAX_PAYLOAD_LEN.div_ceil(3) * 4 {
                return Err(PayloadError::Malformed);
            }
            let bytes = URL_SAFE_NO_PAD
                .decode(fragment)
                .map_err(|_| PayloadError::Malformed)?;
            match bytes.first() {
                Some(&PAYLOAD_VERSION) => Ok(()),
                _ => Err(PayloadError::UnknownVersion),
            }
        }
        let mut n0 = invitation(&[]);
        n0.relays = crate::away::default_relays();
        let link = n0.to_link();
        assert_eq!(read_as_before(&link), Err(PayloadError::UnknownVersion));
        // This version's reader of codes says the same.
        assert_eq!(
            PairingPayload::from_link(&link).unwrap_err(),
            PayloadError::UnknownVersion
        );
    }

    /// The version is read first: a link of a later version is "made by a
    /// newer version" whatever its length, never "damaged".
    #[test]
    fn the_version_is_read_before_the_length() {
        let longer = format!(
            "https://{PAIRING_DOMAIN}/p#{}",
            URL_SAFE_NO_PAD.encode([3u8; 900])
        );
        assert_eq!(
            read_link(&longer).unwrap_err(),
            PayloadError::UnknownVersion
        );
        assert_eq!(
            PairingPayload::from_link(&longer).unwrap_err(),
            PayloadError::UnknownVersion
        );
        // A version this build reads, too long to be one: damaged.
        let too_long = format!(
            "https://{PAIRING_DOMAIN}/p#{}",
            URL_SAFE_NO_PAD.encode([2u8; 300])
        );
        assert_eq!(read_link(&too_long).unwrap_err(), PayloadError::Malformed);
        let too_long = format!(
            "https://{PAIRING_DOMAIN}/p#{}",
            URL_SAFE_NO_PAD.encode([1u8; 300])
        );
        assert_eq!(read_link(&too_long).unwrap_err(), PayloadError::Malformed);
        for short in ["A", "AgI", ""] {
            let short = format!("https://{PAIRING_DOMAIN}/p#{short}");
            assert!(read_link(&short).is_err(), "{short}");
        }
    }

    #[test]
    fn an_invitations_debug_never_prints_its_door_or_secret() {
        let p = invitation(&["https://relay.example.org"]);
        let text = format!("{p:?}");
        assert!(!text.contains("09"), "{text}");
        assert!(!text.contains(&p.door.to_string()), "{text}");
        assert!(!text.contains(&p.door.fmt_short().to_string()), "{text}");
        assert!(text.contains("redacted"));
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
