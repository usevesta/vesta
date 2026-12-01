//! The native side of the VESTA app's panel window (AGENTS.md: native code
//! lives in Tauri plugins, not in hand-edited generated projects).
//!
//! **Android** (`android/`, an Android library merged into the app):
//! - A network security config that allows plain HTTP to `127.0.0.1` and
//!   `localhost` only, in every build type. The panel loads from the local
//!   endpoint over loopback (`docs/architecture/local-session.md`); every
//!   other host needs TLS. It replaces the generated project's
//!   `usesCleartextTraffic` switch, which Android ignores once a network
//!   security config is present.
//! - [`Panel`]: keeps the screen on while the panel is in the foreground
//!   (`FLAG_KEEP_SCREEN_ON` on the activity's window), except in the app
//!   built for a phone ([`Panel::use_on_phone`]).
//! - The home's foreground service (`HomeService.kt`): started when the
//!   in-process hub starts and stopped when it stops, it keeps the process
//!   running with the screen off and shows the quiet notice "Your home is
//!   running on this screen". It holds a partial wake lock and Wi-Fi's
//!   multicast lock while it runs.
//! - What the panel's settings offer: the notice's permission, Android's
//!   battery exemption, and "Open VESTA when this tablet starts" (VESTA as
//!   the tablet's Home screen, `HomeScreen.kt`).
//! - The phone's vibration as the doorbell's notice shows with VESTA on
//!   screen ([`Panel::vibrate`], `Vibration.kt`): marked as a
//!   notification's, so the phone's settings for those apply.
//! - Events for the shell ([`PanelEvent`]): an activity came to the
//!   foreground (the shell reopens the panel window if Android destroyed
//!   it), or Android stopped the home's service.
//!
//! **iOS and iPadOS** (`ios/`, a Swift package linked into the app; see
//! `src/ios.rs`):
//! - [`Panel`]: keeps the screen on while the app is in the foreground
//!   (the idle timer).
//! - Nothing for the safe area: WKWebView reports it to the page by
//!   itself (`ios/Sources/PanelPlugin.swift`).
//! - The kind of network the phone is on ([`Panel::watch_network`], then
//!   [`PanelEvent::NetworkPath`]): the system's path monitor, with one each
//!   for Wi-Fi and Ethernet, whose facts [`NetworkPath::class`] turns into
//!   Android's kinds.
//! - The phone's face or fingerprint check before a sensitive command
//!   (`Panel::confirm_biometry`), with the biometry state read from that
//!   same check, and that state without a prompt (`Panel::biometry_state`):
//!   the app ties the check to what was set up when the phone joined each
//!   home. Tauri's biometric plugin cannot read that state.
//! - The phone's vibration as the doorbell's notice shows with VESTA on
//!   screen ([`Panel::vibrate`]).
//!
//! The page never calls this plugin: it declares no commands, so no
//! capability can grant them. The app's kiosk commands, its phone commands
//! and its hub call it from Rust. Other platforms get an empty plugin.

use tauri::Runtime;
use tauri::plugin::{Builder, TauriPlugin};

/// The plugin name (`tauri-plugin-<name>`).
const NAME: &str = "vesta-panel";

/// Registers the plugin; on Android and iOS it manages a [`Panel`].
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new(NAME)
        .setup(|_app, _api| {
            #[cfg(target_os = "android")]
            {
                use tauri::Manager;
                let handle = _api.register_android_plugin(android::PACKAGE, android::CLASS)?;
                _app.manage(Panel(handle));
            }
            #[cfg(target_os = "ios")]
            {
                use tauri::Manager;
                _app.manage(ios::register(&_api)?);
            }
            Ok(())
        })
        .build()
}

/// What the native side tells the shell (`PanelPlugin.kt`, `PANEL_EVENT`;
/// on iOS `PanelPlugin.swift`, only [`PanelEvent::NetworkPath`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PanelEvent {
    /// An activity of the app came to the foreground. If Android destroyed
    /// the panel's window earlier (the task swiped away from Recents) while
    /// the home kept running, this is the moment to open it again.
    Shown,
    /// The activity that showed the panel was closed because another one
    /// took its place (VESTA opened as the tablet's Home screen while it was
    /// open as an app, or the other way round): open the panel window again
    /// once the old one is gone.
    Moved,
    /// Android recreated the activity for a configuration change the app
    /// does not handle itself (the navigation mode, font or display size,
    /// the system's colours). The window stays, but its WebView reloads the
    /// page it first opened, the panel's one-time sign-in link, which is
    /// spent by then: sign it in again.
    Recreated,
    /// Android stopped the home's foreground service while the hub ran.
    HomeStopped,
    /// The network the device uses changed (another network, or another
    /// kind): `NetworkWatch.kt`.
    Network { network: NetworkClass },
    /// iOS: the path the system uses changed (`NWPathMonitor`, in
    /// `PanelPlugin.swift`): its facts, which [`NetworkPath::class`] turns
    /// into the kind of network.
    NetworkPath { path: NetworkPath },
}

/// What iOS's path monitor (`NWPathMonitor`) says of the path in use: facts
/// only, never an address. A fact the Swift side does not send reads as
/// `false`, which leans to [`NetworkClass::Unknown`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkPath {
    /// `status == .satisfied`: the path can carry connections.
    pub satisfied: bool,
    /// `usesInterfaceType(.wifi)`, `.wiredEthernet`, `.cellular`, `.other`
    /// (a VPN's tunnel, among others).
    pub uses_wifi: bool,
    pub uses_wired: bool,
    pub uses_cellular: bool,
    pub uses_other: bool,
    /// An interface of that type among `availableInterfaces`, in use or
    /// not, or a network of that type joined (the monitor kept to that type
    /// says it is usable): a Wi-Fi without internet counts.
    pub has_wifi: bool,
    pub has_wired: bool,
    pub has_cellular: bool,
    /// `isExpensive`: mobile data, or a personal hotspot joined over Wi-Fi.
    pub expensive: bool,
}

impl NetworkPath {
    /// The kind of network, with Android's rules (`NetworkWatch.kt`):
    /// - **local** when the path uses Wi-Fi or Ethernet: there may be a home
    ///   network, a personal hotspot joined over Wi-Fi included (a home
    ///   whose network is a hotspot has its home network there);
    /// - **mobile** only when it uses mobile data and no Wi-Fi or Ethernet
    ///   interface is there at all: a Wi-Fi without internet, with iOS
    ///   carrying the traffic over mobile data, still has the home network
    ///   to try;
    /// - **unknown** otherwise: no path, one that needs a connection first,
    ///   or one through another interface only (a VPN whose tunnel iOS does
    ///   not report over Wi-Fi or mobile data). Unknown is treated as local:
    ///   the home network is tried first, as before, slower away from home
    ///   but never wrong.
    pub fn class(&self) -> NetworkClass {
        if !self.satisfied {
            return NetworkClass::Unknown;
        }
        if self.uses_wifi || self.uses_wired {
            return NetworkClass::Local;
        }
        let local_there = self.has_wifi || self.has_wired;
        if self.uses_cellular && !local_there {
            return NetworkClass::Mobile;
        }
        NetworkClass::Unknown
    }
}

/// The kind of network the device uses for the internet, as Android says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkClass {
    /// Wi-Fi or Ethernet: there may be a home network.
    Local,
    /// Mobile data, with no Wi-Fi or Ethernet network connected at all (a
    /// home Wi-Fi without internet leaves mobile data in use: `Unknown`).
    Mobile,
    /// Anything else, or none.
    #[serde(other)]
    Unknown,
}

/// What LocalAuthentication reports about the faces and fingers set up on
/// an iPhone or iPad (base64 of opaque bytes): it changes when one is added
/// or removed. Both forms when the system has both.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BiometryState {
    /// `domainState.biometry.stateHash` (iOS 18 and later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_hash: Option<String>,
    /// `evaluatedPolicyDomainState` (older, still answered).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_state: Option<String>,
}

/// Why the check did not confirm: the name `PanelPlugin.swift` rejected
/// with (`userCancel`, `biometryNotEnrolled`, …), `None` when the plugin
/// could not be asked at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotConfirmed(pub Option<String>);

#[cfg(target_os = "android")]
pub use android::Panel;
#[cfg(target_os = "ios")]
pub use ios::Panel;

#[cfg(target_os = "ios")]
mod ios;

#[cfg(target_os = "android")]
mod android {
    use serde::Serialize;
    use serde::de::DeserializeOwned;
    use tauri::Runtime;
    use tauri::ipc::{Channel, InvokeResponseBody};
    use tauri::plugin::PluginHandle;
    use tauri::plugin::mobile::PluginInvokeError;

    use super::{NetworkClass, PanelEvent};

    /// `android/src/main/java/PanelPlugin.kt`.
    pub(super) const PACKAGE: &str = "com.usevesta.panel";
    pub(super) const CLASS: &str = "PanelPlugin";
    /// `PanelPlugin.PANEL_EVENT`.
    const PANEL_EVENT: &str = "panel";

    /// The panel's native side on Android, managed as app state by
    /// [`super::init`].
    pub struct Panel<R: Runtime>(pub(super) PluginHandle<R>);

    #[derive(Serialize)]
    struct On {
        on: bool,
    }

    /// Tauri's built-in `registerListener` command on every Android plugin.
    #[derive(Serialize)]
    struct RegisterListener {
        event: &'static str,
        handler: Channel,
    }

    impl<R: Runtime> Panel<R> {
        /// Keeps the screen on while the panel is in the foreground, or
        /// lets it time out again. Android drops the flag's effect by itself
        /// when the app goes to the background.
        pub fn set_keep_on(&self, on: bool) -> Result<(), PluginInvokeError> {
            self.0.run_mobile_plugin("setKeepScreenOn", On { on })
        }

        /// The app runs on a phone, not as a wall panel: the screen times
        /// out as usual (the plugin keeps it on for a panel otherwise).
        pub fn use_on_phone(&self) -> Result<(), PluginInvokeError> {
            self.0.run_mobile_plugin("useOnPhone", ())
        }

        /// Two short vibrations, as the doorbell's notice shows on a phone
        /// with VESTA on screen; the phone's settings for a notification's
        /// vibration apply (`Vibration.kt`).
        pub fn vibrate(&self) -> Result<(), PluginInvokeError> {
            self.0.run_mobile_plugin("vibrate", ())
        }

        /// The hub has started: start the foreground service that keeps it
        /// running and shows its notice (it finds the hub running, and
        /// stops when the hub stops). Must be called while the panel is in
        /// the foreground (Android 12+ refuses it from the background).
        pub fn start_home(&self) -> Result<(), PluginInvokeError> {
            self.0.run_mobile_plugin("startHome", ())
        }

        /// Calls `on_event` (on Android's main thread: keep it short) for
        /// every [`PanelEvent`] from now on.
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

        /// The kind of network the device uses now (later changes arrive
        /// as [`PanelEvent::Network`]).
        pub fn network_kind(&self) -> Result<NetworkClass, PluginInvokeError> {
            #[derive(serde::Deserialize)]
            struct Answer {
                network: NetworkClass,
            }
            self.0
                .run_mobile_plugin::<Answer>("networkKind", ())
                .map(|answer| answer.network)
        }

        /// Loads `url` in the WebView of the activity on screen (a fresh
        /// sign-in link after Android rebuilt it, [`PanelEvent::Recreated`]).
        /// `false` when there is no WebView there.
        pub fn load_panel(&self, url: &str) -> Result<bool, PluginInvokeError> {
            #[derive(Serialize)]
            struct Load<'a> {
                url: &'a str,
            }
            #[derive(serde::Deserialize)]
            struct Loaded {
                loaded: bool,
            }
            self.0
                .run_mobile_plugin::<Loaded>("loadPanel", Load { url })
                .map(|answer| answer.loaded)
        }

        /// What Android lets the home do with the screen off (the app's
        /// `KeepRunning`, see `KeepRunning.kt`).
        pub fn keep_running<T: DeserializeOwned>(&self) -> Result<T, PluginInvokeError> {
            self.0.run_mobile_plugin("keepRunning", ())
        }

        /// Asks for the notice's permission (Android 13+), or opens the
        /// app's notification settings after a "no". Answers once the
        /// person is back.
        pub fn allow_notice<T: DeserializeOwned>(&self) -> Result<T, PluginInvokeError> {
            self.0.run_mobile_plugin("allowNotice", ())
        }

        /// Shows Android's battery exemption dialog, or its battery list
        /// after a "no". Answers once the person is back.
        pub fn allow_battery<T: DeserializeOwned>(&self) -> Result<T, PluginInvokeError> {
            self.0.run_mobile_plugin("allowBattery", ())
        }

        /// Makes VESTA the tablet's Home screen through Android's own
        /// dialog, or gives the tablet its own Home screen back.
        pub fn set_open_on_start<T: DeserializeOwned>(
            &self,
            on: bool,
        ) -> Result<T, PluginInvokeError> {
            self.0.run_mobile_plugin("setOpenOnStart", On { on })
        }

        /// Seals the home's own key with its Android Keystore key
        /// (`KeySeal.kt`, in the phone plugin's library): base64 in and
        /// out. For the home the panel starts; the home's service seals
        /// through JNI. Call it off Android's main thread.
        pub fn seal_hub_key(&self, key: &str) -> Result<String, PluginInvokeError> {
            self.0
                .run_mobile_plugin::<HubKey>("sealHubKey", HubKeyArg { key })
                .map(|answer| answer.key)
        }

        /// Opens what [`Panel::seal_hub_key`] sealed. Rejected with `gone`
        /// when it never will (its Keystore key is gone, or it was
        /// changed), `failed` otherwise.
        pub fn open_hub_key(&self, sealed: &str) -> Result<String, PluginInvokeError> {
            self.0
                .run_mobile_plugin::<HubKey>("openHubKey", HubKeyArg { key: sealed })
                .map(|answer| answer.key)
        }
    }

    #[derive(Serialize)]
    struct HubKeyArg<'a> {
        key: &'a str,
    }

    #[derive(serde::Deserialize)]
    struct HubKey {
        key: String,
    }
}

#[cfg(test)]
mod tests {
    use super::{NetworkClass, NetworkPath, PanelEvent};

    /// iOS's path facts, as `PanelPlugin.swift` would send them.
    fn path(facts: &[&str]) -> NetworkPath {
        let mut path = NetworkPath {
            satisfied: true,
            ..NetworkPath::default()
        };
        for fact in facts {
            match *fact {
                "unsatisfied" => path.satisfied = false,
                "uses_wifi" => {
                    path.uses_wifi = true;
                    path.has_wifi = true;
                }
                "uses_wired" => {
                    path.uses_wired = true;
                    path.has_wired = true;
                }
                "uses_cellular" => {
                    path.uses_cellular = true;
                    path.has_cellular = true;
                }
                "uses_other" => path.uses_other = true,
                "has_wifi" => path.has_wifi = true,
                "has_wired" => path.has_wired = true,
                "has_cellular" => path.has_cellular = true,
                "expensive" => path.expensive = true,
                other => panic!("no such fact: {other}"),
            }
        }
        path
    }

    /// The same three kinds as Android's, from iOS's path monitor: mobile
    /// data only with no Wi-Fi or Ethernet there at all, and "unknown"
    /// (the home network first) whenever it cannot tell.
    #[test]
    fn ios_paths_become_the_kind_of_network() {
        use NetworkClass::{Local, Mobile, Unknown};
        let cases: [(&[&str], NetworkClass, &str); 14] = [
            (
                &["uses_cellular", "has_wired"],
                Unknown,
                "mobile data, an Ethernet network there",
            ),
            (&["uses_wifi"], Local, "Wi-Fi"),
            (&["uses_wired"], Local, "Ethernet (an iPad on a dock)"),
            (&["uses_cellular", "expensive"], Mobile, "mobile data"),
            (
                &["uses_cellular", "has_wifi", "expensive"],
                Unknown,
                "a Wi-Fi with no internet, iOS on mobile data meanwhile",
            ),
            (
                &["uses_wifi", "expensive"],
                Local,
                "a personal hotspot joined over Wi-Fi",
            ),
            (
                &["uses_other", "uses_wifi"],
                Local,
                "a VPN that iOS reports over Wi-Fi",
            ),
            (&["uses_other", "has_wifi"], Unknown, "a VPN, Wi-Fi there"),
            (
                &["uses_other", "uses_cellular", "expensive"],
                Mobile,
                "a VPN that iOS reports over mobile data",
            ),
            (
                &["uses_other", "has_cellular"],
                Unknown,
                "a VPN, mobile data there",
            ),
            (
                &["uses_other"],
                Unknown,
                "only an interface it does not know",
            ),
            (&["unsatisfied", "uses_wifi"], Unknown, "no usable path"),
            (&["unsatisfied", "uses_cellular"], Unknown, "no usable path"),
            (&[], Unknown, "nothing said"),
        ];
        for (facts, kind, what) in cases {
            assert_eq!(path(facts).class(), kind, "{what}");
        }
    }

    /// The JSON `PanelPlugin.swift` sends; a fact it leaves out is false.
    #[test]
    fn ios_path_events() {
        let event = |json: &str| serde_json::from_str::<PanelEvent>(json).ok();
        let Some(PanelEvent::NetworkPath { path }) = event(
            r#"{"kind":"network_path","path":{"satisfied":true,"usesWifi":true,"hasWifi":true,"hasCellular":true}}"#,
        ) else {
            panic!("a path event");
        };
        assert_eq!(path.class(), NetworkClass::Local);
        assert!(path.has_cellular && !path.uses_cellular && !path.expensive);
        let Some(PanelEvent::NetworkPath { path }) = event(r#"{"kind":"network_path","path":{}}"#)
        else {
            panic!("an empty path event");
        };
        assert_eq!(path.class(), NetworkClass::Unknown);
    }

    /// The JSON `PanelPlugin.kt` sends.
    #[test]
    fn panel_events() {
        let event = |json: &str| serde_json::from_str::<PanelEvent>(json).ok();
        assert_eq!(event(r#"{"kind":"shown"}"#), Some(PanelEvent::Shown));
        assert_eq!(event(r#"{"kind":"moved"}"#), Some(PanelEvent::Moved));
        assert_eq!(
            event(r#"{"kind":"recreated"}"#),
            Some(PanelEvent::Recreated)
        );
        assert_eq!(
            event(r#"{"kind":"home_stopped"}"#),
            Some(PanelEvent::HomeStopped)
        );
        assert_eq!(event(r#"{"kind":"other"}"#), None);
    }
}
