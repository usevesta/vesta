//! The home's name as the home says it now, read on every connection. The
//! name a phone heard when it joined is only what the home was called then:
//! a new home is often named after its first phone joined (the first run),
//! and an admin can rename it at any time.
//!
//! One `GET /api/v1/home` (a [`HomeInfo`], which anyone of the home may
//! read) on a stream of its own, in the background once the connection is
//! up: bounded in time and size, and one stream beyond the proxy's own
//! ([`Limits::max_streams`](super::Limits) is 12, the home serves 16). A
//! failure only means the name is learnt next time. A name given on this
//! phone still wins on screen ([`HomeEntry::display_name`]).
//!
//! [`HomeEntry::display_name`]: crate::homes::HomeEntry::display_name

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Limited};
use hyper::header::{ACCEPT, HOST};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use iroh::EndpointId;
use vesta_core::HomeInfo;

use crate::client::HomeConnection;
use crate::homes::{Homes, HomesError};

/// The Hub's route for the home's name (`vesta-hub`, `home.rs`).
const HOME_ROUTE: &str = "/api/v1/home";
/// A name and a flag.
const MAX_ANSWER_BYTES: usize = 4 * 1024;
/// For the whole exchange.
const TIMEOUT: Duration = Duration::from_secs(10);

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// Asks the home what it is called now and keeps that in `homes`.
pub(crate) async fn learn(conn: Arc<HomeConnection>, homes: Arc<Homes>, hub: EndpointId) {
    let name = match tokio::time::timeout(TIMEOUT, ask(&conn)).await {
        Ok(Ok(Some(name))) => name,
        // Not named yet: the phone keeps what it has.
        Ok(Ok(None)) => return,
        Ok(Err(err)) => {
            tracing::debug!("could not ask the home for its name: {err}");
            return;
        }
        Err(_) => {
            tracing::debug!("the home did not say its name in time");
            return;
        }
    };
    match tokio::task::spawn_blocking(move || homes.learn_home_name(&hub, &name)).await {
        // Or removed from this phone meanwhile.
        Ok(Ok(()) | Err(HomesError::NotFound)) => {}
        Ok(Err(err)) => tracing::debug!("could not keep the home's name: {err}"),
        Err(err) => tracing::debug!("could not keep the home's name: {err}"),
    }
}

/// The home's name, `None` while it has none.
async fn ask(conn: &HomeConnection) -> Result<Option<String>, Failure> {
    let (send, recv) = conn.open_stream().await?;
    let (mut sender, connection) = hyper::client::conn::http1::Builder::new()
        .handshake::<_, Empty<Bytes>>(TokioIo::new(tokio::io::join(recv, send)))
        .await?;
    let exchange = async move {
        let request = Request::get(HOME_ROUTE)
            .header(HOST, "home")
            .header(ACCEPT, "application/json")
            .body(Empty::new())?;
        let response = sender.send_request(request).await?;
        if response.status() != StatusCode::OK {
            return Err(Failure::from(format!(
                "the home answered {}",
                response.status()
            )));
        }
        let body = Limited::new(response.into_body(), MAX_ANSWER_BYTES)
            .collect()
            .await?
            .to_bytes();
        let home: HomeInfo = serde_json::from_slice(&body)?;
        Ok(home.name)
    };
    tokio::select! {
        answer = exchange => answer,
        ended = connection => Err(match ended {
            Ok(()) => Failure::from("the stream ended before the answer"),
            Err(err) => err.into(),
        }),
    }
}
