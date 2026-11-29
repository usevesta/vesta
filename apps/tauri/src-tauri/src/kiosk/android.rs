//! Android, through the app's panel plugin (`apps/tauri/plugins/panel`,
//! Kotlin):
//! - The screen stays on while the panel is in the foreground
//!   (`FLAG_KEEP_SCREEN_ON` on the activity's window; Android lets it time
//!   out again as soon as the app is in the background).
//! - What the home needs with the screen off ([`KeepRunning`]): the
//!   permission for its quiet notice (Android 13+), Android's battery
//!   exemption, and "Open VESTA when this tablet starts" (VESTA as the
//!   tablet's Home screen). Each is asked through Android's own dialog the
//!   first time and through its settings after a "no". The foreground
//!   service itself is started and stopped with the hub
//!   (`crate::android_home`).
//!
//! Still to come in that plugin:
//! - Brightness: `WindowManager.LayoutParams.screenBrightness` on the
//!   window, restored with `BRIGHTNESS_OVERRIDE_NONE`.
//! - Kiosk mode: `startLockTask()`, which only locks for real when the app
//!   is Device Owner (`locks_device`).

use tauri::plugin::mobile::PluginInvokeError;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_vesta_panel::Panel;

use super::{KeepRunning, KioskCapabilities, KioskError, KioskHost};

pub(super) fn host<R: Runtime>(app: &AppHandle<R>) -> Box<dyn KioskHost> {
    Box::new(AndroidKiosk { app: app.clone() })
}

struct AndroidKiosk<R: Runtime> {
    app: AppHandle<R>,
}

impl<R: Runtime> AndroidKiosk<R> {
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

impl<R: Runtime> KioskHost for AndroidKiosk<R> {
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

    fn keep_running(&self) -> KeepRunning {
        self.panel("read what the home may do with the screen off", |panel| {
            panel.keep_running()
        })
        .unwrap_or_default()
    }

    fn allow_notice(&self) -> Result<KeepRunning, KioskError> {
        self.panel("ask for the notice", |panel| panel.allow_notice())
    }

    fn allow_battery(&self) -> Result<KeepRunning, KioskError> {
        self.panel("ask to leave battery saving", |panel| panel.allow_battery())
    }

    fn set_open_on_start(&self, on: bool) -> Result<KeepRunning, KioskError> {
        self.panel("change what opens when the tablet starts", |panel| {
            panel.set_open_on_start(on)
        })
    }
}
