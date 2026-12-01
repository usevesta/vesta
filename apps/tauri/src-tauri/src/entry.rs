//! Where Android and iOS enter this library (`libvesta_app_lib`).
//!
//! The only module in the workspace allowed `unsafe` code (`lib.rs`), for
//! two reasons:
//! - the functions the platforms' launchers look up by name must be
//!   exported under that exact name, `#[unsafe(no_mangle)]`, which Rust
//!   counts as unsafe code (two of them could claim one name). There is no
//!   safe way to give Java a native method;
//! - when the service starts the home before any panel, Android's context
//!   is handed to `ndk-context` ([`home::hand_over_context`], one `unsafe`
//!   call), as Tauri's glue does with the panel's first activity: iroh's DNS
//!   reader and `netdev` read it, and without it the link's endpoint for use
//!   away from home has no DNS server (`android-hub.md`). The workspace's
//!   patched `ndk-context` (`vendor/`) keeps the first context set, so
//!   Tauri's later call does nothing, where the original crate's assertion
//!   would end the app.
//!
//! Nothing else here: each function converts its arguments and calls safe
//! code, using the `jni` crate's safe API.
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
    use std::sync::OnceLock;

    use jni::JNIEnv;
    use jni::objects::{GlobalRef, JClass, JObject, JString};
    use jni::sys::{JNI_FALSE, jboolean};

    use crate::android_service;

    /// The application context handed to `ndk-context`: held for the
    /// process's life, so the reference stays valid.
    static CONTEXT: OnceLock<GlobalRef> = OnceLock::new();

    /// `NativeHome.start(dataDir: String, context: Context): Boolean`, with
    /// the application context (never the service itself).
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_usevesta_panel_NativeHome_start<'local>(
        mut env: JNIEnv<'local>,
        _class: JClass<'local>,
        data_dir: JString<'local>,
        context: JObject<'local>,
    ) -> jboolean {
        let Ok(data_dir) = env.get_string(&data_dir) else {
            return JNI_FALSE;
        };
        let data_dir = PathBuf::from(String::from(data_dir));
        // Before the home starts: `netdev` decides once, for the process's
        // life, whether there is a context.
        let handed_over = hand_over_context(&mut env, &context);
        // The Keystore, through this call's class loader, for the home's
        // key at rest (safe code only: `hub::android_seal`).
        let sealer = crate::hub::android_seal::from_java(&mut env);
        jboolean::from(android_service::start(data_dir, handed_over, sealer))
    }

    /// Android's context for the native libraries that read it through
    /// `ndk-context`, before the home starts: the process's Java VM and the
    /// application context, as Tauri's glue sets them with the panel's
    /// first activity. The first one set stays (the patched copy). `false`
    /// if Java gave no context or the VM refused a reference to it.
    pub(super) fn hand_over_context(env: &mut JNIEnv, context: &JObject) -> bool {
        if context.as_raw().is_null() {
            return false;
        }
        let (Ok(vm), Ok(global)) = (env.get_java_vm(), env.new_global_ref(context)) else {
            return false;
        };
        let context = CONTEXT.get_or_init(|| global);
        // SAFETY: `vm` is this process's Java VM, and `context` a global
        // reference to the application context that is never deleted (held
        // in `CONTEXT`): both stay valid on every thread until the process
        // ends, as `ndk-context` requires of what it is given.
        unsafe {
            ndk_context::initialize_android_context(
                vm.get_java_vm_pointer().cast(),
                context.as_obj().as_raw().cast(),
            );
        }
        true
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
