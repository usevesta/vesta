//! The phone on Android: the link from the phone's camera app, the screen
//! that times out as usual, and the window after Android rebuilt it.
//!
//! - When the phone's camera app (or any app) opens
//!   `https://pair.usevesta.com/p#…`, Android starts VESTA with it (or hands
//!   it to the running app). The phone plugin keeps it until Rust takes it,
//!   and Rust joins the home: the link never reaches the page. The page
//!   shows how it went from the phone's state, like a join from the scanner.
//! - The panel plugin keeps the screen on for a wall panel from the moment
//!   a window exists; on a phone it is told not to.
//! - When Android recreates the activity for a configuration change the app
//!   does not handle itself (navigation mode, font or display size), the
//!   WebView reloads its first, spent sign-in link: a fresh one is loaded
//!   into it, as on the tablet.
//! - The app's own scanner for the code on the wall panel, through the
//!   phone plugin ([`code_reader`]; `scan.rs` decides when it reads).

use std::sync::{Arc, Mutex, PoisonError};

use tauri::{AppHandle, Manager, Runtime, async_runtime};
use tauri_plugin_vesta_panel::{NetworkClass, Panel as NativePanel, PanelEvent};
use tauri_plugin_vesta_phone::{
    CameraPermission, Phone as NativePhone, Scanned, SystemReader as NativeSystemReader,
};
use vesta_link::proxy::NetworkKind;

use super::PhoneShell;
use super::scan::{CodeReader, Read, SystemReader};
use super::state::CameraAccess;
use crate::panel::Panel;

/// The debug-only switch that makes the app's own scanner read on any
/// phone: `adb shell setprop debug.vesta.scanner own` (README). Android
/// lets the shell set `debug.*` properties without root, and every app
/// read them; a reboot clears it.
#[cfg(debug_assertions)]
const FORCE_OWN_SCANNER: &str = "debug.vesta.scanner";

pub fn start<R: Runtime>(app: &AppHandle<R>) {
    if let Some(native) = app.try_state::<NativePanel<R>>() {
        if let Err(error) = native.use_on_phone() {
            tracing::warn!(%error, "the screen may stay on while the app is open");
        }
        let handle = app.clone();
        // Whether a change was told already: the answer to the question
        // below may be older, and must not undo it.
        let changed = Arc::new(Mutex::new(false));
        let told = changed.clone();
        let watched = native.watch(move |event| match event {
            PanelEvent::Recreated => sign_in_rebuilt(&handle),
            PanelEvent::Network { network } => {
                let mut told = told.lock().unwrap_or_else(PoisonError::into_inner);
                *told = true;
                tell_network(&handle, network);
            }
            _ => {}
        });
        if let Err(error) = watched {
            tracing::warn!(%error, "a rebuilt window will not sign in again by itself");
        }
        // The network in use now; changes come as events.
        match native.network_kind() {
            Ok(network) => {
                let changed = changed.lock().unwrap_or_else(PoisonError::into_inner);
                if !*changed {
                    tell_network(app, network);
                }
            }
            Err(error) => {
                tracing::warn!(%error, "the kind of network is not known: home network first")
            }
        }
    }
    // The keys for the check before a door that no home keeps any more,
    // before any prompt can be open.
    if let Some(shell) = app.try_state::<PhoneShell>() {
        let homes = shell.phone().proxy().homes().clone();
        let handle = app.clone();
        drop(async_runtime::spawn_blocking(move || {
            super::confirm::sweep(&handle, &homes);
        }));
    }
    let Some(native) = app.try_state::<NativePhone<R>>() else {
        tracing::warn!("the phone plugin is not registered: links from the camera app do nothing");
        return;
    };
    let handle = app.clone();
    if let Err(error) = native.watch_links(move || take_link(&handle)) {
        tracing::warn!(%error, "links opened while the app runs will be missed");
    }
    // The link the app was started with, if any.
    take_link(app);
}

/// Tells the phone's proxy which kind of network the phone is on: on mobile
/// data it reaches its home through the home's relays at once and sends
/// nothing to home-network addresses.
fn tell_network<R: Runtime>(app: &AppHandle<R>, network: NetworkClass) {
    let Some(shell) = app.try_state::<PhoneShell>() else {
        return;
    };
    let kind = match network {
        NetworkClass::Local => NetworkKind::Local,
        NetworkClass::Mobile => NetworkKind::Mobile,
        NetworkClass::Unknown => NetworkKind::Unknown,
    };
    shell.phone().proxy().set_network(kind);
}

/// What the phone calls itself, for the home it joins.
pub fn device_name<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
    let native = app.try_state::<NativePhone<R>>()?;
    match native.device_name() {
        Ok(name) => name,
        Err(error) => {
            tracing::warn!(%error, "no device name");
            None
        }
    }
}

/// Takes the waiting link from the plugin and joins its home. Called on
/// Android's main thread: everything happens elsewhere.
fn take_link<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    async_runtime::spawn(async move {
        let native = app.clone();
        let taken = async_runtime::spawn_blocking(move || {
            native
                .try_state::<NativePhone<R>>()
                .map(|phone| phone.take_link())
        })
        .await;
        let link = match taken {
            Ok(Some(Ok(Some(link)))) => link,
            Ok(Some(Err(error))) => {
                tracing::warn!(%error, "could not take the link Android opened the app with");
                return;
            }
            _ => return,
        };
        let Some(shell) = app.try_state::<PhoneShell>() else {
            return;
        };
        let phone = shell.phone().clone();
        phone.join(link).await;
    });
}

fn sign_in_rebuilt<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    drop(async_runtime::spawn_blocking(move || {
        let Some(shell) = app.try_state::<PhoneShell>() else {
            return;
        };
        let url = match shell.panel() {
            Ok(Panel::Local(url) | Panel::DevServer(url)) => url,
            Ok(Panel::Bundled) => return,
            Err(error) => {
                tracing::warn!("no sign-in for the rebuilt window: {error:#}");
                return;
            }
        };
        let loaded = app
            .try_state::<NativePanel<R>>()
            .map(|native| native.load_panel(url.as_str()));
        match loaded {
            Some(Ok(true)) => tracing::info!("signed the rebuilt window in again"),
            Some(Ok(false)) => tracing::warn!("the rebuilt window has no page to sign in"),
            Some(Err(error)) => tracing::warn!(%error, "could not sign the rebuilt window in"),
            None => {}
        }
    }));
}

/// The app's own scanner through the phone plugin, if it is registered.
pub fn code_reader<R: Runtime>(app: &AppHandle<R>) -> Option<Arc<dyn CodeReader>> {
    app.try_state::<NativePhone<R>>()?;
    Some(Arc::new(PluginReader(app.clone())))
}

struct PluginReader<R: Runtime>(AppHandle<R>);

impl<R: Runtime> PluginReader<R> {
    fn native(&self) -> Option<tauri::State<'_, NativePhone<R>>> {
        self.0.try_state::<NativePhone<R>>()
    }
}

impl<R: Runtime> CodeReader for PluginReader<R> {
    fn camera(&self, ask: bool) -> CameraAccess {
        let Some(native) = self.native() else {
            return CameraAccess::Refused;
        };
        let answer = if ask {
            native.ask_camera()
        } else {
            native.camera()
        };
        match answer {
            Ok(CameraPermission::Granted) => CameraAccess::Granted,
            Ok(CameraPermission::Prompt | CameraPermission::PromptWithRationale) => {
                CameraAccess::Ask
            }
            Ok(CameraPermission::Denied) => CameraAccess::Refused,
            Err(error) => {
                tracing::warn!(%error, "could not tell whether the camera may be used");
                CameraAccess::Refused
            }
        }
    }

    fn open_settings(&self) -> bool {
        let Some(native) = self.native() else {
            return false;
        };
        match native.open_app_settings() {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, "could not open the app's settings");
                false
            }
        }
    }

    #[cfg(debug_assertions)]
    fn forced_own(&self) -> bool {
        let forced = std::process::Command::new("getprop")
            .arg(FORCE_OWN_SCANNER)
            .output()
            .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).trim() == "own");
        if forced {
            tracing::info!("{FORCE_OWN_SCANNER} = own: the app's own scanner reads");
        }
        forced
    }

    #[cfg(not(debug_assertions))]
    fn forced_own(&self) -> bool {
        false
    }

    fn system_reader(&self) -> SystemReader {
        let Some(native) = self.native() else {
            return SystemReader::Unavailable;
        };
        let state = match native.system_reader() {
            Ok(NativeSystemReader::Absent) => SystemReader::Absent,
            Ok(NativeSystemReader::Unavailable) => SystemReader::Unavailable,
            Ok(NativeSystemReader::NotDownloaded) => SystemReader::NotDownloaded,
            Ok(NativeSystemReader::Ready) => SystemReader::Ready,
            Err(error) => {
                tracing::warn!(%error, "could not ask about the system's scanner");
                SystemReader::Unavailable
            }
        };
        tracing::info!(?state, "the system's scanner");
        state
    }

    fn read(&self, ticket: u64) -> Read {
        let Some(native) = self.native() else {
            return Read::Failed;
        };
        match native.scan(ticket) {
            Ok(Scanned::Read { text }) => Read::Text(text),
            Ok(Scanned::Cancelled) => Read::Cancelled,
            Ok(Scanned::Refused) => Read::Refused,
            Ok(Scanned::Failed) => Read::Failed,
            // Not the error itself: an answer that did not parse could
            // quote what was read.
            Err(_) => {
                tracing::warn!("the app's scanner gave an answer it cannot read");
                Read::Failed
            }
        }
    }

    fn cancel(&self, ticket: u64) {
        if let Some(native) = self.native()
            && let Err(error) = native.cancel_scan(ticket)
        {
            tracing::warn!(%error, "could not cancel the scan");
        }
    }
}
