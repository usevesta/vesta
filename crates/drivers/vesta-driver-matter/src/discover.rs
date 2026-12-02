//! Finding devices on the home network (`matter.md`, section 4): a device
//! open to be added, by the short discriminator its code carries
//! (`_matterc._udp`, subtype `_S<n>`), and a device on the home's fabric, by
//! its operational name (`_matter._tcp`, `<fabric>-<node>`), when the
//! address it was added on no longer answers.
//!
//! Whoever answers is only a candidate: a host on the home network can
//! answer for any name. PASE (the passcode) and CASE (the fabric's
//! certificates) decide who the device is, and PASE's iteration count is
//! bounded (`vendor/rs-matter-sc`), so a false answer costs a try, never the
//! controller's thread. Only addresses of the home network are taken
//! (private, link-local, unique local, or on a prefix of one of the Hub's
//! own interfaces), at most two per answering device and sixteen in all:
//! an answer cannot point the controller at the internet. A host answering
//! with many devices can still crowd the real one out, and make a good
//! number look wrong; that is narrowed here, not closed.

use std::net::{IpAddr, SocketAddr, SocketAddrV6};
use std::time::Duration;

use async_trait::async_trait;
use mdns_sd::{ScopedIp, ServiceDaemon, ServiceEvent};

/// Devices open to be added.
const COMMISSIONABLE: &str = "_matterc._udp.local.";
/// Devices on a fabric.
const OPERATIONAL: &str = "_matter._tcp.local.";
/// A code narrows the search to one device in 16: more answers than this
/// are a host answering for everything.
const MAX_CANDIDATES: usize = 16;
/// Addresses taken from one answering device.
const PER_DEVICE: usize = 2;
/// How long the Hub's own interfaces are trusted before being read again.
const INTERFACES_FOR: std::time::Duration = std::time::Duration::from_secs(30);

/// Where to look for devices.
#[async_trait]
pub trait Finder: Send + Sync {
    /// The addresses of devices open to be added whose discriminator's top
    /// four bits are `short_discriminator`, heard within `within`.
    async fn commissionable(&self, short_discriminator: u8, within: Duration) -> Vec<SocketAddr>;

    /// Where the device with this operational instance name
    /// (`<compressed fabric id>-<node id>`, upper-case hexadecimal) answers,
    /// heard within `within`.
    async fn operational(&self, instance: &str, within: Duration) -> Vec<SocketAddr>;
}

/// The home network, over mDNS.
#[derive(Debug, Default, Clone, Copy)]
pub struct Mdns;

/// Stops its daemon when dropped (also when a search is given up).
struct Stopping(ServiceDaemon);

impl Drop for Stopping {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

impl Mdns {
    /// Resolved services of `service`, those `wanted` accepts, until
    /// `within` is up or `enough` were heard.
    async fn browse(
        service: &str,
        within: Duration,
        enough: usize,
        wanted: impl Fn(&str) -> bool,
    ) -> Vec<SocketAddr> {
        let daemon = match ServiceDaemon::new() {
            Ok(daemon) => Stopping(daemon),
            Err(error) => {
                tracing::warn!(%error, "cannot look for devices on the home network");
                return Vec::new();
            }
        };
        let events = match daemon.0.browse(service) {
            Ok(events) => events,
            Err(error) => {
                tracing::warn!(%error, "cannot look for devices on the home network");
                return Vec::new();
            }
        };
        // async-io's timer: this runs on the controller's own executor as
        // well as on tokio.
        let until = std::time::Instant::now() + within;
        let mut heard: Vec<SocketAddr> = Vec::new();
        let mut devices = 0usize;
        loop {
            let next = futures_lite::future::or(async { Some(events.recv_async().await) }, async {
                async_io::Timer::at(until).await;
                None
            })
            .await;
            match next {
                Some(Ok(ServiceEvent::ServiceResolved(service))) => {
                    if !wanted(&service.fullname) {
                        continue;
                    }
                    let port = service.get_port();
                    let mut addresses: Vec<SocketAddr> = service
                        .get_addresses()
                        .iter()
                        .filter_map(|address| socket_address(address, port))
                        .filter(|address| !heard.contains(address))
                        .collect();
                    // Link-local first: it does not change with the router.
                    addresses
                        .sort_by_key(|a| !matches!(a, SocketAddr::V6(v6) if v6.scope_id() != 0));
                    addresses.truncate(PER_DEVICE);
                    if !addresses.is_empty() {
                        devices += 1;
                        heard.extend(addresses);
                    }
                    if devices >= enough || heard.len() >= MAX_CANDIDATES {
                        break;
                    }
                }
                Some(Ok(_)) => {}
                // Time is up, or the daemon stopped.
                Some(Err(_)) | None => break,
            }
        }
        heard.truncate(MAX_CANDIDATES);
        heard
    }
}

#[async_trait]
impl Finder for Mdns {
    async fn commissionable(&self, short_discriminator: u8, within: Duration) -> Vec<SocketAddr> {
        let subtype = format!("_S{}._sub.{COMMISSIONABLE}", short_discriminator & 0x0F);
        // The whole window: answering first is no reason to be tried alone.
        Self::browse(&subtype, within, MAX_CANDIDATES, |_| true).await
    }

    async fn operational(&self, instance: &str, within: Duration) -> Vec<SocketAddr> {
        let wanted = format!("{instance}.{OPERATIONAL}");
        Self::browse(OPERATIONAL, within, 1, |fullname| {
            fullname.eq_ignore_ascii_case(&wanted)
        })
        .await
    }
}

/// A usable address: one of the home network's, never loopback,
/// broadcast, multicast or unspecified; a link-local IPv6 address keeps the
/// interface it was heard on.
fn socket_address(address: &ScopedIp, port: u16) -> Option<SocketAddr> {
    let ip = address.to_ip_addr();
    let broadcast = matches!(ip, IpAddr::V4(v4) if v4.is_broadcast());
    if ip.is_unspecified() || ip.is_multicast() || ip.is_loopback() || broadcast || port == 0 {
        return None;
    }
    if !crate::controller::is_home_network(ip) && !on_link(ip) {
        return None;
    }
    match (address, ip) {
        (ScopedIp::V6(v6), IpAddr::V6(ip)) if ip.segments()[0] & 0xFFC0 == 0xFE80 => Some(
            SocketAddr::V6(SocketAddrV6::new(ip, port, 0, v6.scope_id().index)),
        ),
        _ => Some(SocketAddr::new(ip, port)),
    }
}

/// Whether `ip` is on a prefix of one of the Hub's own interfaces (a home
/// network numbered from public addresses, or a device's global IPv6
/// address on the home's prefix). Read again every half minute.
pub(crate) fn on_link(ip: IpAddr) -> bool {
    use std::sync::{Mutex, OnceLock, PoisonError};
    /// When the interfaces were read, and each one's address and prefix.
    type Prefixes = (Option<std::time::Instant>, Vec<(IpAddr, u8)>);
    static PREFIXES: OnceLock<Mutex<Prefixes>> = OnceLock::new();
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    };
    let cell = PREFIXES.get_or_init(|| Mutex::new((None, Vec::new())));
    let mut cached = cell.lock().unwrap_or_else(PoisonError::into_inner);
    if cached.0.is_none_or(|read| read.elapsed() > INTERFACES_FOR) {
        cached.1 = if_addrs::get_if_addrs()
            .map(|interfaces| {
                interfaces
                    .into_iter()
                    .filter(|i| !i.is_loopback())
                    .map(|i| match i.addr {
                        if_addrs::IfAddr::V4(v4) => (IpAddr::V4(v4.ip), v4.prefixlen),
                        if_addrs::IfAddr::V6(v6) => (IpAddr::V6(v6.ip), v6.prefixlen),
                    })
                    .collect()
            })
            .unwrap_or_default();
        cached.0 = Some(std::time::Instant::now());
    }
    cached
        .1
        .iter()
        .any(|(net, len)| same_prefix(*net, ip, *len))
}

fn same_prefix(a: IpAddr, b: IpAddr, len: u8) -> bool {
    match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) if len > 0 && len <= 32 => {
            let mask = u32::MAX << (32 - u32::from(len));
            u32::from(a) & mask == u32::from(b) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if len > 0 && len <= 128 => {
            let mask = u128::MAX << (128 - u32::from(len));
            u128::from(a) & mask == u128::from(b) & mask
        }
        _ => false,
    }
}

/// Tests: devices at addresses known in advance, nothing on the network.
#[cfg(feature = "test-support")]
#[derive(Debug, Default, Clone)]
pub struct Fixed {
    pub commissionable: Vec<SocketAddr>,
}

#[cfg(feature = "test-support")]
#[async_trait]
impl Finder for Fixed {
    async fn commissionable(&self, _short: u8, _within: Duration) -> Vec<SocketAddr> {
        self.commissionable.clone()
    }

    async fn operational(&self, _instance: &str, _within: Duration) -> Vec<SocketAddr> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_match_as_routers_number_them() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap_or_else(|_| panic!("{s}"));
        assert!(same_prefix(ip("203.0.113.10"), ip("203.0.113.77"), 24));
        assert!(!same_prefix(ip("203.0.113.10"), ip("203.0.114.77"), 24));
        assert!(same_prefix(
            ip("2001:db8:1:2::10"),
            ip("2001:db8:1:2:aaaa::1"),
            64
        ));
        assert!(!same_prefix(
            ip("2001:db8:1:2::10"),
            ip("2001:db8:1:3::1"),
            64
        ));
        assert!(!same_prefix(ip("203.0.113.10"), ip("2001:db8::1"), 24));
        // A zero-length prefix (a default route's) matches nothing.
        assert!(!same_prefix(ip("203.0.113.10"), ip("8.8.8.8"), 0));
    }

    #[test]
    fn only_home_addresses_are_candidates() {
        let at = |s: &str| socket_address(&ScopedIp::from(s.parse::<IpAddr>().unwrap()), 5540);
        assert!(at("192.168.1.20").is_some());
        assert!(at("fd00::20").is_some());
        assert!(at("127.0.0.1").is_none());
        assert!(at("::1").is_none());
        assert!(at("255.255.255.255").is_none());
        assert!(at("224.0.0.251").is_none());
        assert!(at("0.0.0.0").is_none());
        // TEST-NET-3: on no interface of a machine running this test.
        assert!(at("203.0.113.10").is_none());
    }
}
