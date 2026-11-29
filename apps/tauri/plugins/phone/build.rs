//! No commands, so no permissions: the page can never call this plugin.
//! The app calls it from Rust (its phone commands and its key store).

fn main() {
    tauri_plugin::Builder::new(&[])
        .android_path("android")
        .build();
}
