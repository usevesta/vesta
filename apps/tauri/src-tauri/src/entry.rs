//! Where Android and iOS enter this library (`libvesta_app_lib`).
//!
//! The only module in the workspace allowed `unsafe` code (`lib.rs`), for
//! one reason: the functions the platforms' launchers look up by name must
//! be exported under that exact name, `#[unsafe(no_mangle)]`, which Rust
//! counts as unsafe code (two of them could claim one name). There is no
//! safe way to give Java a native method. Nothing else here: each function
//! converts its arguments and calls safe code, and the bodies use only the
//! `jni` crate's safe API.
//!
//! - Tauri's entry point (all mobile builds): the panel's activity on
//!   Android, the app's scene on iOS. Tauri's macro generates the exported
//!   symbols; it runs [`crate::run`].
//! - On the wall tablet (`hub`, Android): the home's foreground service
//!   (`NativeHome.kt` in the panel plugin) starts the home without the
//!   panel, waits for it to stop, stops it, and tells it the network
//!   changed ([`crate::android_service`]). Java's names for them are
//!   `com.usevesta.panel.NativeHome.<method>`.

#[tauri::mobile_entry_point]
fn app() {
    crate::run();
}

#[cfg(all(feature = "hub", target_os = "android"))]
mod home {
    use std::path::PathBuf;

    use jni::JNIEnv;
    use jni::objects::{JClass, JString};
    use jni::sys::{JNI_FALSE, jboolean};

    use crate::android_service;

    /// `NativeHome.start(dataDir: String): Boolean`.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_usevesta_panel_NativeHome_start<'local>(
        mut env: JNIEnv<'local>,
        _class: JClass<'local>,
        data_dir: JString<'local>,
    ) -> jboolean {
        let Ok(data_dir) = env.get_string(&data_dir) else {
            return JNI_FALSE;
        };
        let data_dir = PathBuf::from(String::from(data_dir));
        jboolean::from(android_service::start(data_dir))
    }

    /// `NativeHome.waitUntilStopped()`.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_usevesta_panel_NativeHome_waitUntilStopped<'local>(
        _env: JNIEnv<'local>,
        _class: JClass<'local>,
    ) {
        android_service::wait_until_stopped();
    }

    /// `NativeHome.stop()`.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_usevesta_panel_NativeHome_stop<'local>(
        _env: JNIEnv<'local>,
        _class: JClass<'local>,
    ) {
        android_service::stop();
    }

    /// `NativeHome.networkChanged()`.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_usevesta_panel_NativeHome_networkChanged<'local>(
        _env: JNIEnv<'local>,
        _class: JClass<'local>,
    ) {
        android_service::network_changed();
    }
}
