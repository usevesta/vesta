//! The VESTA app (`com.usevesta.app`).
//!
//! - With `--features hub` (wall tablet, desktop panel) it runs the Hub
//!   in-process and shows the wall panel served by it (see [`hub`]). On
//!   Android the Hub outlives the panel's window and keeps running with the
//!   screen off (see `android_home`).
//! - Without it, it is the phone's app (a thin client of the homes this
//!   device was added to): `vesta-link`'s local proxy serves the same UI
//!   and reaches the home over the encrypted link (see [`phone`]).
//!
//! Platform specifics stay behind `cfg` gates and the [`kiosk::KioskHost`]
//! trait (AGENTS.md rule 4).

// The mobile entry point that Tauri generates exports `#[unsafe(no_mangle)]`
// symbols for the Android/iOS launchers.
#![cfg_attr(mobile, allow(unsafe_code))]

#[cfg(all(feature = "hub", target_os = "ios"))]
compile_error!(
    "the `hub` feature is not available on iOS/iPadOS: iPhones and iPads are always clients \
     (AGENTS.md rule 4)"
);

#[cfg(all(feature = "hub", target_os = "android"))]
mod android_home;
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

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        // Android and iOS forward stderr to the system's log (logcat's
        // `RustStdoutStderr`, iOS's unified log), which shows colour codes
        // as text.
        .with_ansi(cfg!(desktop))
        .with_writer(std::io::stderr)
        .init();
    if let Err(error) = try_run() {
        tracing::error!("{error:#}");
        std::process::exit(1);
    }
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
    ]);
    let app = builder
        .setup(|app| setup(app).map_err(Into::into))
        .build(tauri::generate_context!())?;
    app.run(|_app, event| match event {
        // Android destroyed the panel's last window (the task swiped away
        // from Recents): the home keeps running, and the window opens again
        // with the app.
        #[cfg(all(feature = "hub", target_os = "android"))]
        RunEvent::ExitRequested {
            code: None, api, ..
        } if android_home::keep_process(_app) => {
            tracing::info!("the panel's window is gone; the home keeps running");
            api.prevent_exit();
        }
        RunEvent::Exit =>
        {
            #[cfg(feature = "hub")]
            if let Some(hub) = _app.try_state::<hub::InProcessHub>() {
                hub.stop();
            }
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
        #[cfg(target_os = "android")]
        let on_stopped = {
            let handle = handle.clone();
            move || android_home::stopped(&handle)
        };
        #[cfg(not(target_os = "android"))]
        let on_stopped = || {};
        let hub = hub::start(&handle, on_stopped)?;
        let panel = hub.panel()?;
        app.manage(hub);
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
