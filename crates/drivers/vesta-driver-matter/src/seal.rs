//! Where the fabric's secret keys rest: sealed by the OS keystore where the
//! Hub has one (the Android wall tablet), `0600` files elsewhere (the
//! headless Hub on Linux, macOS in development), as the home's own key
//! (`pairing.md`, "The hub's secrets on Android").
//!
//! The driver does not depend on the link crate: the composition root hands
//! it a [`SecretSealer`] (on Android, an adapter over the same Keystore
//! sealing as the home's key).

/// Why a secret could not be sealed or opened.
#[derive(Debug, thiserror::Error)]
pub enum SealError {
    /// It will never open: the keystore's key is gone, or it was changed.
    /// Nothing is made in its place: a new fabric would be a new set of
    /// devices to add again, which only the household decides.
    #[error("a key of the home's fabric cannot be opened: the key that sealed it is gone")]
    Gone,
    /// A failure that may pass (the keystore did not answer, a file could not
    /// be read or written).
    #[error("a key of the home's fabric could not be read or written: {0}")]
    Failed(String),
}

/// Seals and opens 32-byte secrets.
pub trait SecretSealer: Send + Sync {
    /// How the files are named: `sealed` when a keystore seals them, `key`
    /// when they are kept as they are.
    fn extension(&self) -> &'static str;
    fn seal(&self, secret: &[u8; 32]) -> Result<Vec<u8>, SealError>;
    fn open(&self, sealed: &[u8]) -> Result<[u8; 32], SealError>;
}

/// No keystore: the secret is kept as it is, in a `0600` file. What protects
/// it is the operating system's file permissions (and the disk's
/// encryption, if the machine has it), as for the home's own key on Linux
/// and macOS. Not on Android, where the Keystore seals it.
#[cfg(not(target_os = "android"))]
#[derive(Debug, Default, Clone, Copy)]
pub struct Unsealed;

#[cfg(not(target_os = "android"))]
impl SecretSealer for Unsealed {
    fn extension(&self) -> &'static str {
        "key"
    }

    fn seal(&self, secret: &[u8; 32]) -> Result<Vec<u8>, SealError> {
        Ok(secret.to_vec())
    }

    fn open(&self, sealed: &[u8]) -> Result<[u8; 32], SealError> {
        sealed.try_into().map_err(|_| SealError::Gone)
    }
}
