//! The plugin's iOS and iPadOS side (`ios/`, a Swift package linked into
//! the app): see `ios/Sources/PanelPlugin.swift`.

use serde::Serialize;
use tauri::Runtime;
use tauri::plugin::mobile::PluginInvokeError;
use tauri::plugin::{PluginApi, PluginHandle};

// `@_cdecl("init_plugin_vesta_panel")` in `PanelPlugin.swift`.
tauri::ios_plugin_binding!(init_plugin_vesta_panel);

/// Loads the Swift side.
pub(super) fn register<R: Runtime>(api: &PluginApi<R, ()>) -> Result<Panel<R>, PluginInvokeError> {
    api.register_ios_plugin(init_plugin_vesta_panel).map(Panel)
}

/// The panel's native side on iOS, managed as app state by
/// [`super::init`].
pub struct Panel<R: Runtime>(pub(super) PluginHandle<R>);

#[derive(Serialize)]
struct On {
    on: bool,
}

impl<R: Runtime> Panel<R> {
    /// Turns the idle timer off (the screen stays on while the app is in
    /// the foreground) or on again.
    pub fn set_keep_on(&self, on: bool) -> Result<(), PluginInvokeError> {
        self.0.run_mobile_plugin("setKeepScreenOn", On { on })
    }
}
