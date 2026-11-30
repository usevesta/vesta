//! Where the home says it can be reached away from home: its relays, the
//! one it is on first (`away-from-home.md`). The home tells every phone
//! right after admitting its connection, and again whenever that changes
//! (a relay moved, an admin switched it off or on), on one-way streams of
//! its own, numbered. The phone keeps the latest in `homes.json`, so it can
//! reach the home from away even after the connection that told it ended.
//!
//! With them come the home's addresses on the home network (what its code
//! carries), so a phone connected the long way comes home to the right
//! place, even after the home's address changed while it was away.
//!
//! What a home says is read leniently and narrowed (`RelayList::received`,
//! `LinkInfo::home_addrs`), and written at most once every few seconds for
//! each home, across its connections: a home that keeps changing its mind,
//! or keeps reconnecting, cannot keep the phone rewriting its file.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use iroh::EndpointId;
use tokio::time::Instant;

use crate::away::RelayList;
use crate::client::HomeConnection;
use crate::homes::{Homes, HomesError};

/// When the next write of what a home said may happen: one for each
/// active home, shared by its connections' learners.
pub(crate) type NextWrite = Arc<Mutex<Instant>>;

/// What the home said last, not written yet.
struct Said {
    relays: RelayList,
    addrs: Vec<SocketAddr>,
}

/// The shortest time between two writes of what the home said.
const MIN_WRITE_GAP: Duration = Duration::from_secs(5);

/// Keeps what the home says on `conn` in `homes`, until the connection
/// ends (or the proxy stops this task). `home_on_loopback`: the home
/// answers on this device only, so a relay on loopback is acceptable.
pub(crate) async fn learn(
    conn: Arc<HomeConnection>,
    homes: Arc<Homes>,
    hub: EndpointId,
    home_on_loopback: bool,
    next_write: NextWrite,
) {
    let mut last_seq = None;
    let mut pending: Option<Said> = None;
    loop {
        let wait = pending.is_some();
        let next = *next_write.lock().unwrap_or_else(PoisonError::into_inner);
        tokio::select! {
            info = conn.next_info() => {
                let Some(info) = info else {
                    break;
                };
                // Two messages read out of order: the later one wins.
                if last_seq.is_some_and(|last| info.seq <= last) {
                    continue;
                }
                last_seq = Some(info.seq);
                pending = Some(Said {
                    relays: RelayList::received(&info.relays, home_on_loopback),
                    addrs: info.home_addrs(home_on_loopback),
                });
            }
            () = tokio::time::sleep_until(next), if wait => {
                if let Some(said) = pending.take() {
                    *next_write.lock().unwrap_or_else(PoisonError::into_inner) =
                        Instant::now() + MIN_WRITE_GAP;
                    keep_said(&homes, hub, said).await;
                }
            }
        }
    }
    // What was said last, before the connection ended; never a list of
    // relays from before the home closed it as switched off (the run loop
    // keeps "none" then, after this).
    if let Some(mut said) = pending {
        if conn.switched_off() {
            said.relays = RelayList::default();
        }
        keep_said(&homes, hub, said).await;
    }
}

/// Writes the relays and the home-network addresses the home said.
async fn keep_said(homes: &Arc<Homes>, hub: EndpointId, said: Said) {
    keep(homes, hub, said.relays).await;
    if said.addrs.is_empty() {
        return;
    }
    let homes = homes.clone();
    let kept = tokio::task::spawn_blocking(move || homes.learn_home_addrs(&hub, &said.addrs)).await;
    match kept {
        Ok(Ok(()) | Err(HomesError::NotFound)) => {}
        Ok(Err(err)) => tracing::debug!("could not keep where the home answers: {err}"),
        Err(err) => tracing::debug!("could not keep where the home answers: {err}"),
    }
}

/// Writes `relays` for the home off the async threads.
pub(crate) async fn keep(homes: &Arc<Homes>, hub: EndpointId, relays: RelayList) {
    let homes = homes.clone();
    let kept = tokio::task::spawn_blocking(move || homes.learn_relays(&hub, relays)).await;
    match kept {
        // Or removed from this phone meanwhile.
        Ok(Ok(()) | Err(HomesError::NotFound)) => {}
        Ok(Err(err)) => tracing::debug!("could not keep where the home can be reached: {err}"),
        Err(err) => tracing::debug!("could not keep where the home can be reached: {err}"),
    }
}
