//! Where the home says it can be reached away from home: its relays, the
//! one it is on first (`away-from-home.md`). The home tells every phone
//! right after admitting its connection, and again whenever that changes
//! (a relay moved, an admin switched it off or on), on one-way streams of
//! its own, numbered. The phone keeps the latest in `homes.json`, so it can
//! reach the home from away even after the connection that told it ended.
//!
//! What a home says is read leniently and narrowed (`RelayList::received`),
//! and written at most once every few seconds: a home that keeps changing
//! its mind cannot keep the phone rewriting its file.

use std::sync::Arc;
use std::time::Duration;

use iroh::EndpointId;
use tokio::time::Instant;

use crate::away::RelayList;
use crate::client::HomeConnection;
use crate::homes::{Homes, HomesError};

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
) {
    let mut last_seq = None;
    let mut pending: Option<RelayList> = None;
    let mut next_write = Instant::now();
    loop {
        let wait = pending.is_some();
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
                pending = Some(RelayList::received(&info.relays, home_on_loopback));
            }
            () = tokio::time::sleep_until(next_write), if wait => {
                if let Some(relays) = pending.take() {
                    keep(&homes, hub, relays).await;
                    next_write = Instant::now() + MIN_WRITE_GAP;
                }
            }
        }
    }
    // What was said last, before the connection ended.
    if let Some(relays) = pending {
        keep(&homes, hub, relays).await;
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
