//! Where this phone keeps its homes and its key for each (`pairing.md`,
//! "Identities" and "Data at rest"). One key per home, never sent anywhere,
//! held by the OS keystore where this build can use one:
//!
//! | Platform | Key at rest | Homes (`homes.json`) |
//! |---|---|---|
//! | Android | sealed with an AES-256-GCM key in the Android Keystore (`tauri-plugin-vesta-phone`), the sealed file in the no-backup folder | the no-backup folder |
//! | macOS | the login keychain (a generic password per home); a debug build started with `VESTA_DEV_FILE_KEYS=1` uses `0600` files instead (development only) | the app's data folder |
//! | Windows, Linux | **a `0600` file per home**: DPAPI and Secret Service are not wired yet | the app's data folder |
//! | iOS | the Keychain (a generic password per home, `WhenUnlockedThisDeviceOnly`: never in a backup, never on another device) | the app's data folder |
//!
//! None of them is faked: the file store is the documented fallback for a
//! device without a keystore, and says so in the log.

use std::path::PathBuf;

use anyhow::Context;
use tauri::{AppHandle, Manager, Runtime};
use vesta_link::client::KeyStore;

/// The folder for `homes.json` and the key store for this platform.
pub fn for_platform<R: Runtime>(
    app: &AppHandle<R>,
) -> anyhow::Result<(PathBuf, Box<dyn KeyStore>)> {
    #[cfg(target_os = "android")]
    {
        let native = app
            .try_state::<tauri_plugin_vesta_phone::Phone<R>>()
            .context("the phone plugin is not registered")?;
        let dir = native
            .no_backup_dir()
            .context("no private folder for the homes")?
            .join("phone");
        let sealer = android::Sealer { app: app.clone() };
        let keys = vesta_link::client::SealedFileKeyStore::new(dir.join("keys"), sealer);
        tracing::info!("this phone's keys are sealed by the Android Keystore");
        Ok((dir, Box::new(keys)))
    }
    #[cfg(not(target_os = "android"))]
    {
        let dir = app
            .path()
            .app_data_dir()
            .context("no app data folder")?
            .join("phone");
        #[cfg(target_os = "macos")]
        {
            // Development only: macOS asks for the login password whenever
            // a rebuilt (ad-hoc signed) debug app reads an item an earlier
            // build made. This keeps a debug build's keys in files instead.
            #[cfg(debug_assertions)]
            if std::env::var_os("VESTA_DEV_FILE_KEYS").is_some() {
                tracing::warn!(
                    "VESTA_DEV_FILE_KEYS: this debug build keeps its keys for its homes in files, \
                     not in the keychain"
                );
                let keys = vesta_link::client::FileKeyStore::new(dir.join("keys"));
                return Ok((dir, Box::new(keys)));
            }
            tracing::info!("this computer's keys for its homes are in the login keychain");
            Ok((dir, Box::new(keychain::Keychain::default())))
        }
        #[cfg(target_os = "ios")]
        {
            // The simulator only: a build that is not signed (`tauri ios
            // dev` without a team) has no application identifier, and iOS
            // refuses it the Keychain. A device build is always signed.
            #[cfg(target_abi = "sim")]
            if keychain::refused_for_lack_of_entitlements() {
                tracing::warn!(
                    "the simulator gives this unsigned build no Keychain: its keys for its homes \
                     are files only it can read (a signed build uses the Keychain)"
                );
                let keys = vesta_link::client::FileKeyStore::new(dir.join("keys"));
                return Ok((dir, Box::new(keys)));
            }
            tracing::info!("this phone's keys for its homes are in the Keychain, this device only");
            Ok((dir, Box::new(keychain::Keychain::default())))
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        {
            tracing::warn!(
                "no keystore is wired on this platform yet: this device's keys for its homes are \
                 files only its owner can read"
            );
            let keys = vesta_link::client::FileKeyStore::new(dir.join("keys"));
            Ok((dir, Box::new(keys)))
        }
    }
}

#[cfg(target_os = "android")]
mod android {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use tauri::{AppHandle, Manager, Runtime};
    use tauri_plugin_vesta_phone::{Phone, SealError};
    use vesta_link::client::{KeySealer, KeyStoreError};

    /// Seals with the Android Keystore's key through the phone plugin.
    /// Called off the async threads (the proxy and the commands run store
    /// operations on blocking threads).
    pub struct Sealer<R: Runtime> {
        pub app: AppHandle<R>,
    }

    fn error(error: SealError) -> KeyStoreError {
        match error {
            SealError::Gone => KeyStoreError::Damaged,
            SealError::Failed => {
                KeyStoreError::Io(std::io::Error::other("the Android Keystore refused"))
            }
        }
    }

    impl<R: Runtime> Sealer<R> {
        fn native(&self) -> Result<tauri::State<'_, Phone<R>>, KeyStoreError> {
            self.app
                .try_state::<Phone<R>>()
                .ok_or_else(|| KeyStoreError::Io(std::io::Error::other("no phone plugin")))
        }
    }

    impl<R: Runtime> KeySealer for Sealer<R> {
        fn seal(&self, key: &[u8; 32]) -> Result<Vec<u8>, KeyStoreError> {
            let plain = STANDARD.encode(key);
            let sealed = self.native()?.seal(&plain).map_err(error)?;
            STANDARD
                .decode(sealed)
                .map_err(|_| KeyStoreError::Io(std::io::Error::other("unexpected answer")))
        }

        fn open(&self, sealed: &[u8]) -> Result<[u8; 32], KeyStoreError> {
            let opened = self
                .native()?
                .open(&STANDARD.encode(sealed))
                .map_err(error)?;
            let mut bytes = STANDARD
                .decode(opened)
                .map_err(|_| KeyStoreError::Damaged)?;
            let key: Result<[u8; 32], _> = bytes.as_slice().try_into();
            bytes.fill(0);
            key.map_err(|_| KeyStoreError::Damaged)
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod keychain {
    //! The keychain, as generic passwords (service
    //! `org.usevesta.app.home-key`, account: the home's public key).
    //!
    //! - macOS: the login keychain, the legacy file keychain, which an
    //!   unsigned or ad-hoc signed debug build can use; macOS ties each item
    //!   to the app that made it, so a rebuilt debug app is asked once
    //!   whether it may use its own items. The data-protection keychain
    //!   (`…ThisDeviceOnly`) needs a signed app with a keychain entitlement
    //!   (`pairing.md`, "Identities").
    //! - iOS: the app's own Keychain, each key `WhenUnlockedThisDeviceOnly`:
    //!   readable only while the phone is unlocked, left out of backups and
    //!   never moved to another device (a restored phone is asked to be
    //!   added again, `homes.rs`).

    #[cfg(target_os = "macos")]
    use security_framework::passwords::set_generic_password;
    use security_framework::passwords::{delete_generic_password, get_generic_password};
    #[cfg(target_os = "ios")]
    use security_framework::{
        access_control::{ProtectionMode, SecAccessControl},
        passwords::{PasswordOptions, set_generic_password_options},
    };
    use vesta_link::client::{KeyStore, KeyStoreError};
    use vesta_link::{EndpointId, SecretKey};

    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;
    /// `errSecMissingEntitlement`: an app with neither an application
    /// identifier nor keychain access groups (not signed).
    #[cfg(target_abi = "sim")]
    const MISSING_ENTITLEMENT: i32 = -34018;

    pub struct Keychain {
        service: String,
    }

    impl Default for Keychain {
        fn default() -> Self {
            Self {
                service: "org.usevesta.app.home-key".to_owned(),
            }
        }
    }

    /// Whether iOS refuses this app the Keychain because it is not signed
    /// (an item nobody saves is looked up: "not found" means it may use it).
    #[cfg(target_abi = "sim")]
    pub fn refused_for_lack_of_entitlements() -> bool {
        matches!(
            get_generic_password(&Keychain::default().service, "probe"),
            Err(error) if error.code() == MISSING_ENTITLEMENT
        )
    }

    impl Keychain {
        #[cfg(test)]
        pub fn with_service(service: &str) -> Self {
            Self {
                service: service.to_owned(),
            }
        }
    }

    fn io(error: security_framework::base::Error) -> KeyStoreError {
        // The status code says what failed; never anything secret.
        KeyStoreError::Io(std::io::Error::other(format!(
            "keychain error {}",
            error.code()
        )))
    }

    /// macOS: a login keychain item.
    #[cfg(target_os = "macos")]
    fn save_item(
        service: &str,
        account: &str,
        bytes: &[u8],
    ) -> Result<(), security_framework::base::Error> {
        set_generic_password(service, account, bytes)
    }

    /// iOS: an item this device only, readable while it is unlocked. One
    /// already there is deleted first rather than updated, so the new one
    /// is made with this class whatever the old one had.
    #[cfg(target_os = "ios")]
    fn save_item(
        service: &str,
        account: &str,
        bytes: &[u8],
    ) -> Result<(), security_framework::base::Error> {
        match delete_generic_password(service, account) {
            Ok(()) => {}
            Err(error) if error.code() == NOT_FOUND => {}
            Err(error) => return Err(error),
        }
        let mut options = PasswordOptions::new_generic_password(service, account);
        options.set_access_control(SecAccessControl::create_with_protection(
            Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
            0,
        )?);
        set_generic_password_options(bytes, options)
    }

    impl KeyStore for Keychain {
        fn save(&self, hub: &EndpointId, key: &SecretKey) -> Result<(), KeyStoreError> {
            let mut bytes = key.to_bytes();
            let saved = save_item(&self.service, &hub.to_string(), &bytes);
            bytes.fill(0);
            saved.map_err(io)
        }

        fn load(&self, hub: &EndpointId) -> Result<Option<SecretKey>, KeyStoreError> {
            match get_generic_password(&self.service, &hub.to_string()) {
                Ok(mut bytes) => {
                    let key: Result<[u8; 32], _> = bytes.as_slice().try_into();
                    bytes.fill(0);
                    let key = key.map_err(|_| KeyStoreError::Damaged)?;
                    Ok(Some(SecretKey::from_bytes(&key)))
                }
                Err(error) if error.code() == NOT_FOUND => Ok(None),
                Err(error) => Err(io(error)),
            }
        }

        fn remove(&self, hub: &EndpointId) -> Result<(), KeyStoreError> {
            match delete_generic_password(&self.service, &hub.to_string()) {
                Ok(()) => Ok(()),
                Err(error) if error.code() == NOT_FOUND => Ok(()),
                Err(error) => Err(io(error)),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Uses this Mac's login keychain (an item under a service of its
        /// own, removed at the end), so it does not run by default:
        /// `cargo test -p vesta-app -- --ignored keychain`. A keychain that
        /// is locked asks for the password.
        #[test]
        #[ignore = "touches the login keychain; run by hand on a Mac"]
        fn keychain_keeps_one_key_per_home() {
            let store = Keychain::with_service("org.usevesta.app.test-home-key");
            let home = SecretKey::from_bytes(&[3; 32]).public();
            let other = SecretKey::from_bytes(&[4; 32]).public();
            let key = SecretKey::from_bytes(&[9; 32]);
            store.remove(&home).unwrap();
            assert!(store.load(&home).unwrap().is_none());
            store.save(&home, &key).unwrap();
            // Saving again replaces it.
            store.save(&home, &key).unwrap();
            assert_eq!(store.load(&home).unwrap().unwrap().public(), key.public());
            assert!(store.load(&other).unwrap().is_none());
            store.remove(&home).unwrap();
            store.remove(&home).unwrap();
            assert!(store.load(&home).unwrap().is_none());
        }
    }
}
