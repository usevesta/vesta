//! The phone on iOS: the kind of network it is on, from the system's path
//! monitor (`NWPathMonitor` in `PanelPlugin.swift`), told to the phone's
//! proxy as Android's is (`network.rs`).
//!
//! [`watch`] runs before the proxy starts, so the phone's first try at its
//! home knows the network. The listener first, then the monitor
//! (`watch_network`): Tauri's list of listeners must not change while the
//! monitor sends. Without the listener the monitor is not started, and the
//! phone tries its home network first everywhere, as before.

use std::sync::Arc;

use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_vesta_panel::{Panel as NativePanel, PanelEvent};
use vesta_link::proxy::NetworkKind;

use super::network::{FirstAndChanges, kind_of};

/// Starts following the network: the kind now, for the proxy to start
/// with, and what keeps the changes, to [`FirstAndChanges::flush`] once the
/// phone's shell exists. `None` when the system cannot be asked.
pub fn watch<R: Runtime>(app: &AppHandle<R>) -> Option<(Arc<FirstAndChanges>, NetworkKind)> {
    let Some(native) = app.try_state::<NativePanel<R>>() else {
        tracing::warn!("the panel plugin is not registered: the kind of network is not known");
        return None;
    };
    let told = Arc::new(FirstAndChanges::default());
    let handle = app.clone();
    let changes = told.clone();
    let watched = native.watch(move |event| {
        if let PanelEvent::NetworkPath { path } = event {
            changes.change(&handle, path.class());
        }
    });
    if let Err(error) = watched {
        tracing::warn!(%error, "the kind of network is not known: home network first");
        return None;
    }
    match native.watch_network() {
        Ok(path) => {
            let kind = kind_of(path.class());
            tracing::info!(?kind, "the network in use at start, as the system says");
            Some((told, kind))
        }
        Err(error) => {
            tracing::warn!(%error, "the kind of network is not known: home network first");
            Some((told, NetworkKind::Unknown))
        }
    }
}
