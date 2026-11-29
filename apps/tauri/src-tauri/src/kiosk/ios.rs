//! iOS/iPadOS, through the app's panel plugin (`apps/tauri/plugins/panel`,
//! Swift). Only a wall panel's page may call these: every iOS build is the
//! phone's app today, whose page is never granted them
//! (`phone::permissions`), so a phone's screen times out as usual. This is
//! here for an iPad on the wall as a client.
//! - The screen stays on while the panel shows: the idle timer is turned
//!   off (`UIApplication.isIdleTimerDisabled`), which iOS only honours
//!   while the app is in the foreground.
//! - The safe area needs no call: WKWebView reports it to the page by
//!   itself (`ios/Sources/PanelPlugin.swift`).
//!
//! Still to come in that plugin:
//! - Brightness: `UIScreen.brightness`, remembering the person's level
//!   and putting it back (iOS does not do that by itself when the app
//!   leaves the foreground).
//! - Guided Access: an app cannot lock the device itself, so `kiosk` stays
//!   false; `locks_device` could report `UIAccessibility.isGuidedAccessEnabled`
//!   (and follow its change notification).

use tauri::plugin::mobile::PluginInvokeError;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_vesta_panel::Panel;

use super::{KioskCapabilities, KioskError, KioskHost};

pub(super) fn host<R: Runtime>(app: &AppHandle<R>) -> Box<dyn KioskHost> {
    Box::new(IosKiosk { app: app.clone() })
}

struct IosKiosk<R: Runtime> {
    app: AppHandle<R>,
}

impl<R: Runtime> IosKiosk<R> {
    /// Calls the panel plugin; any failure is logged and reported as
    /// [`KioskError::Failed`].
    fn panel<T>(
        &self,
        what: &str,
        call: impl FnOnce(&Panel<R>) -> Result<T, PluginInvokeError>,
    ) -> Result<T, KioskError> {
        let panel = self.app.try_state::<Panel<R>>().ok_or_else(|| {
            tracing::warn!("the panel plugin is not registered");
            KioskError::Failed
        })?;
        call(&panel).map_err(|error| {
            tracing::warn!(%error, "could not {what}");
            KioskError::Failed
        })
    }
}

impl<R: Runtime> KioskHost for IosKiosk<R> {
    fn capabilities(&self) -> KioskCapabilities {
        KioskCapabilities {
            keep_awake: true,
            ..KioskCapabilities::default()
        }
    }

    fn set_keep_awake(&self, on: bool) -> Result<(), KioskError> {
        self.panel("keep the screen on", |panel| panel.set_keep_on(on))
    }

    fn set_brightness(&self, _percent: u8) -> Result<(), KioskError> {
        Err(KioskError::Unsupported)
    }

    fn restore_brightness(&self) -> Result<(), KioskError> {
        Err(KioskError::Unsupported)
    }

    fn enter_kiosk(&self) -> Result<(), KioskError> {
        Err(KioskError::Unsupported)
    }

    fn exit_kiosk(&self) -> Result<(), KioskError> {
        Err(KioskError::Unsupported)
    }
}
