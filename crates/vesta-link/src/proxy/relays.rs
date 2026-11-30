//! Where the home says it can be reached away from home: its relays, the
//! one it is on first (`away-from-home.md`). The home tells every phone
//! right after admitting its connection, and again whenever that changes
//! (a relay moved, an admin switched it off or on), on one-way streams of
//! its own. The phone keeps the latest in `homes.json`, so it can reach the
//! home from away even after the connection that told it has ended.

use std::sync::Arc;

use iroh::EndpointId;

use crate::client::HomeConnection;
use crate::homes::{Homes, HomesError};

/// Keeps what the home says on `conn` in `homes`, until the connection
/// ends.
pub(crate) async fn learn(conn: Arc<HomeConnection>, homes: Arc<Homes>, hub: EndpointId) {
    while let Some(info) = conn.next_info().await {
        let homes = homes.clone();
        let kept = tokio::task::spawn_blocking(move || homes.learn_relays(&hub, info.relays)).await;
        match kept {
            // Or removed from this phone meanwhile.
            Ok(Ok(()) | Err(HomesError::NotFound)) => {}
            Ok(Err(err)) => tracing::debug!("could not keep where the home can be reached: {err}"),
            Err(err) => tracing::debug!("could not keep where the home can be reached: {err}"),
        }
    }
}
