//! The plugin's iOS and iPadOS side (`ios/`, a Swift package linked into
//! the app): see `ios/Sources/PanelPlugin.swift`.

use serde::Serialize;
use tauri::Runtime;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::plugin::mobile::PluginInvokeError;
use tauri::plugin::{PluginApi, PluginHandle};

use super::{BiometryState, NetworkPath, NotConfirmed, PanelEvent};

/// The event `PanelPlugin.swift` sends (`trigger("panel", …)`), the same
/// name as Android's `PanelPlugin.PANEL_EVENT`.
const PANEL_EVENT: &str = "panel";

/// Tauri's built-in `registerListener` command on every iOS plugin.
#[derive(Serialize)]
struct RegisterListener {
    event: &'static str,
    handler: Channel,
}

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

#[derive(Serialize)]
struct ConfirmBiometry<'a> {
    prompt: &'a str,
    cancel: &'a str,
}

fn not_confirmed(error: PluginInvokeError) -> NotConfirmed {
    match error {
        PluginInvokeError::InvokeRejected(response) => {
            NotConfirmed(response.code.or(response.message))
        }
        _ => NotConfirmed(None),
    }
}

impl<R: Runtime> Panel<R> {
    /// Calls `on_event` for each event the Swift side sends (only
    /// [`PanelEvent::NetworkPath`] on iOS, from the monitor's own queue:
    /// keep it short). Register before [`Panel::watch_network`]: Tauri's
    /// listeners are not safe to change while events are sent.
    pub fn watch(
        &self,
        on_event: impl Fn(PanelEvent) + Send + Sync + 'static,
    ) -> Result<(), PluginInvokeError> {
        let handler = Channel::new(move |body: InvokeResponseBody| {
            match body.deserialize::<PanelEvent>() {
                Ok(event) => on_event(event),
                Err(error) => {
                    tracing::warn!(%error, "unexpected event from the panel's native side");
                }
            }
            Ok(())
        });
        self.0.run_mobile_plugin(
            "registerListener",
            RegisterListener {
                event: PANEL_EVENT,
                handler,
            },
        )
    }

    /// Starts following the path the system uses (`NWPathMonitor`, on its
    /// own queue, never the main thread) and answers what it is now; each
    /// change then arrives as [`PanelEvent::NetworkPath`]. Starting again
    /// only answers.
    pub fn watch_network(&self) -> Result<NetworkPath, PluginInvokeError> {
        #[derive(serde::Deserialize)]
        struct Answer {
            path: NetworkPath,
        }
        self.0
            .run_mobile_plugin::<Answer>("watchNetwork", ())
            .map(|answer| answer.path)
    }

    /// Turns the idle timer off (the screen stays on while the app is in
    /// the foreground) or on again.
    pub fn set_keep_on(&self, on: bool) -> Result<(), PluginInvokeError> {
        self.0.run_mobile_plugin("setKeepScreenOn", On { on })
    }

    /// Two brief vibrations, as the doorbell's notice shows on a phone
    /// with VESTA on screen.
    pub fn vibrate(&self) -> Result<(), PluginInvokeError> {
        self.0.run_mobile_plugin("vibrate", ())
    }

    /// What is set up now, without a prompt; or why no check can be made.
    pub fn biometry_state(&self) -> Result<BiometryState, NotConfirmed> {
        self.0
            .run_mobile_plugin("biometryState", ())
            .map_err(not_confirmed)
    }

    /// The system's prompt showing `prompt` (Face ID or Touch ID only),
    /// then the state read from that same check. Waits for the person,
    /// without holding a thread: drop the future to stop waiting.
    pub async fn confirm_biometry(
        &self,
        prompt: &str,
        cancel: &str,
    ) -> Result<BiometryState, NotConfirmed> {
        self.0
            .run_mobile_plugin_async("confirmBiometry", ConfirmBiometry { prompt, cancel })
            .await
            .map_err(not_confirmed)
    }
}
