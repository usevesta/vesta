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
/// How many times a phone of this process dialled each door.
static DIALS: std::sync::Mutex<Vec<(iroh::EndpointId, usize)>> = std::sync::Mutex::new(Vec::new());

/// How many times a phone of this process dialled the door `door` (every
/// look, answer and status starts with a dial): what a test checks to
/// prove nothing went out before "Open".
#[allow(clippy::expect_used)]
pub fn dials_to(door: &iroh::EndpointId) -> usize {
    DIALS
        .lock()
        .expect("the dial count")
        .iter()
        .find(|(dialled, _)| dialled == door)
        .map_or(0, |(_, count)| *count)
}

/// A phone of this process dials `door`.
pub(crate) fn dialled(door: iroh::EndpointId) {
    let mut dials = DIALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match dials.iter_mut().find(|(dialled, _)| *dialled == door) {
        Some((_, count)) => *count += 1,
        None => dials.push((door, 1)),
    }
}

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

/// The forms an invitation's secret would take if it were written down
/// (base64 as links write it, standard base64, hex), for tests that look
/// for it in files and logs. Panics on a link that does not read, so that
/// such a test never passes by looking for nothing.
pub fn secret_forms(link: &str) -> Vec<String> {
    use base64::Engine as _;
    let Ok(payload) = crate::payload::InvitationPayload::from_link(link) else {
        panic!("not an invitation that reads: its secret cannot be looked for");
    };
    let secret = payload.secret.expose();
    vec![
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret),
        base64::engine::general_purpose::STANDARD.encode(secret),
        secret.iter().map(|byte| format!("{byte:02x}")).collect(),
    ]
}
