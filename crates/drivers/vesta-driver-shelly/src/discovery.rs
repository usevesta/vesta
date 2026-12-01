//! Finding Shelly devices on the home network.
//!
//! Source: "mDNS" in Shelly's Gen2+ API documentation
//! (<https://shelly-api-docs.shelly.cloud/gen2/General/mDNS>): Gen2+
//! devices announce `_shelly._tcp` (and `_http._tcp`, which Gen1 devices
//! announce too), with `gen=2` or `gen=3` in the TXT record. Only
//! `_shelly._tcp` is looked for, so Gen1 devices (another API) never show.
//! Then each device is asked who it is with `Shelly.GetDeviceInfo`, which
//! answers without the password ("Authentication": "the RPC method
//! Shelly.GetDeviceInfo" is not protected).
//!
//! Only IPv4 addresses are used: a device that is only reachable over IPv6
//! is not offered.
//!
//! A device that asked for HTTPS when it was added is followed to a new
//! address over HTTPS to its pinned key only ([`crate::tls`]): something
//! else that claims its id there, or answers plain HTTP, is not it.

use std::net::Ipv4Addr;
use std::time::Duration;

use mdns_sd::{ServiceDaemon, ServiceEvent};
use serde::Deserialize;
use tokio::task::JoinSet;
use tokio::time::Instant;
use vesta_core::async_trait;

use crate::config::{Address, Https, Route, valid_device_id};
use crate::http::Http;
use crate::rpc::{Failure, Request};

/// The service Gen2+ devices announce.
pub const SERVICE: &str = "_shelly._tcp.local.";
/// Devices looked at in one search, at most.
pub(crate) const MAX_DEVICES: usize = 64;
/// Devices asked at the same time.
const PARALLEL: usize = 8;

/// A device that announced itself on the home network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Heard {
    pub ip: Ipv4Addr,
    pub port: u16,
}

impl Heard {
    pub(crate) fn address(self) -> Address {
        Address::from_ip(self.ip, self.port)
    }
}

/// Where devices are heard. The Hub uses multicast DNS ([`Mdns`]); tests
/// use a fixed list.
#[async_trait]
pub trait Finder: Send + Sync + 'static {
    /// The devices that announce themselves within `within`, each once.
    async fn find(&self, within: Duration) -> Vec<Heard>;
}

/// Multicast DNS on this machine's networks (`mdns-sd`). A daemon lives
/// only while a search runs.
///
/// On Android, Wi-Fi drops multicast without a `WifiManager.MulticastLock`;
/// the wall tablet's app holds one for as long as the home runs
/// (`docs/architecture/android-hub.md`), searches included.
///
/// Each search runs its own daemon and stops it afterwards; VESTA's own
/// announcement (the home, `vesta-link`) runs another one in the same
/// process. They share the port (`mdns-sd` binds it for sharing) and stop
/// independently: a test runs both.
#[derive(Debug, Clone, Copy)]
pub struct Mdns {
    port: u16,
}

impl Default for Mdns {
    fn default() -> Self {
        Self::new()
    }
}

impl Mdns {
    /// On the multicast DNS port (5353), as every real device.
    pub const fn new() -> Self {
        Self {
            port: mdns_sd::MDNS_PORT,
        }
    }

    /// On another port, for tests (out of the way of the system's own
    /// responder).
    pub const fn with_port(port: u16) -> Self {
        Self { port }
    }
}

/// Stops its daemon when dropped (also when a search is given up).
struct Stopping(ServiceDaemon);

impl Drop for Stopping {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

#[async_trait]
impl Finder for Mdns {
    async fn find(&self, within: Duration) -> Vec<Heard> {
        let daemon = match ServiceDaemon::new_with_port(self.port) {
            Ok(daemon) => Stopping(daemon),
            Err(error) => {
                tracing::warn!(%error, "cannot look for devices on the home network");
                return Vec::new();
            }
        };
        let events = match daemon.0.browse(SERVICE) {
            Ok(events) => events,
            Err(error) => {
                tracing::warn!(%error, "cannot look for devices on the home network");
                return Vec::new();
            }
        };
        let until = Instant::now() + within;
        let mut heard: Vec<Heard> = Vec::new();
        loop {
            match tokio::time::timeout_at(until, events.recv_async()).await {
                Ok(Ok(ServiceEvent::ServiceResolved(service))) => {
                    // "gen=2 or gen=3"; later generations are expected to
                    // follow. Gen1 devices do not announce this service.
                    let generation = service
                        .get_property_val_str("gen")
                        .and_then(|g| g.trim().parse::<u8>().ok());
                    if generation.is_some_and(|g| g < 2) {
                        continue;
                    }
                    let mut ips: Vec<Ipv4Addr> = service.get_addresses_v4().into_iter().collect();
                    ips.sort();
                    if let Some(ip) = ips.into_iter().next() {
                        let found = Heard {
                            ip,
                            port: service.get_port(),
                        };
                        if !heard.contains(&found) && heard.len() < MAX_DEVICES {
                            heard.push(found);
                        }
                    }
                }
                Ok(Ok(_)) => {}
                // Time is up, or the daemon stopped.
                Ok(Err(_)) | Err(_) => break,
            }
        }
        heard
    }
}

/// What a device says about itself (`Shelly.GetDeviceInfo`; "Shelly",
/// "Shelly.GetDeviceInfo" in the documentation).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct DeviceInfo {
    /// `shellypro4pm-…`: also the realm of its password.
    pub id: String,
    #[serde(default)]
    #[serde(rename = "gen")]
    pub generation: Option<u8>,
    /// The application, e.g. `FourPro`, `PlusPlugS`.
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub auth_en: bool,
    /// Its secure provisioning state (firmware 1.7.5 and later): a device
    /// just set up says `confirmed`.
    #[serde(default)]
    pub provision: Option<String>,
    /// Its address, as it writes it (`A8032ABE54DC`).
    #[serde(default)]
    pub mac: Option<String>,
}

/// Asks the device by `route` who it is.
pub(crate) async fn identify(http: &Http, route: &Route) -> Result<DeviceInfo, Failure> {
    let answer = http.call(route, Request::GetDeviceInfo).await?;
    let info: DeviceInfo = serde_json::from_value(answer.result)
        .map_err(|_| Failure::Protocol("the device did not say who it is".to_owned()))?;
    if !valid_device_id(&info.id) {
        return Err(Failure::Protocol(
            "the device gave an id that is not one".to_owned(),
        ));
    }
    Ok(info)
}

/// Looks for the device `id` among those heard, asking a few at a time,
/// each within `limit`: over HTTPS to its key when it has one (`https`),
/// else over plain HTTP, where a device that asks for HTTPS is not taken.
pub(crate) async fn find_again(
    heard: Vec<Heard>,
    id: &str,
    https: Option<Https>,
    limit: Duration,
) -> Option<Address> {
    for chunk in heard.chunks(PARALLEL) {
        let mut probes = JoinSet::new();
        for found in chunk {
            let route = Route {
                address: found.address(),
                https,
            };
            let id = id.to_owned();
            probes.spawn(async move {
                // Who a device is needs no password. One client each: a
                // changed key is told apart per connection.
                let http = Http::new(limit, None, "vesta".to_owned()).ok()?;
                let info = identify(&http, &route).await.ok()?;
                (info.id == id).then_some(route.address)
            });
        }
        while let Some(done) = probes.join_next().await {
            if let Ok(Some(address)) = done {
                probes.abort_all();
                return Some(address);
            }
        }
    }
    None
}
