//! The kind of network the phone is on, as its system says it, told to the
//! phone's proxy (`PhoneProxy::set_network`): on mobile data the phone
//! reaches its home through the home's relays at once, and sends nothing to
//! home-network addresses nor asks for the home's name there.
//!
//! - Android: `NetworkWatch.kt` (the panel plugin), from `android.rs`.
//! - iOS: the system's path monitor (`PanelPlugin.swift`), from `ios.rs`;
//!   its facts become the same kinds (`NetworkPath::class`).
//!
//! Each report counts, the same kind again included: the proxy then looks
//! at its paths again (another Wi-Fi, a network that came back).
//!
//! The kind is asked before the proxy starts (`ProxyOptions::network`), so
//! the phone's first try at its home already knows it: on mobile data it
//! never sends a packet to the home's own addresses, not even at start.

use std::sync::{Mutex, PoisonError};

use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_vesta_panel::NetworkClass;
use vesta_link::proxy::NetworkKind;

use super::PhoneShell;

/// The proxy's word for what the system says.
pub fn kind_of(network: NetworkClass) -> NetworkKind {
    match network {
        NetworkClass::Local => NetworkKind::Local,
        NetworkClass::Mobile => NetworkKind::Mobile,
        NetworkClass::Unknown => NetworkKind::Unknown,
    }
}

/// Tells the proxy what the system says now; `false` while the phone's
/// shell does not exist yet (the proxy is still starting).
fn tell<R: Runtime>(app: &AppHandle<R>, network: NetworkClass) -> bool {
    let Some(shell) = app.try_state::<PhoneShell>() else {
        return false;
    };
    let kind = kind_of(network);
    // The kind only: never which network.
    tracing::info!(?kind, "the network in use, as the system says");
    shell.phone().proxy().set_network(kind);
    true
}

/// The answer to "which network now?" and the changes after it, in the
/// right order: the answer may be older than a change already told, and
/// must not undo it; and a change that comes while the proxy is still
/// starting is told once it is there ([`FirstAndChanges::flush`]).
#[derive(Default)]
pub struct FirstAndChanges {
    state: Mutex<Told>,
}

#[derive(Default)]
struct Told {
    changed: bool,
    untold: Option<NetworkClass>,
}

impl FirstAndChanges {
    /// A change, from the system's callback.
    pub fn change<R: Runtime>(&self, app: &AppHandle<R>, network: NetworkClass) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.changed = true;
        state.untold = (!tell(app, network)).then_some(network);
    }

    /// The answer to the question asked at start: told only if no change
    /// came first.
    #[cfg_attr(target_os = "ios", allow(dead_code))]
    pub fn first<R: Runtime>(&self, app: &AppHandle<R>, network: NetworkClass) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.changed && !tell(app, network) {
            state.untold = Some(network);
        }
    }

    /// Once the phone's shell exists: tells a change that came before it,
    /// unless it is the kind the proxy started with (`started`), as the
    /// system's first word, sent as an event too, always is.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn flush<R: Runtime>(&self, app: &AppHandle<R>, started: NetworkKind) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(network) = state.untold.take()
            && kind_of(network) != started
        {
            tell(app, network);
        }
    }
}
