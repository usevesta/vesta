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
//! controller's thread.

use std::net::{IpAddr, SocketAddr, SocketAddrV6};
use std::time::Duration;

use async_trait::async_trait;
use mdns_sd::{ScopedIp, ServiceDaemon, ServiceEvent};

/// Devices open to be added.
const COMMISSIONABLE: &str = "_matterc._udp.local.";
/// Devices on a fabric.
const OPERATIONAL: &str = "_matter._tcp.local.";
/// A code narrows the search to one device in 16: a few more answers than
/// that are a host answering for everything.
const MAX_CANDIDATES: usize = 8;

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
                    for address in service.get_addresses() {
                        let Some(address) = socket_address(address, port) else {
                            continue;
                        };
                        if !heard.contains(&address) {
                            heard.push(address);
                        }
                    }
                    if heard.len() >= enough {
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

/// A usable address: a link-local IPv6 address keeps the interface it was
/// heard on; loopback and unspecified addresses are left out.
fn socket_address(address: &ScopedIp, port: u16) -> Option<SocketAddr> {
    let ip = address.to_ip_addr();
    if ip.is_unspecified() || ip.is_multicast() || port == 0 {
        return None;
    }
    match (address, ip) {
        (ScopedIp::V6(v6), IpAddr::V6(ip)) if ip.segments()[0] & 0xFFC0 == 0xFE80 => Some(
            SocketAddr::V6(SocketAddrV6::new(ip, port, 0, v6.scope_id().index)),
        ),
        _ => Some(SocketAddr::new(ip, port)),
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
