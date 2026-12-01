//! The home started by its foreground service on the wall tablet, without
//! the panel (`HomeService.kt` in the panel plugin, through `crate::entry`).
//!
//! Android starts the service when the tablet has started
//! (`HomeStarter.kt`, once the home has run on this tablet), again in a new
//! process after the old one died (a crash, or Android or the tablet's
//! maker killing it), and when the panel asks it to keep its home running.
//! Each time the service asks for the home: the one running in this
//! process if there is one, whoever started it, or a new one ([`hub`]).
//! The panel opened later attaches to the same one for its sign-in codes.
//!
//! The service then waits for the home to stop (to take its notice away),
//! stops it when Android stops the service, and tells it when the network
//! in use changes (the link to phones looks at its paths again).
//!
//! Each call catches a panic, which must never cross into Java: it would
//! end the process, and Android would start the service again into the
//! same panic.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;

use vesta_link::seal::KeySealer;

use crate::hub::{self, StartedBy};

/// Starts the home kept in `data_dir` (the app's data folder, the same one
/// the panel uses), or finds it running. `false` if it cannot run: the
/// service then says the home stopped (AGENTS.md rule 7) and the log says
/// why. `context_handed_over`: Android's context reached `ndk-context`
/// (`crate::entry`).
/// `sealer`: the Keystore, which seals the home's key at rest
/// (`hub::android_seal`).
pub fn start(data_dir: PathBuf, context_handed_over: bool, sealer: Arc<dyn KeySealer>) -> bool {
    crate::init_logging();
    if !context_handed_over {
        tracing::warn!(
            "Android's context was not handed over: until a panel opens, use away from home may \
             find no DNS server"
        );
    }
    caught("start the home", false, || {
        match hub::home(&data_dir, StartedBy::Service, Some(sealer)) {
            Ok(_) => true,
            Err(error) => {
                tracing::error!("the home cannot run on this screen: {error:#}");
                false
            }
        }
    })
}

/// Returns once the home running now has stopped (at once if none runs).
pub fn wait_until_stopped() {
    caught("wait for the home", (), || {
        if let Some(home) = hub::running() {
            home.wait_until_stopped();
        }
    });
}

/// Stops the home: Android stopped its service.
pub fn stop() {
    caught("stop the home", (), || {
        tracing::warn!("Android stopped the home's service: stopping the home");
        hub::stop();
    });
}

/// The network in use changed: the home's link looks at its paths again.
/// Off the caller's thread (Android's connectivity thread): a home that is
/// starting holds the process's home for a moment.
pub fn network_changed() {
    let spawned = std::thread::Builder::new()
        .name("vesta-network".to_owned())
        .spawn(|| {
            caught("tell the home the network changed", (), || {
                if let Some(home) = hub::running() {
                    tracing::info!(
                        "the network in use changed: the link to phones looks at its paths again"
                    );
                    tauri::async_runtime::block_on(home.network_change());
                }
            });
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not tell the home the network changed");
    }
}

fn caught<T>(what: &str, or: T, work: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| {
        tracing::error!("could not {what}: it panicked");
        or
    })
}
