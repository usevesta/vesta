//! The native side of the VESTA app on a phone (AGENTS.md: native code
//! lives in Tauri plugins, not in hand-edited generated projects). Only the
//! app built without the home inside (the phone's side) registers it.
//!
//! **Android** (`android/`, an Android library merged into the app):
//! - The link in the code on the wall panel when Android opens the app with
//!   it (the phone's camera app, `https://pair.usevesta.com/p#…`), through
//!   an activity alias enabled from installation. The wall tablet (the
//!   same app with the home inside) declares it too but never registers
//!   this plugin, so there such a link only opens the panel. The link waits
//!   on the Kotlin side until Rust takes it ([`Phone::take_link`]); the
//!   event only says one is waiting.
//! - Sealing the per-home keys with an AES-256-GCM key in the Android
//!   Keystore ([`Phone::seal`], [`Phone::open`]), and the app's no-backup
//!   folder ([`Phone::no_backup_dir`]) for the sealed keys and the list of
//!   homes, which Android leaves out of its backups.
//! - A Wi-Fi multicast lock while the app is on screen, so the phone can
//!   find its home on the Wi-Fi by name after the home's address changed.
//!
//! The page never calls this plugin: it declares no commands, so no
//! capability can grant them. Other platforms get an empty plugin.

use tauri::Runtime;
use tauri::plugin::{Builder, TauriPlugin};

/// The plugin name (`tauri-plugin-<name>`).
const NAME: &str = "vesta-phone";

/// Registers the plugin; on Android it manages a [`Phone`].
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new(NAME)
        .setup(|_app, _api| {
            #[cfg(target_os = "android")]
            {
                use tauri::Manager;
                let handle = _api.register_android_plugin(android::PACKAGE, android::CLASS)?;
                _app.manage(Phone(handle));
            }
            Ok(())
        })
        .build()
}

/// Why the Kotlin side could not seal or open a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealError {
    /// The sealed key will never open: the Keystore key is gone (the app's
    /// data was cleared, a backup restored on another phone) or the sealed
    /// key was changed. "Add this phone again".
    Gone,
    /// Anything else; trying again later may work.
    Failed,
}

impl SealError {
    /// `invoke.reject("gone")` from `PhonePlugin.kt`, anything else is
    /// `Failed`.
    pub fn from_rejection(message: Option<&str>) -> Self {
        if message == Some("gone") {
            Self::Gone
        } else {
            Self::Failed
        }
    }
}

#[cfg(target_os = "android")]
pub use android::Phone;

#[cfg(target_os = "android")]
mod android {
    use std::path::PathBuf;

    use serde::{Deserialize, Serialize};
    use tauri::Runtime;
    use tauri::ipc::{Channel, InvokeResponseBody};
    use tauri::plugin::PluginHandle;
    use tauri::plugin::mobile::PluginInvokeError;

    use super::SealError;

    /// `android/src/main/java/PhonePlugin.kt`.
    pub(super) const PACKAGE: &str = "com.usevesta.phone";
    pub(super) const CLASS: &str = "PhonePlugin";
    /// `PhonePlugin.LINK_EVENT`.
    const LINK_EVENT: &str = "link";

    /// The phone's native side on Android, managed as app state by
    /// [`super::init`]. Each call waits for the Kotlin side: call it off
    /// the async threads.
    pub struct Phone<R: Runtime>(pub(super) PluginHandle<R>);

    /// Tauri's built-in `registerListener` command on every Android plugin.
    #[derive(Serialize)]
    struct RegisterListener {
        event: &'static str,
        handler: Channel,
    }

    #[derive(Deserialize)]
    struct Link {
        #[serde(default)]
        link: Option<String>,
    }

    #[derive(Deserialize)]
    struct Paths {
        no_backup: PathBuf,
    }

    #[derive(Deserialize)]
    struct Name {
        #[serde(default)]
        name: Option<String>,
    }

    #[derive(Serialize)]
    struct SealArgs<'a> {
        key: &'a str,
    }

    #[derive(Deserialize)]
    struct Sealed {
        sealed: String,
    }

    #[derive(Serialize)]
    struct OpenArgs<'a> {
        sealed: &'a str,
    }

    #[derive(Deserialize)]
    struct Opened {
        key: String,
    }

    fn seal_error(error: PluginInvokeError) -> SealError {
        match error {
            PluginInvokeError::InvokeRejected(response) => {
                SealError::from_rejection(response.message.as_deref())
            }
            _ => SealError::Failed,
        }
    }

    impl<R: Runtime> Phone<R> {
        /// The link Android opened the app with since the last call, once.
        pub fn take_link(&self) -> Result<Option<String>, PluginInvokeError> {
            self.0
                .run_mobile_plugin::<Link>("takeLink", ())
                .map(|answer| answer.link)
        }

        /// Calls `on_link` (on Android's main thread: keep it short) each
        /// time Android opens the app with a link; take it with
        /// [`Phone::take_link`].
        pub fn watch_links(
            &self,
            on_link: impl Fn() + Send + Sync + 'static,
        ) -> Result<(), PluginInvokeError> {
            let handler = Channel::new(move |_body: InvokeResponseBody| {
                on_link();
                Ok(())
            });
            self.0.run_mobile_plugin(
                "registerListener",
                RegisterListener {
                    event: LINK_EVENT,
                    handler,
                },
            )
        }

        /// The app's no-backup folder (`Context.getNoBackupFilesDir`).
        pub fn no_backup_dir(&self) -> Result<PathBuf, PluginInvokeError> {
            self.0
                .run_mobile_plugin::<Paths>("paths", ())
                .map(|paths| paths.no_backup)
        }

        /// What the phone calls itself (its device name, or its model).
        pub fn device_name(&self) -> Result<Option<String>, PluginInvokeError> {
            self.0
                .run_mobile_plugin::<Name>("deviceName", ())
                .map(|answer| answer.name)
        }

        /// Seals a key (base64 in, base64 out).
        pub fn seal(&self, key: &str) -> Result<String, SealError> {
            self.0
                .run_mobile_plugin::<Sealed>("seal", SealArgs { key })
                .map(|answer| answer.sealed)
                .map_err(seal_error)
        }

        /// Opens what [`Phone::seal`] made (base64 in, base64 out).
        pub fn open(&self, sealed: &str) -> Result<String, SealError> {
            self.0
                .run_mobile_plugin::<Opened>("open", OpenArgs { sealed })
                .map(|answer| answer.key)
                .map_err(seal_error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SealError;

    /// What `PhonePlugin.kt` rejects with.
    #[test]
    fn seal_rejections() {
        assert_eq!(SealError::from_rejection(Some("gone")), SealError::Gone);
        assert_eq!(SealError::from_rejection(Some("failed")), SealError::Failed);
        assert_eq!(SealError::from_rejection(None), SealError::Failed);
    }
}
