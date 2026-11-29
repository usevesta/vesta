//! Real multicast DNS (RFC 6762 and 6763) on this device's networks,
//! through `mdns-sd`. Desktops and Android; not iOS (see `pairing.md`).
//!
//! A home keeps one daemon while it is announced. A phone starts one per
//! lookup and stops it straight after, so it listens to nobody's traffic
//! the rest of the time. Every record sent is one of the home's derived
//! names ([`LookupName`]) with an empty TXT record.
//!
//! On Android the app must hold a `WifiManager.MulticastLock` for as long
//! as the home is announced (the hub's foreground service) and while a
//! phone looks its home up: without it many Wi-Fi chips drop incoming
//! multicast, so the home never hears the question and the phone never
//! hears the answer.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use mdns_sd::{DaemonStatus, ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::time::Instant;

use super::{Announcement, Announcer, Finder, LookupError, LookupName};

/// Once a lookup has its first answer, how long it keeps listening for
/// more (a stale or forged answer may come first).
const SETTLE: Duration = Duration::from_millis(250);
/// How long stopping an announcement waits for its goodbye to go out.
const GOODBYE_WAIT: Duration = Duration::from_secs(1);

/// Multicast DNS on this device's networks.
#[derive(Debug, Clone)]
pub struct Mdns {
    port: u16,
}

impl Default for Mdns {
    fn default() -> Self {
        Self::new()
    }
}

impl Mdns {
    /// On the multicast DNS port (5353), as every real home and phone.
    pub fn new() -> Self {
        Self {
            port: mdns_sd::MDNS_PORT,
        }
    }

    /// On another port, for tests: they then stay out of the way of the
    /// system's own responder. Both sides must use the same one.
    pub fn with_port(port: u16) -> Self {
        Self { port }
    }

    fn daemon(&self) -> Result<ServiceDaemon, LookupError> {
        ServiceDaemon::new_with_port(self.port).map_err(unavailable)
    }

    /// A daemon for one lookup or check, stopped when it is dropped (also
    /// when the caller gives up half way: a daemon is a thread and sockets).
    fn short_lived(&self) -> Result<Stopping, LookupError> {
        self.daemon().map(Stopping)
    }

    /// Whether multicast DNS can be used here at all: a daemon starts and
    /// joins the multicast group on at least one interface. (Whether packets
    /// then arrive is another matter: only a lookup tells.)
    pub async fn check(&self) -> Result<(), LookupError> {
        let daemon = self.short_lived()?;
        let status = match daemon.0.status() {
            Ok(receiver) => receiver.recv_async().await.ok(),
            Err(_) => None,
        };
        drop(daemon);
        let Some(DaemonStatus::Running(state)) = status else {
            return Err(LookupError::Unavailable("the daemon did not start".into()));
        };
        let joined = state.enabled_intfs().iter().any(|intf| {
            intf.ipv4().is_some_and(|m| m.is_joined()) || intf.ipv6().is_some_and(|m| m.is_joined())
        });
        if joined {
            Ok(())
        } else {
            Err(LookupError::Unavailable(
                "no network interface joined the multicast group".into(),
            ))
        }
    }
}

/// Stops its daemon when dropped.
struct Stopping(ServiceDaemon);

impl Drop for Stopping {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

fn unavailable(err: mdns_sd::Error) -> LookupError {
    LookupError::Unavailable(err.to_string())
}

impl Announcer for Mdns {
    fn announce(
        &self,
        name: &LookupName,
        port: u16,
        ips: &[IpAddr],
    ) -> Result<Box<dyn Announcement>, LookupError> {
        let announcement = MdnsAnnouncement {
            daemon: self.daemon()?,
            name: name.clone(),
            port,
            state: Mutex::new(State::default()),
        };
        if let Err(err) = announcement.set(ips) {
            let _ = announcement.daemon.shutdown();
            return Err(err);
        }
        Ok(Box::new(announcement))
    }
}

#[derive(Default)]
struct State {
    /// The full name registered with the daemon, while one is.
    registered: Option<String>,
    stopped: bool,
}

struct MdnsAnnouncement {
    daemon: ServiceDaemon,
    name: LookupName,
    port: u16,
    state: Mutex<State>,
}

impl MdnsAnnouncement {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Announces `ips` (registering again replaces what was announced, and
    /// tells the network to forget the old addresses), or nothing while
    /// there are none.
    fn set(&self, ips: &[IpAddr]) -> Result<(), LookupError> {
        let mut state = self.lock();
        if state.stopped {
            return Ok(());
        }
        if ips.is_empty() {
            if let Some(fullname) = state.registered.take() {
                let _ = self.daemon.unregister(&fullname);
            }
            return Ok(());
        }
        let info = ServiceInfo::new(
            self.name.service_type(),
            self.name.instance(),
            self.name.host(),
            ips,
            self.port,
            None::<HashMap<String, String>>,
        )
        .map_err(unavailable)?;
        let fullname = info.get_fullname().to_owned();
        self.daemon.register(info).map_err(unavailable)?;
        state.registered = Some(fullname);
        Ok(())
    }

    /// Marks it stopped; the full name to say goodbye for, if any.
    fn finish(&self) -> Option<Option<String>> {
        let mut state = self.lock();
        if state.stopped {
            return None;
        }
        state.stopped = true;
        Some(state.registered.take())
    }
}

#[async_trait]
impl Announcement for MdnsAnnouncement {
    fn update(&self, ips: &[IpAddr]) {
        if let Err(err) = self.set(ips) {
            tracing::warn!("could not announce the home's new address on the home network: {err}");
        }
    }

    async fn stop(&self) {
        let Some(registered) = self.finish() else {
            return;
        };
        if let Some(fullname) = registered
            && let Ok(done) = self.daemon.unregister(&fullname)
        {
            let _ = tokio::time::timeout(GOODBYE_WAIT, done.recv_async()).await;
        }
        let _ = self.daemon.shutdown();
    }
}

impl Drop for MdnsAnnouncement {
    fn drop(&mut self) {
        // Commands run in order: the goodbye goes out before the daemon
        // stops.
        if let Some(registered) = self.finish() {
            if let Some(fullname) = registered {
                let _ = self.daemon.unregister(&fullname);
            }
            let _ = self.daemon.shutdown();
        }
    }
}

#[async_trait]
impl Finder for Mdns {
    async fn find(
        &self,
        name: &LookupName,
        timeout: Duration,
    ) -> Result<Vec<SocketAddr>, LookupError> {
        let daemon = self.short_lived()?;
        browse(&daemon.0, name, timeout).await
    }
}

async fn browse(
    daemon: &ServiceDaemon,
    name: &LookupName,
    timeout: Duration,
) -> Result<Vec<SocketAddr>, LookupError> {
    let events = daemon.browse(name.service_type()).map_err(unavailable)?;
    let mut until = Instant::now() + timeout;
    let mut found = Vec::new();
    loop {
        match tokio::time::timeout_at(until, events.recv_async()).await {
            Ok(Ok(ServiceEvent::ServiceResolved(service))) => {
                let port = service.get_port();
                for ip in service.get_addresses() {
                    found.push(SocketAddr::new(ip.to_ip_addr(), port));
                }
                if !found.is_empty() {
                    until = until.min(Instant::now() + SETTLE);
                }
            }
            Ok(Ok(_)) => {}
            // Time is up, or the daemon stopped.
            Ok(Err(_)) | Err(_) => break,
        }
    }
    Ok(found)
}
