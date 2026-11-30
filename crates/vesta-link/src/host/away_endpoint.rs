//! The second endpoint: the one phones reach away from home through the
//! home's relays (`away-from-home.md`, "The home's second endpoint, for
//! away"). The home's endpoint on the home network never has a relay.
//!
//! Starting, changing and stopping it happen one at a time, under one lock,
//! and each in a task of its own: a caller that gives up halfway (a request
//! whose client went away) never leaves it half done. Only a list somebody
//! listens on is ever told to phones, and phones connected through the old
//! endpoint hear the news, acknowledged, before their connections close.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use iroh::endpoint::{
    Connection, NetReportConfig, QuicTransportConfig, VarInt, WeakConnectionHandle, presets,
};
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey, Watcher};
use tokio::task::{JoinHandle, JoinSet};

use super::{Gate, LinkHostError, MAX_STREAMS_PER_CONN, Pools, Shared, accept_loop};
use crate::away::RelayList;
use crate::wire::{ALPN_API, LinkInfo, close};

/// How long the home waits for phones connected through an endpoint that is
/// going to acknowledge what it told them.
const DELIVERY: Duration = Duration::from_secs(2);

/// Connections phones made through one away endpoint.
pub(super) type Registry = Arc<Mutex<Vec<WeakConnectionHandle>>>;

pub(super) enum State {
    Off,
    On {
        relays: RelayList,
        away: Away,
    },
    /// The link was shut down: nothing starts again.
    ShutDown,
}

/// A running away endpoint and what runs for it.
pub(super) struct Away {
    pub(super) endpoint: Endpoint,
    accept: JoinHandle<()>,
    follow: JoinHandle<()>,
    /// The measurement log's task, when asked ([`super::LinkOptions::measure`]).
    measure: Option<JoinHandle<()>>,
    conns: Registry,
}

impl Away {
    /// The connections still open through this endpoint.
    fn live(&self) -> Vec<Connection> {
        let mut conns = self.conns.lock().unwrap_or_else(PoisonError::into_inner);
        conns.retain(|conn| conn.upgrade().is_some());
        conns
            .iter()
            .filter_map(WeakConnectionHandle::upgrade)
            .collect()
    }

    /// Stops listening away from home. The relay follower ends first, so it
    /// can tell nobody anything any more.
    async fn stop(self) {
        if let Some(measure) = &self.measure {
            measure.abort();
        }
        self.follow.abort();
        let _ = self.follow.await;
        self.accept.abort();
        self.endpoint.close().await;
    }

    /// For `Drop`: stops what runs for it without waiting.
    pub(super) fn abandon(self) {
        if let Some(measure) = &self.measure {
            measure.abort();
        }
        self.follow.abort();
        self.accept.abort();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let endpoint = self.endpoint;
            runtime.spawn(async move { endpoint.close().await });
        }
    }
}

/// The second endpoint's state and what it is made from.
pub(super) struct AwayCtl {
    pub(super) state: tokio::sync::Mutex<State>,
    shared: Arc<Shared>,
    pools: Arc<Pools>,
    secret_key: SecretKey,
    /// The address the home endpoint was bound to on purpose, if any: the
    /// away endpoint then binds the same IP, any port.
    bind: Option<SocketAddr>,
    #[cfg(test)]
    pub(super) test_relays: Option<iroh::RelayMap>,
    #[cfg(test)]
    pub(super) test_dns: Option<iroh::dns::DnsResolver>,
}

impl AwayCtl {
    pub(super) fn new(
        shared: Arc<Shared>,
        pools: Arc<Pools>,
        secret_key: SecretKey,
        bind: Option<SocketAddr>,
    ) -> Self {
        Self {
            state: tokio::sync::Mutex::new(State::Off),
            shared,
            pools,
            secret_key,
            bind,
            #[cfg(test)]
            test_relays: None,
            #[cfg(test)]
            test_dns: None,
        }
    }

    /// Starts, changes or stops the away endpoint. The same list again, or
    /// off while off, does nothing.
    pub(super) async fn set(
        self: Arc<Self>,
        relays: Option<RelayList>,
    ) -> Result<(), LinkHostError> {
        let relays = relays.filter(|relays| !relays.is_empty());
        let mut state = self.state.lock().await;
        match (&*state, &relays) {
            (State::ShutDown, _) => return Err(LinkHostError::ShutDown),
            (State::Off, None) => return Ok(()),
            (
                State::On {
                    relays: current, ..
                },
                Some(new),
            ) if current == new => return Ok(()),
            _ => {}
        }
        // Bind first: a list nobody listens on is never told.
        let started = match &relays {
            Some(list) => Some(self.endpoint(list).await?),
            None => None,
        };
        let old = match std::mem::replace(&mut *state, State::Off) {
            State::On { away, .. } => Some(away),
            _ => None,
        };
        // Nobody new through the endpoint that is going: a phone accepted
        // while the others are told would miss the news and go on after
        // the switch.
        if let Some(old) = &old {
            old.follow.abort();
            old.accept.abort();
        }
        let through_old = old.as_ref().map(Away::live).unwrap_or_default();
        // The new list, numbered, to every phone; those connected through
        // the endpoint that is going are waited for.
        if let Some(info) = self.shared.publish(relays.clone().unwrap_or_default()) {
            let going: HashSet<usize> = through_old.iter().map(Connection::stable_id).collect();
            for conn in self.shared.connections() {
                if !going.contains(&conn.stable_id()) {
                    tokio::spawn(send_info(conn, info.clone(), false));
                }
            }
            let mut waits = JoinSet::new();
            for conn in &through_old {
                waits.spawn(send_info(conn.clone(), info.clone(), true));
            }
            let _ = tokio::time::timeout(DELIVERY, async {
                while waits.join_next().await.is_some() {}
            })
            .await;
        }
        if let Some(old) = old {
            // Off: a close code the phone keeps as "no relay any more", in
            // case what it was told did not arrive. Changed: it reconnects
            // through the new list it was told.
            let code = match relays {
                Some(_) => close::DONE,
                None => close::AWAY_OFF,
            };
            // Every connection still on it, with the code, including one
            // whose handshake was under way when accepting stopped.
            for conn in old.live() {
                conn.close(VarInt::from_u32(code), b"");
            }
            old.stop().await;
        }
        *state = match (relays, started) {
            (Some(relays), Some(endpoint)) => {
                let away = self.run(endpoint, relays.clone());
                State::On { relays, away }
            }
            _ => State::Off,
        };
        Ok(())
    }

    /// Stops the away endpoint for good (the link is shutting down).
    pub(super) async fn shut_down(&self) {
        let mut state = self.state.lock().await;
        if let State::On { away, .. } = std::mem::replace(&mut *state, State::ShutDown) {
            away.stop().await;
        }
    }

    pub(super) async fn is_on(&self) -> bool {
        matches!(*self.state.lock().await, State::On { .. })
    }

    /// Accepts phones on `endpoint` and follows the relay it is on.
    fn run(&self, endpoint: Endpoint, relays: RelayList) -> Away {
        let conns: Registry = Arc::default();
        let accept = tokio::spawn(accept_loop(
            endpoint.clone(),
            self.shared.clone(),
            self.pools.clone(),
            Some(conns.clone()),
        ));
        let follow = tokio::spawn(follow_relay(
            endpoint.watch_addr(),
            relays,
            Arc::downgrade(&self.shared),
        ));
        // The owner's real test: the home's network report every 10 s,
        // while this endpoint runs (ended with the relay follower).
        let measure = self.shared.measure.then(|| {
            tokio::spawn(crate::measure::follow_endpoint(
                "home",
                "away",
                endpoint.clone(),
            ))
        });
        Away {
            endpoint,
            accept,
            follow,
            measure,
            conns,
        }
    }

    /// The away endpoint: the home's key, the relays, use only.
    async fn endpoint(&self, relays: &RelayList) -> Result<Endpoint, LinkHostError> {
        let map = relays.relay_map();
        #[cfg(test)]
        let map = self.test_relays.clone().unwrap_or(map);
        // The system's resolver only: never the public resolvers iroh falls
        // back on by default.
        let dns = iroh::dns::DnsResolver::builder()
            .with_system_defaults()
            .with_fallback_mode(iroh::dns::FallbackMode::Never)
            .build();
        #[cfg(test)]
        let dns = self.test_dns.clone().unwrap_or(dns);
        // No captive-portal check: it is a plain-HTTP request to each relay,
        // the only one iroh would make unencrypted.
        let mut report = NetReportConfig::default();
        report.captive_portal_check = false;
        let builder = Endpoint::builder(presets::Minimal)
            .secret_key(self.secret_key.clone())
            .relay_mode(RelayMode::Custom(map))
            .dns_resolver(dns)
            .net_report_config(report)
            .clear_address_lookup()
            // Use only: a pairing here fails in the TLS handshake already.
            .alpns(vec![ALPN_API.to_vec()])
            .transport_config(
                QuicTransportConfig::builder()
                    .max_concurrent_bidi_streams(VarInt::from_u32(MAX_STREAMS_PER_CONN))
                    .max_concurrent_uni_streams(VarInt::from_u32(0))
                    .build(),
            )
            .hooks(Gate {
                shared: self.shared.clone(),
                home_endpoint: false,
            });
        #[cfg(test)]
        let builder = if self.test_relays.is_some() {
            builder.ca_tls_config(iroh::tls::CaTlsConfig::insecure_skip_verify())
        } else {
            builder
        };
        // Any free port: address discovery with the relays maps this one,
        // never the home endpoint's. Bound like the home endpoint when that
        // one was bound to one address on purpose (tests, examples).
        let builder = match self.bind {
            Some(addr) if !addr.ip().is_unspecified() => builder
                .clear_ip_transports()
                .bind_addr(SocketAddr::new(addr.ip(), 0))
                .map_err(|err| LinkHostError::Away(err.to_string()))?,
            _ => builder,
        };
        builder
            .bind()
            .await
            .map_err(|err| LinkHostError::Away(err.to_string()))
    }
}

/// Keeps the relays phones are told in step with the relay the away
/// endpoint is on: that one first. Aborted before its endpoint changes.
async fn follow_relay(
    mut addrs: impl Watcher<Value = EndpointAddr>,
    relays: RelayList,
    shared: Weak<Shared>,
) {
    loop {
        let current = addrs.get().relay_urls().next().cloned();
        let ordered = match &current {
            Some(url) => relays.with_first(url),
            None => relays.clone(),
        };
        let Some(shared) = shared.upgrade() else {
            return;
        };
        if let Some(info) = shared.publish(ordered) {
            for conn in shared.connections() {
                tokio::spawn(send_info(conn, info.clone(), false));
            }
        }
        drop(shared);
        if addrs.updated().await.is_err() {
            return;
        }
    }
}

/// Sends `info` to the phone on `conn`, on a one-way stream of its own;
/// with `acknowledged`, until the phone has acknowledged all of it. A phone
/// that cannot take it now hears it on its next connection.
pub(super) async fn send_info(conn: Connection, info: LinkInfo, acknowledged: bool) {
    let Ok(json) = serde_json::to_vec(&info) else {
        return;
    };
    let send = async {
        let mut stream = conn.open_uni().await.ok()?;
        stream.write_all(&json).await.ok()?;
        stream.finish().ok()?;
        if acknowledged {
            stream.stopped().await.ok()?;
        }
        Some(())
    };
    if tokio::time::timeout(Duration::from_secs(10), send)
        .await
        .ok()
        .flatten()
        .is_none()
    {
        tracing::debug!("could not tell a phone where the home can be reached");
    }
}
