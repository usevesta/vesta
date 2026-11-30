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
//! - The face or fingerprint check before a sensitive command, tied to
//!   what was set up when the phone joined each home: a key of the home's
//!   own in the Keystore that a face or finger added invalidates, made only
//!   at a tie ([`Phone::tie_status`], [`Phone::tie`], [`Phone::check`],
//!   [`Phone::forget_tie`]; `ConfirmTie.kt`).
//! - A Wi-Fi multicast lock while the app is on screen, so the phone can
//!   find its home on the Wi-Fi by name after the home's address changed.
//! - The app's own scanner for the code on the wall panel (CameraX and
//!   ZXing, nothing of Google's services): the camera permission, a scan
//!   (`Phone::scan`, whose text comes back here only) and its cancel, the
//!   app's page in the phone's settings; and whether Google's scanner could
//!   read right now instead (`Phone::system_reader`), asked without
//!   downloading anything.
//!
//! The page never calls this plugin: it declares no commands, so no
//! capability can grant them. Other platforms get an empty plugin.

use std::fmt;

use serde::Deserialize;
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

/// A new tie (`ConfirmTie.kt`): the new key's name and the bytes it sealed
/// (base64).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NewTie {
    pub alias: String,
    pub sealed: String,
}

/// Why the face or fingerprint check, or a tie, did not confirm: the name
/// `PhonePlugin.kt` rejected with (`changed`, the prompt's errors such as
/// `userCancel`, or why no check can be made such as `biometryNotEnrolled`),
/// `None` when the plugin could not be asked at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotConfirmed(pub Option<String>);

/// What the app's own scanner answered (`CodeScanner.kt`). Its `Debug`
/// never shows what was read.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Scanned {
    /// A code was read: its text (the pairing link, a secret).
    Read { text: String },
    /// Cancelled, or ended by a newer scan.
    Cancelled,
    /// The camera may not be used.
    Refused,
    /// The camera did not start (in use elsewhere, broken, none).
    Failed,
}

impl fmt::Debug for Scanned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { .. } => f.write_str("Read(…)"),
            Self::Cancelled => f.write_str("Cancelled"),
            Self::Refused => f.write_str("Refused"),
            Self::Failed => f.write_str("Failed"),
        }
    }
}

/// The camera permission, in the words of Tauri's Kotlin plugins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CameraPermission {
    Granted,
    /// Refused for good: only the phone's settings can change it.
    Denied,
    /// Not asked yet.
    Prompt,
    /// Refused once: the question can be asked again.
    PromptWithRationale,
}

/// What the phone says about Google's scanner (`SystemReader.kt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemReader {
    /// No Play services on this phone.
    Absent,
    /// Play services is there but disabled, out of date or not answering.
    Unavailable,
    /// Its code-reading part is not on the phone (it would be downloaded).
    NotDownloaded,
    /// It can read a code right now.
    Ready,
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

    use super::{CameraPermission, NewTie, NotConfirmed, Scanned, SealError, SystemReader};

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

    /// Tauri's built-in `checkPermissions` / `requestPermissions` answer.
    #[derive(Deserialize)]
    struct Permissions {
        camera: CameraPermission,
    }

    /// Tauri's built-in `requestPermissions` arguments.
    #[derive(Serialize)]
    struct RequestPermissions {
        permissions: [&'static str; 1],
    }

    #[derive(Serialize)]
    struct ScanArgs {
        ticket: u64,
    }

    #[derive(Deserialize)]
    struct SystemReaderState {
        state: SystemReader,
    }

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct TieStatusArgs<'a> {
        alias: Option<&'a str>,
        sealed: Option<&'a str>,
    }

    #[derive(Deserialize)]
    struct TieStatus {
        status: String,
    }

    #[derive(Serialize)]
    struct TieArgs<'a> {
        home: &'a str,
        prompt: &'a str,
        cancel: &'a str,
    }

    #[derive(Serialize)]
    struct KeepTiesArgs<'a> {
        aliases: &'a [String],
    }

    #[derive(Deserialize)]
    struct Forgotten {
        forgotten: u32,
    }

    #[derive(Serialize)]
    struct CheckArgs<'a> {
        alias: &'a str,
        sealed: &'a str,
        prompt: &'a str,
        cancel: &'a str,
    }

    #[derive(Serialize)]
    struct ForgetTieArgs<'a> {
        alias: &'a str,
    }

    fn not_confirmed(error: PluginInvokeError) -> NotConfirmed {
        match error {
            PluginInvokeError::InvokeRejected(response) => NotConfirmed(response.message),
            _ => NotConfirmed(None),
        }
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

        /// Whether the app may use the camera, as it is now.
        pub fn camera(&self) -> Result<CameraPermission, PluginInvokeError> {
            self.0
                .run_mobile_plugin::<Permissions>("checkPermissions", ())
                .map(|answer| answer.camera)
        }

        /// Asks for the camera (Android's own question), unless refused for
        /// good; answers what it is afterwards.
        pub fn ask_camera(&self) -> Result<CameraPermission, PluginInvokeError> {
            self.0
                .run_mobile_plugin::<Permissions>(
                    "requestPermissions",
                    RequestPermissions {
                        permissions: ["camera"],
                    },
                )
                .map(|answer| answer.camera)
        }

        /// This app's page in the phone's settings (answers at once).
        pub fn open_app_settings(&self) -> Result<(), PluginInvokeError> {
            self.0.run_mobile_plugin("openAppSettings", ())
        }

        /// Whether Google's scanner could read a code right now. Waits for
        /// Play services, up to a second.
        pub fn system_reader(&self) -> Result<SystemReader, PluginInvokeError> {
            self.0
                .run_mobile_plugin::<SystemReaderState>("systemReader", ())
                .map(|answer| answer.state)
        }

        /// Reads one code with the app's own scanner: waits until a code is
        /// read, the scan is cancelled ([`Phone::cancel_scan`] with this
        /// `ticket` or a later one) or the camera fails.
        pub fn scan(&self, ticket: u64) -> Result<Scanned, PluginInvokeError> {
            self.0.run_mobile_plugin("scan", ScanArgs { ticket })
        }

        /// Ends scan `ticket` and any before it, even one not started yet.
        pub fn cancel_scan(&self, ticket: u64) -> Result<(), PluginInvokeError> {
            self.0.run_mobile_plugin("cancelScan", ScanArgs { ticket })
        }

        /// What a home's tie says now, before any prompt (`ConfirmTie.kt`):
        /// `tied`, `changed` or `notTied`.
        pub fn tie_status(
            &self,
            alias: Option<&str>,
            sealed: Option<&str>,
        ) -> Result<String, PluginInvokeError> {
            self.0
                .run_mobile_plugin::<TieStatus>("tieStatus", TieStatusArgs { alias, sealed })
                .map(|answer| answer.status)
        }

        /// Makes a new key for `home` (under a name no key has) and,
        /// through the system's prompt showing `prompt`, seals fresh bytes
        /// with it. Waits for the person, without holding a thread: drop
        /// the future to stop waiting (the key of a tie never answered is
        /// swept later, [`Phone::keep_ties`]).
        pub async fn tie(
            &self,
            home: &str,
            prompt: &str,
            cancel: &str,
        ) -> Result<NewTie, NotConfirmed> {
            self.0
                .run_mobile_plugin_async::<NewTie>(
                    "tie",
                    TieArgs {
                        home,
                        prompt,
                        cancel,
                    },
                )
                .await
                .map_err(not_confirmed)
        }

        /// The check before a sensitive command: the prompt, then the
        /// home's key must open what [`Phone::tie`] sealed. Waits for the
        /// person, as [`Phone::tie`]; `changed` without a prompt when it
        /// never will.
        pub async fn check(
            &self,
            alias: &str,
            sealed: &str,
            prompt: &str,
            cancel: &str,
        ) -> Result<(), NotConfirmed> {
            self.0
                .run_mobile_plugin_async::<()>(
                    "check",
                    CheckArgs {
                        alias,
                        sealed,
                        prompt,
                        cancel,
                    },
                )
                .await
                .map_err(not_confirmed)
        }

        /// Forgets every key of this kind but `aliases` (those the homes
        /// keep): how many went. Does nothing while a prompt is open.
        pub fn keep_ties(&self, aliases: &[String]) -> Result<u32, PluginInvokeError> {
            self.0
                .run_mobile_plugin::<Forgotten>("keepTies", KeepTiesArgs { aliases })
                .map(|answer| answer.forgotten)
        }

        /// Forgets a home's key.
        pub fn forget_tie(&self, alias: &str) -> Result<(), PluginInvokeError> {
            self.0
                .run_mobile_plugin("forgetTie", ForgetTieArgs { alias })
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
    use super::{CameraPermission, Scanned, SealError, SystemReader};

    /// What `PhonePlugin.kt` rejects with.
    #[test]
    fn seal_rejections() {
        assert_eq!(SealError::from_rejection(Some("gone")), SealError::Gone);
        assert_eq!(SealError::from_rejection(Some("failed")), SealError::Failed);
        assert_eq!(SealError::from_rejection(None), SealError::Failed);
    }

    /// What `CodeScanner.kt` answers.
    #[test]
    fn scanner_answers() {
        let read: Scanned =
            serde_json::from_str(r#"{"result":"read","text":"https://pair.vesta.invalid/p#AAAA"}"#)
                .unwrap();
        assert_eq!(
            read,
            Scanned::Read {
                text: "https://pair.vesta.invalid/p#AAAA".to_owned()
            }
        );
        // What was read never shows in a log line.
        assert_eq!(format!("{read:?}"), "Read(…)");
        for (json, answer) in [
            (r#"{"result":"cancelled"}"#, Scanned::Cancelled),
            (r#"{"result":"refused"}"#, Scanned::Refused),
            (r#"{"result":"failed"}"#, Scanned::Failed),
        ] {
            assert_eq!(serde_json::from_str::<Scanned>(json).unwrap(), answer);
        }
        assert!(serde_json::from_str::<Scanned>(r#"{"result":"read"}"#).is_err());
    }

    /// Tauri's permission states and `SystemReader.kt`'s.
    #[test]
    fn camera_and_system_reader_states() {
        for (json, state) in [
            (r#""granted""#, CameraPermission::Granted),
            (r#""denied""#, CameraPermission::Denied),
            (r#""prompt""#, CameraPermission::Prompt),
            (
                r#""prompt-with-rationale""#,
                CameraPermission::PromptWithRationale,
            ),
        ] {
            assert_eq!(
                serde_json::from_str::<CameraPermission>(json).unwrap(),
                state
            );
        }
        for (json, state) in [
            (r#""absent""#, SystemReader::Absent),
            (r#""unavailable""#, SystemReader::Unavailable),
            (r#""not_downloaded""#, SystemReader::NotDownloaded),
            (r#""ready""#, SystemReader::Ready),
        ] {
            assert_eq!(serde_json::from_str::<SystemReader>(json).unwrap(), state);
        }
    }
}
