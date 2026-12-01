//! Declares the app's own commands so Tauri generates an `allow-<command>`
//! permission for each and checks every call against the capabilities the
//! shell grants (see `src/panel.rs`). Keep in sync with `kiosk::COMMANDS`
//! and `phone::COMMANDS` (tests check it).

fn main() {
    let manifest = tauri_build::AppManifest::new().commands(&[
        "kiosk_capabilities",
        "kiosk_set_keep_awake",
        "kiosk_set_brightness",
        "kiosk_restore_brightness",
        "kiosk_enter",
        "kiosk_exit",
        "kiosk_keep_running",
        "kiosk_allow_notice",
        "kiosk_allow_battery",
        "kiosk_set_open_on_start",
        // The phone's app (built without `hub`): keep in sync with
        // `phone::COMMANDS` (a test checks it).
        "phone_state",
        "phone_join",
        "phone_show",
        "phone_remove",
        "phone_dismiss",
        "phone_confirm_command",
        "phone_tie_status",
        "phone_tie",
        "phone_camera",
        "phone_camera_settings",
        "phone_scan",
        "phone_scan_cancel",
        "phone_vibrate",
        "phone_invitation_paste",
        "phone_invitation_open",
        "phone_invitation_join",
        "phone_invitation_dismiss",
        "phone_radio_lend",
        "phone_radio_stop",
    ]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .unwrap_or_else(|error| panic!("tauri-build failed: {error:#}"));
}
