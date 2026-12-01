//! The VESTA app (`org.usevesta.app`).
//!
//! - With `--features hub` (wall tablet, desktop panel) it runs the Hub
//!   in-process and shows the wall panel served by it (see [`hub`]). On
//!   Android the Hub outlives the panel's window and keeps running with the
//!   screen off (see `android_home`), and its foreground service starts it
//!   without the panel too (see `android_service`).
//! - Without it, it is the phone's app (a thin client of the homes this
//!   device was added to): `vesta-link`'s local proxy serves the same UI
//!   and reaches the home over the encrypted link (see [`phone`]).
//!
//! Platform specifics stay behind `cfg` gates and the [`kiosk::KioskHost`]
//! trait (AGENTS.md rule 4).

#[cfg(all(feature = "hub", target_os = "ios"))]
compile_error!(
    "the `hub` feature is not available on iOS/iPadOS: iPhones and iPads are always clients \
     (AGENTS.md rule 4)"
);

#[cfg(all(feature = "hub", target_os = "android"))]
mod android_home;
#[cfg(all(feature = "hub", target_os = "android"))]
mod android_service;
// Where Android and iOS enter this library: the symbols their launchers look
// up are `#[unsafe(no_mangle)]`, and the home's service hands Android's
// context to `ndk-context` there, so this one module is allowed `unsafe` code
// (the only one in the workspace), and nothing in it but argument conversion
// and that hand-over.
#[cfg(mobile)]
#[allow(unsafe_code)]
mod entry;
#[cfg(feature = "hub")]
mod hub;
mod kiosk;
mod panel;

/// Whether this run writes the measurement log of the owner's real test of
/// away from home (`vesta_link::measure`): a debug build with
/// `VESTA_MEASURE=1` when it runs, or, on Android and iOS (an app on a
/// device has no environment of its own), when it was built. Never a
/// release build.
pub(crate) fn measure_for_this_build() -> bool {
    use vesta_link::measure::{MEASURE_ENV, wanted};
    let requested = std::env::var(MEASURE_ENV).ok();
    #[cfg(mobile)]
    let requested = requested.or_else(|| option_env!("VESTA_MEASURE").map(str::to_owned));
    let on = wanted(cfg!(debug_assertions), requested.as_deref());
    if on {
        tracing::info!("the measurement log is on (VESTA_MEASURE): a line every 10 s");
    }
    on
}
#[cfg(not(feature = "hub"))]
mod phone;

use tauri::{App, Manager, RunEvent};
use tracing_subscriber::EnvFilter;

/// The app: the desktop binary's `main`, and on Android and iOS what Tauri
/// runs when the first activity (or the scene) starts (`entry`).
pub fn run() {
    init_logging();
    if let Err(error) = try_run() {
        tracing::error!("{error:#}");
        std::process::exit(1);
    }
}

/// The log, to stderr, once per process: on the wall tablet the home's
/// service may have started the home before the panel (`android_service`).
/// On Android stderr goes to logcat (`RustStdoutStderr`): Tauri sends it
/// there when the first activity starts, and the panel plugin's service
/// before that (`NativeLog.kt`).
fn init_logging() {
    // Already set by whoever came first: theirs stays.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        // Android and iOS forward stderr to the system's log (logcat's
        // `RustStdoutStderr`, iOS's unified log), which shows colour codes
        // as text.
        .with_ansi(cfg!(desktop))
        .with_writer(std::io::stderr)
        .try_init();
}

/// What Tauri generated for this app at build time: its configuration,
/// the bundled UI (`web/dist`) and the permissions. Expanded once, here:
/// each expansion embeds the UI again. The app is built from it, and the
/// in-process Hub serves its UI from it ([`hub`]), also when the home's
/// service started the Hub before the app.
pub(crate) fn context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

fn try_run() -> anyhow::Result<()> {
    let builder = tauri::Builder::default();
    // Native side of the panel window (see `kiosk/android.rs`, `kiosk/ios.rs`).
    #[cfg(mobile)]
    let builder = builder.plugin(tauri_plugin_vesta_panel::init());
    // The phone's: the scanner for the code on the wall panel, and on
    // Android the link from the camera app and the Keystore (`phone`).
    #[cfg(all(mobile, not(feature = "hub")))]
    let builder = builder.plugin(tauri_plugin_barcode_scanner::init());
    #[cfg(all(target_os = "android", not(feature = "hub")))]
    let builder = builder.plugin(tauri_plugin_vesta_phone::init());
    #[cfg(feature = "hub")]
    let builder = builder.invoke_handler(tauri::generate_handler![
        kiosk::kiosk_capabilities,
        kiosk::kiosk_set_keep_awake,
        kiosk::kiosk_set_brightness,
        kiosk::kiosk_restore_brightness,
        kiosk::kiosk_enter,
        kiosk::kiosk_exit,
        kiosk::kiosk_keep_running,
        kiosk::kiosk_allow_notice,
        kiosk::kiosk_allow_battery,
        kiosk::kiosk_set_open_on_start,
    ]);
    // The phone's app has the kiosk commands too (an iPad may be a wall
    // panel some day), but its page is granted the phone commands only
    // (`phone::permissions`).
    #[cfg(not(feature = "hub"))]
    let builder = builder.invoke_handler(tauri::generate_handler![
        kiosk::kiosk_capabilities,
        kiosk::kiosk_set_keep_awake,
        kiosk::kiosk_set_brightness,
        kiosk::kiosk_restore_brightness,
        kiosk::kiosk_enter,
        kiosk::kiosk_exit,
        kiosk::kiosk_keep_running,
        kiosk::kiosk_allow_notice,
        kiosk::kiosk_allow_battery,
        kiosk::kiosk_set_open_on_start,
        phone::phone_state,
        phone::phone_join,
        phone::phone_show,
        phone::phone_remove,
        phone::phone_dismiss,
        phone::phone_camera,
        phone::phone_camera_settings,
        phone::phone_scan,
        phone::phone_scan_cancel,
        phone::phone_confirm_command,
        phone::phone_tie_status,
        phone::phone_tie,
        phone::phone_vibrate,
        phone::phone_invitation_paste,
        phone::phone_invitation_open,
        phone::phone_invitation_join,
        phone::phone_invitation_dismiss,
        phone::radio::phone_radio_lend,
        phone::radio::phone_radio_stop,
    ]);
    let app = builder
        .setup(|app| setup(app).map_err(Into::into))
        .build(context())?;
    app.run(|_app, event| match event {
        // Android destroyed the panel's last window (the task swiped away
        // from Recents): the home keeps running, and the window opens again
        // with the app.
        #[cfg(all(feature = "hub", target_os = "android"))]
        RunEvent::ExitRequested {
            code: None, api, ..
        } if android_home::keep_process() => {
            tracing::info!("the panel's window is gone; the home keeps running");
            api.prevent_exit();
        }
        RunEvent::Exit => {
            #[cfg(feature = "hub")]
            hub::stop();
        }
        _ => {}
    });
    Ok(())
}

fn setup(app: &mut App) -> anyhow::Result<()> {
    let handle = app.handle().clone();
    app.manage(kiosk::Kiosk::for_platform(&handle));
    // The phone's app: its own shell (`phone`), none of the panel's below.
    #[cfg(not(feature = "hub"))]
    #[allow(clippy::needless_return)]
    return phone::start(&handle);

    #[cfg(feature = "hub")]
    let panel = {
        // Started now, or already running: on the wall tablet the home's
        // service may have started it before anyone opened the panel.
        let panel = hub::for_panel(&handle)?.panel()?;
        #[cfg(all(desktop, unix))]
        hub::exit_on_signals(&handle);
        panel
    };
    #[cfg(feature = "hub")]
    panel::open(&handle, panel)?;
    #[cfg(all(feature = "hub", target_os = "android"))]
    android_home::start(&handle);
    #[cfg(feature = "hub")]
    Ok(())
}
