//! Keys at rest sealed by a key that the OS keystore holds and never lets
//! out (`pairing.md`, "Identities"): on Android, an AES-256-GCM key in the
//! Android Keystore (`KeySeal.kt` in the phone plugin). A sealed key copied
//! to another device, or kept after the keystore's key was lost, opens
//! nothing.
//!
//! One design for both sides of the link:
//! - a phone's key for each home ([`crate::client::SealedFileKeyStore`]);
//! - the wall tablet's own key, the home's identity
//!   ([`crate::store::load_or_create_sealed_identity`]).

/// What a [`KeySealer`] or a key store built on one can fail with.
#[derive(Debug, thiserror::Error)]
pub enum KeyStoreError {
    #[error("could not read or write this phone's key for the home")]
    Io(#[from] std::io::Error),
    /// The stored key is unusable: the app says "Add this phone again".
    #[error("this phone's key for the home is damaged")]
    Damaged,
}

/// Seals and opens 32-byte keys with a key that never leaves the OS
/// keystore (on Android an AES key in the Android Keystore, which is not
/// exported and is not in any backup).
pub trait KeySealer: Send + Sync {
    /// Seals a key for storage. Authenticated encryption: a sealed key that
    /// was changed does not open.
    fn seal(&self, key: &[u8; 32]) -> Result<Vec<u8>, KeyStoreError>;
    /// Opens what [`KeySealer::seal`] made. [`KeyStoreError::Damaged`]
    /// when it never will (the keystore's key is gone or the sealed key was
    /// changed); [`KeyStoreError::Io`] for a failure that may pass.
    fn open(&self, sealed: &[u8]) -> Result<[u8; 32], KeyStoreError>;
}
