//! The wall tablet's own key, the home's identity, sealed by the Android
//! Keystore (`pairing.md`, "Identities"; `vesta_link::store::
//! load_or_create_sealed_identity`). The sealing itself is `KeySeal.kt`, the
//! one the phone's keys use, with a Keystore key of its own
//! (`sealHubKey`, `openHubKey`): no cryptography here, only the way there.
//!
//! The home starts one of two ways, and each has its own way to Kotlin:
//! - the home's service (`NativeHome.start`, `crate::entry`): Java's call
//!   gives this library a JNI environment on a thread whose class loader
//!   knows the app's classes. [`from_java`] keeps the Java VM and the
//!   class, and the sealer calls the class's static methods from any
//!   thread, through the `jni` crate's safe API;
//! - the panel, when it starts the home before the service (Tauri's
//!   setup): there is no such call, so the sealer goes through the panel
//!   plugin's commands ([`from_panel`]), the way the phone's keys do.
//!
//! On the JNI path the Java arrays that held the key are overwritten once
//! read. On the panel path the key crosses Tauri's plugin bridge as base64
//! text in strings this code does not own (Tauri's and the plugin's), which
//! are not cleared: whoever can read the process's memory has the key in
//! use anyway.
//!
//! Every JNI call that fails leaves the Java exception pending; it is
//! cleared at once, before any other JNI call (CheckJNI, on in debuggable
//! apps, aborts the process otherwise), and again before the thread is
//! detached.
//!
//! Neither ever gives `None`: a sealer that cannot reach the Keystore fails
//! every call, which keeps a plain key that is already there in use and
//! never makes a new one in the clear (`load_or_create_sealed_identity`).

use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jni::JNIEnv;
use jni::JavaVM;
use jni::objects::{GlobalRef, JByteArray, JClass, JValue};
use tauri::plugin::mobile::PluginInvokeError;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_vesta_panel::Panel;
use vesta_link::seal::{KeySealer, KeyStoreError};

/// `KeySeal.kt` in the phone plugin's library, which every build ships.
const KEY_SEAL_CLASS: &str = "org/usevesta/phone/KeySeal";
/// `ByteArray -> ByteArray`.
const BYTES_TO_BYTES: &str = "([B)[B";

/// The sealer for a home the service starts, from Java's own call.
pub fn from_java(env: &mut JNIEnv) -> Arc<dyn KeySealer> {
    let found = (|| {
        let vm = env.get_java_vm()?;
        let class = env.find_class(KEY_SEAL_CLASS)?;
        let class = env.new_global_ref(class)?;
        jni::errors::Result::Ok(JniSealer { vm, class })
    })();
    match found {
        Ok(sealer) => Arc::new(sealer),
        Err(error) => {
            clear_exception(env);
            tracing::error!(%error, "the Keystore cannot be reached: the home's key is not opened");
            Arc::new(Unreachable)
        }
    }
}

/// The sealer for a home the panel starts.
pub fn from_panel<R: Runtime>(app: &AppHandle<R>) -> Arc<dyn KeySealer> {
    if app.try_state::<Panel<R>>().is_none() {
        tracing::error!("the panel plugin is not registered: the home's key is not opened");
        return Arc::new(Unreachable);
    }
    Arc::new(PanelSealer { app: app.clone() })
}

fn other(what: impl std::fmt::Display) -> KeyStoreError {
    KeyStoreError::Io(std::io::Error::other(what.to_string()))
}

/// Java threw (the Keystore refused): forget it before any other JNI call.
fn clear_exception(env: &mut JNIEnv) {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

/// What a sealer is when the Keystore cannot be reached at all.
struct Unreachable;

impl KeySealer for Unreachable {
    fn seal(&self, _key: &[u8; 32]) -> Result<Vec<u8>, KeyStoreError> {
        Err(other("the Keystore cannot be reached"))
    }
    fn open(&self, _sealed: &[u8]) -> Result<[u8; 32], KeyStoreError> {
        Err(other("the Keystore cannot be reached"))
    }
}

/// `KeySeal`'s static methods, called through JNI.
struct JniSealer {
    vm: JavaVM,
    class: GlobalRef,
}

impl JniSealer {
    /// Calls `KeySeal.<method>(input)`, overwriting both arrays once read.
    fn call(&self, method: &str, input: &[u8]) -> Result<Vec<u8>, KeyStoreError> {
        let mut env = self.vm.attach_current_thread().map_err(other)?;
        let outcome = self.call_attached(&mut env, method, input);
        // Nothing may be pending when the thread is detached.
        clear_exception(&mut env);
        outcome
    }

    fn call_attached(
        &self,
        env: &mut JNIEnv,
        method: &str,
        input: &[u8],
    ) -> Result<Vec<u8>, KeyStoreError> {
        let array = env.byte_array_from_slice(input).map_err(|error| {
            clear_exception(env);
            other(error)
        })?;
        let class: &JClass = self.class.as_obj().into();
        let called = env
            .call_static_method(class, method, BYTES_TO_BYTES, &[JValue::Object(&array)])
            .and_then(|value| value.l());
        // Before any other JNI call: `KeySeal` threw (the Keystore refused).
        clear_exception(env);
        let _ = env.set_byte_array_region(&array, 0, &vec![0i8; input.len()]);
        clear_exception(env);
        let answer = JByteArray::from(called.map_err(other)?);
        let bytes = env.convert_byte_array(&answer).map_err(|error| {
            clear_exception(env);
            other(error)
        })?;
        let _ = env.set_byte_array_region(&answer, 0, &vec![0i8; bytes.len()]);
        clear_exception(env);
        Ok(bytes)
    }
}

impl KeySealer for JniSealer {
    fn seal(&self, key: &[u8; 32]) -> Result<Vec<u8>, KeyStoreError> {
        self.call("sealHubKey", key)
    }

    fn open(&self, sealed: &[u8]) -> Result<[u8; 32], KeyStoreError> {
        let mut opened = self.call("openHubKey", sealed)?;
        // Empty: it will never open (`KeySeal.openHubKey`).
        let key: Result<[u8; 32], _> = opened.as_slice().try_into();
        opened.fill(0);
        key.map_err(|_| KeyStoreError::Damaged)
    }
}

/// The panel plugin's `sealHubKey` and `openHubKey` (`PanelPlugin.kt`).
struct PanelSealer<R: Runtime> {
    app: AppHandle<R>,
}

impl<R: Runtime> PanelSealer<R> {
    fn panel(&self) -> Result<tauri::State<'_, Panel<R>>, KeyStoreError> {
        self.app
            .try_state::<Panel<R>>()
            .ok_or_else(|| other("no panel plugin"))
    }
}

fn rejected(error: PluginInvokeError) -> KeyStoreError {
    match error {
        PluginInvokeError::InvokeRejected(response)
            if response.message.as_deref() == Some("gone") =>
        {
            KeyStoreError::Damaged
        }
        error => other(error),
    }
}

impl<R: Runtime> KeySealer for PanelSealer<R> {
    fn seal(&self, key: &[u8; 32]) -> Result<Vec<u8>, KeyStoreError> {
        let encoded = STANDARD.encode(key);
        let sealed = self.panel()?.seal_hub_key(&encoded);
        encoded.into_bytes().fill(0);
        STANDARD
            .decode(sealed.map_err(rejected)?)
            .map_err(|_| other("unexpected answer"))
    }

    fn open(&self, sealed: &[u8]) -> Result<[u8; 32], KeyStoreError> {
        let mut opened = self
            .panel()?
            .open_hub_key(&STANDARD.encode(sealed))
            .map_err(rejected)?
            .into_bytes();
        let decoded = STANDARD.decode(&opened);
        opened.fill(0);
        let mut bytes = decoded.map_err(|_| KeyStoreError::Damaged)?;
        let key: Result<[u8; 32], _> = bytes.as_slice().try_into();
        bytes.fill(0);
        key.map_err(|_| KeyStoreError::Damaged)
    }
}
