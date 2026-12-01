//! Tests in other crates only (feature `test-relays`; a release build with
//! it does not compile): iroh's relay for tests, on loopback and
//! self-signed, for the app's phone tests against a real home and a real
//! invitation's door, with nothing sent to anyone's relays.
//!
//! Nothing changes until a test calls [`relay`]. From then on, in that
//! process only, every endpoint the link makes that would use a relay (the
//! home's endpoint for away, an invitation's door, the phone's plan B and
//! its endpoint for an invitation) uses that relay instead, trusting its
//! certificate, and links, kept invitations and homes may name a relay on
//! loopback. This crate's own unit tests have their own way in (their
//! options) and never use this.

use std::sync::OnceLock;

use iroh::{RelayMap, RelayUrl};

use crate::away::RelayList;

static RELAY: OnceLock<RelayMap> = OnceLock::new();

/// iroh's relay for tests, started once for this process on a thread of
/// its own (it outlives every test's runtime), and used from now on by
/// every endpoint of the link in this process. Its list, to put in a
/// home's `LinkOptions::away`.
#[allow(clippy::expect_used)]
pub fn relay() -> RelayList {
    let map = RELAY
        .get_or_init(|| {
            let (started, map) = std::sync::mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("vesta-test-relay".to_owned())
                .spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("a runtime for the relay for tests");
                    runtime.block_on(async move {
                        let (map, _url, server) = iroh::test_utils::run_relay_server()
                            .await
                            .expect("the relay for tests starts");
                        let _ = started.send(map);
                        // Runs for as long as the process does.
                        std::future::pending::<()>().await;
                        drop(server);
                    });
                });
            spawned.expect("a thread for the relay for tests");
            map.recv().expect("the relay for tests started")
        })
        .clone();
    RelayList::new(map.urls::<Vec<RelayUrl>>()).expect("the relay for tests is a relay")
}

/// The relay for tests, once a test asked for it.
pub(crate) fn in_use() -> Option<RelayMap> {
    RELAY.get().cloned()
}
