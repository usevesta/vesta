//! Finding a home again on the home network when its address changes
//! (`pairing.md`, "Finding the hub on the home network").
//!
//! A phone first tries the addresses it cached and the QR code's hints.
//! When those fail (the router gave the wall panel a new address after a
//! power cut, or the home had to take another port), it looks the home up
//! with multicast DNS under a **name only its phones can work out**: the
//! home gives each phone a 32-byte [`LookupSecret`] when it is added, and
//! both sides derive the name from it with HMAC-SHA256
//! ([`LookupSecret::name`]). A scan of the home network shows a service
//! with a random-looking name and an empty TXT record: no product, no home
//! name, no key.
//!
//! Whatever a lookup returns is a hint, never trusted: the phone connects to
//! the home's key with iroh, which refuses any endpoint that cannot prove it
//! holds that key. A false answer can make a connection fail, never succeed
//! against another endpoint.
//!
//! The network is behind two small traits, so the same logic runs on
//! [`MemoryNetwork`] in tests and on real multicast DNS (`Mdns`, feature
//! `mdns`) on desktops and Android. An app that has to go through the
//! platform's own browser (iOS: Bonjour, `NWBrowser`) implements
//! [`Finder`] itself and hands it to the proxy.
//!
//! ## The name
//!
//! ```text
//! mac(label) = HMAC-SHA256(key = secret, message = "vesta lookup v1 " ‖ label)
//! letters(m) = the first 16 bytes of m as a big-endian integer x;
//!              15 times: the letter 'a' + (x mod 26), then x = x / 26
//! service    = "_" ‖ letters(mac("service")) ‖ "._udp.local."
//! instance   = letters(mac("instance"))
//! host       = letters(mac("host")) ‖ ".local."
//! ```
//!
//! Fifteen lowercase letters (about 70 bits): a DNS-SD service name has at
//! most 15 characters (RFC 6335 §5.1), letters alone always make a valid
//! one, and DNS names ignore case. The name never changes: `pairing.md`
//! says why.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::RandomError;

#[cfg(feature = "mdns")]
mod mdns;
#[cfg(feature = "mdns")]
pub use mdns::Mdns;

/// Bytes in a [`LookupSecret`].
pub const SECRET_LEN: usize = 32;
/// Letters in each derived label.
pub const NAME_LETTERS: usize = 15;
/// Most addresses taken from one lookup: twice what a QR code carries, so
/// a few stale or forged answers do not crowd out the home's own.
pub const MAX_FOUND: usize = 16;
/// What every label's HMAC starts with: this purpose, this version.
const CONTEXT: &[u8] = b"vesta lookup v1 ";

/// The secret a home's name on the network is derived from. Made once per
/// home from the OS CSPRNG (`lookup.key` in its data folder), given to each
/// phone when it is added, kept in that phone's entry for the home. It
/// opens nothing: it only lets its holder recognise the home's name.
///
/// `Debug` never shows it, it is compared in constant time, and its bytes
/// are wiped when it is dropped.
#[derive(Clone)]
pub struct LookupSecret([u8; SECRET_LEN]);

impl LookupSecret {
    /// A new secret from the operating system's CSPRNG.
    pub fn generate() -> Result<Self, RandomError> {
        let mut bytes = [0u8; SECRET_LEN];
        crate::os_random(&mut bytes)?;
        Ok(Self(bytes))
    }

    pub fn from_bytes(bytes: [u8; SECRET_LEN]) -> Self {
        Self(bytes)
    }

    /// The raw bytes, for storing it. Never log them.
    pub fn expose(&self) -> &[u8; SECRET_LEN] {
        &self.0
    }

    /// The name the home is announced under (see the module docs).
    pub fn name(&self) -> LookupName {
        LookupName {
            service_type: format!("_{}._udp.local.", self.letters(b"service")),
            instance: self.letters(b"instance"),
            host: format!("{}.local.", self.letters(b"host")),
        }
    }

    fn letters(&self, label: &[u8]) -> String {
        let mac = mac(&self.0, label);
        let mut first = [0u8; 16];
        first.copy_from_slice(&mac[..16]);
        let mut x = u128::from_be_bytes(first);
        let mut out = String::with_capacity(NAME_LETTERS);
        for _ in 0..NAME_LETTERS {
            // `x % 26` is below 26: it always fits.
            let digit = u8::try_from(x % 26).unwrap_or(0);
            out.push(char::from(b'a' + digit));
            x /= 26;
        }
        out
    }
}

fn mac(key: &[u8; SECRET_LEN], label: &[u8]) -> [u8; 32] {
    // HMAC takes keys of any length, so this never fails; the fallback only
    // keeps the function infallible.
    let Ok(mut mac) = <Hmac<Sha256> as KeyInit>::new_from_slice(key) else {
        return [0; 32];
    };
    mac.update(CONTEXT);
    mac.update(label);
    mac.finalize().into_bytes().into()
}

impl Drop for LookupSecret {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

impl PartialEq for LookupSecret {
    fn eq(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl Eq for LookupSecret {}

impl fmt::Debug for LookupSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LookupSecret(<redacted>)")
    }
}

/// On the wire and in `homes.json`: base64url without padding.
impl Serialize for LookupSecret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&URL_SAFE_NO_PAD.encode(self.0))
    }
}

impl<'de> Deserialize<'de> for LookupSecret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let mut bytes = URL_SAFE_NO_PAD
            .decode(text.as_bytes())
            .map_err(|_| serde::de::Error::custom("not a lookup secret"))?;
        let secret: Result<[u8; SECRET_LEN], _> = bytes.as_slice().try_into();
        bytes.fill(0);
        secret
            .map(Self)
            .map_err(|_| serde::de::Error::custom("not a lookup secret"))
    }
}

/// The names a home is announced under, derived from its [`LookupSecret`].
/// Not secret (anyone on the home network sees them), but they say nothing
/// about the home.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LookupName {
    service_type: String,
    instance: String,
    host: String,
}

impl LookupName {
    /// `_<15 letters>._udp.local.`: what a phone looks for.
    pub fn service_type(&self) -> &str {
        &self.service_type
    }

    /// The service type without its domain (`_<15 letters>._udp`), the way
    /// Bonjour APIs take it (with the domain `local.`).
    pub fn bonjour_type(&self) -> &str {
        self.service_type
            .strip_suffix(".local.")
            .unwrap_or(&self.service_type)
    }

    /// The service instance's name.
    pub fn instance(&self) -> &str {
        &self.instance
    }

    /// The host name the home's addresses are announced under
    /// (`<15 letters>.local.`), never the device's own.
    pub fn host(&self) -> &str {
        &self.host
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LookupError {
    /// No multicast on this device right now (no network, no permission,
    /// the socket is taken).
    #[error("multicast DNS is not available here: {0}")]
    Unavailable(String),
}

/// Announces a home on the networks this device is on.
pub trait Announcer: Send + Sync + 'static {
    /// Starts announcing `name`, answering at `ips` on `port`, until the
    /// returned announcement is stopped or dropped.
    fn announce(
        &self,
        name: &LookupName,
        port: u16,
        ips: &[IpAddr],
    ) -> Result<Box<dyn Announcement>, LookupError>;
}

/// One home being announced.
#[async_trait]
pub trait Announcement: Send + Sync {
    /// The home answers at these addresses now (same port). Nothing is
    /// announced while there are none.
    fn update(&self, ips: &[IpAddr]);

    /// Tells the network the name is gone and stops answering for it.
    /// Dropping an announcement stops it too, without waiting.
    async fn stop(&self);
}

/// Looks a home up on the networks this device is on.
#[async_trait]
pub trait Finder: Send + Sync + 'static {
    /// Where the home announced under `name` answers, as far as can be
    /// seen within `timeout`. Possibly nothing; possibly wrong (anyone on
    /// the network can answer): only a hint for the next connection, which
    /// checks the home's key.
    async fn find(
        &self,
        name: &LookupName,
        timeout: Duration,
    ) -> Result<Vec<SocketAddr>, LookupError>;
}

/// What a phone may dial from a lookup: home-network addresses only (the
/// rule for every address it dials), no IPv6 link-local (it needs a zone the
/// cache cannot carry), no port 0, each once, at most [`MAX_FOUND`].
#[cfg(any(test, feature = "client"))]
pub(crate) fn usable(found: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    use crate::payload::is_home_network;

    let mut out: Vec<SocketAddr> = Vec::new();
    for addr in found {
        let link_local_v6 = matches!(addr.ip(), IpAddr::V6(ip) if ip.is_unicast_link_local());
        if is_home_network(addr.ip()) && !link_local_v6 && addr.port() != 0 && !out.contains(&addr)
        {
            out.push(addr);
        }
        if out.len() == MAX_FOUND {
            break;
        }
    }
    out
}

/// The home network, in memory: what [`Announcer`]s announce and what
/// [`Finder`]s find, for tests and examples in one process. Anyone with a
/// clone can also answer for a name ([`MemoryNetwork::answer`]), the way
/// anyone on a real network can.
#[derive(Clone, Default)]
pub struct MemoryNetwork(Arc<Mutex<Network>>);

#[derive(Default)]
struct Network {
    next_id: u64,
    services: Vec<Service>,
    lookups: usize,
}

struct Service {
    id: u64,
    name: LookupName,
    addrs: Vec<SocketAddr>,
}

impl fmt::Debug for MemoryNetwork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MemoryNetwork")
    }
}

impl MemoryNetwork {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Network> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every address answered for `name` right now, announcements and
    /// other answers alike.
    pub fn announced(&self, name: &LookupName) -> Vec<SocketAddr> {
        self.lock()
            .services
            .iter()
            .filter(|service| service.name.service_type == name.service_type)
            .flat_map(|service| service.addrs.iter().copied())
            .collect()
    }

    /// Every name something is announced or answered under right now,
    /// with all its labels: what anyone on the network could read.
    pub fn names(&self) -> Vec<LookupName> {
        self.lock()
            .services
            .iter()
            .map(|service| service.name.clone())
            .collect()
    }

    /// Someone else on the network answers for `name` with `addrs` (a
    /// forged answer, or a device that once was the home). Stays until the
    /// network is dropped.
    pub fn answer(&self, name: &LookupName, addrs: &[SocketAddr]) {
        let mut network = self.lock();
        network.next_id += 1;
        let id = network.next_id;
        network.services.push(Service {
            id,
            name: name.clone(),
            addrs: addrs.to_vec(),
        });
    }

    /// How many lookups were made on this network.
    pub fn lookups(&self) -> usize {
        self.lock().lookups
    }
}

impl Announcer for MemoryNetwork {
    fn announce(
        &self,
        name: &LookupName,
        port: u16,
        ips: &[IpAddr],
    ) -> Result<Box<dyn Announcement>, LookupError> {
        let mut network = self.lock();
        network.next_id += 1;
        let id = network.next_id;
        network.services.push(Service {
            id,
            name: name.clone(),
            addrs: with_port(ips, port),
        });
        Ok(Box::new(MemoryAnnouncement {
            network: self.clone(),
            id,
            port,
        }))
    }
}

fn with_port(ips: &[IpAddr], port: u16) -> Vec<SocketAddr> {
    ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect()
}

struct MemoryAnnouncement {
    network: MemoryNetwork,
    id: u64,
    port: u16,
}

impl MemoryAnnouncement {
    fn remove(&self) {
        self.network
            .lock()
            .services
            .retain(|service| service.id != self.id);
    }
}

#[async_trait]
impl Announcement for MemoryAnnouncement {
    fn update(&self, ips: &[IpAddr]) {
        let mut network = self.network.lock();
        if let Some(service) = network.services.iter_mut().find(|s| s.id == self.id) {
            service.addrs = with_port(ips, self.port);
        }
    }

    async fn stop(&self) {
        self.remove();
    }
}

impl Drop for MemoryAnnouncement {
    fn drop(&mut self) {
        self.remove();
    }
}

#[async_trait]
impl Finder for MemoryNetwork {
    async fn find(
        &self,
        name: &LookupName,
        _timeout: Duration,
    ) -> Result<Vec<SocketAddr>, LookupError> {
        self.lock().lookups += 1;
        Ok(self.announced(name))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn counting() -> LookupSecret {
        let mut bytes = [0u8; SECRET_LEN];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::try_from(i).unwrap();
        }
        LookupSecret::from_bytes(bytes)
    }

    /// Fixed vectors, computed independently (Python's `hmac` and
    /// `hashlib`) from the definition in the module docs.
    #[test]
    fn the_name_is_derived_as_documented() {
        let name = counting().name();
        assert_eq!(name.service_type(), "_chyyljijuxhimoh._udp.local.");
        assert_eq!(name.bonjour_type(), "_chyyljijuxhimoh._udp");
        assert_eq!(name.instance(), "wwjsuyugeptekcf");
        assert_eq!(name.host(), "jmjxuulzatbxcvp.local.");

        let zero = LookupSecret::from_bytes([0; SECRET_LEN]).name();
        assert_eq!(zero.service_type(), "_jteqeaivprbnowo._udp.local.");
    }

    #[test]
    fn every_label_is_a_valid_service_name() {
        for _ in 0..200 {
            let name = LookupSecret::generate().unwrap().name();
            let label = name
                .service_type()
                .strip_prefix('_')
                .and_then(|rest| rest.strip_suffix("._udp.local."))
                .unwrap();
            assert_eq!(label.len(), NAME_LETTERS);
            assert!(label.bytes().all(|b| b.is_ascii_lowercase()), "{label}");
            assert!(name.instance().bytes().all(|b| b.is_ascii_lowercase()));
            assert_eq!(name.host().len(), NAME_LETTERS + ".local.".len());
        }
    }

    #[test]
    fn different_secrets_give_different_names() {
        let a = LookupSecret::generate().unwrap();
        let b = LookupSecret::generate().unwrap();
        assert_ne!(a.name().service_type(), b.name().service_type());
        assert_eq!(a.name(), a.clone().name(), "the name never changes");
    }

    #[test]
    fn the_secret_travels_as_base64url_and_never_shows() {
        let secret = counting();
        let json = serde_json::to_string(&secret).unwrap();
        assert_eq!(json, "\"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8\"");
        let back: LookupSecret = serde_json::from_str(&json).unwrap();
        assert_eq!(back, secret);
        assert_eq!(format!("{secret:?}"), "LookupSecret(<redacted>)");
        for bad in ["\"\"", "\"AAEC\"", "\"not base64!\"", "17", "null"] {
            assert!(serde_json::from_str::<LookupSecret>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_home_network_addresses_are_dialled() {
        let found = usable([
            "192.168.1.20:4000".parse().unwrap(),
            "192.168.1.20:4000".parse().unwrap(),
            "203.0.113.7:4000".parse().unwrap(),
            "[fe80::1]:4000".parse().unwrap(),
            "[fd00::7]:4000".parse().unwrap(),
            "10.0.0.2:0".parse().unwrap(),
        ]);
        assert_eq!(
            found,
            [
                "192.168.1.20:4000".parse::<SocketAddr>().unwrap(),
                "[fd00::7]:4000".parse().unwrap(),
            ]
        );
        let many = usable((1..40).map(|i| format!("10.0.0.{i}:4000").parse().unwrap()));
        assert_eq!(many.len(), MAX_FOUND);
    }

    #[tokio::test]
    async fn the_memory_network_finds_what_is_announced_until_it_stops() {
        let network = MemoryNetwork::new();
        let name = counting().name();
        let other = LookupSecret::generate().unwrap().name();
        let ip: IpAddr = "192.168.1.20".parse().unwrap();
        let announcement = network.announce(&name, 4000, &[ip]).unwrap();
        let wait = Duration::from_secs(1);
        assert_eq!(
            network.find(&name, wait).await.unwrap(),
            [SocketAddr::new(ip, 4000)]
        );
        assert!(network.find(&other, wait).await.unwrap().is_empty());

        let moved: IpAddr = "192.168.1.21".parse().unwrap();
        announcement.update(&[moved]);
        assert_eq!(
            network.find(&name, wait).await.unwrap(),
            [SocketAddr::new(moved, 4000)]
        );
        announcement.stop().await;
        assert!(network.find(&name, wait).await.unwrap().is_empty());
        assert_eq!(network.lookups(), 4);

        let dropped = network.announce(&name, 4000, &[ip]).unwrap();
        drop(dropped);
        assert!(network.announced(&name).is_empty());
    }
}
