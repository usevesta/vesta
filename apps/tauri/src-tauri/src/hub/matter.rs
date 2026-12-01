//! The home's Matter controller in the app (`matter.md`, step 3): started
//! with the home, from the home's folder, its fabric's keys sealed the way
//! the home's own key is. Only in builds with the `matter` feature: the
//! screens for adding a device wait for the interface's redesign
//! (`matter.md`, "The screens still to build").
//!
//! - On the wall tablet the fabric's keys are sealed by the same Keystore
//!   sealing as the home's identity (`android_seal`, `KeySeal.kt`), through
//!   [`Keystore`]. Without a sealer there the controller does not start:
//!   the fabric's keys are never kept in the clear on Android.
//! - On a desktop they are `0600` files, as the home's own key is.
//!
//! If the controller cannot start, the home runs without Matter devices,
//! and the log says why (AGENTS.md rule 7).

use std::path::Path;
use std::sync::Arc;

use vesta_drivers::matter::{ControllerOptions, MatterController, SealError, SecretSealer};
use vesta_link::seal::{KeySealer, KeyStoreError};

/// The fabric's keys sealed by the OS keystore, through the sealer of the
/// home's own key.
struct Keystore(Arc<dyn KeySealer>);

impl SecretSealer for Keystore {
    fn extension(&self) -> &'static str {
        "sealed"
    }

    fn seal(&self, secret: &[u8; 32]) -> Result<Vec<u8>, SealError> {
        self.0
            .seal(secret)
            .map_err(|error| SealError::Failed(error.to_string()))
    }

    fn open(&self, sealed: &[u8]) -> Result<[u8; 32], SealError> {
        self.0.open(sealed).map_err(|error| match error {
            // It will never open: never replaced by a new fabric.
            KeyStoreError::Damaged => SealError::Gone,
            KeyStoreError::Io(error) => SealError::Failed(error.to_string()),
        })
    }
}

/// Starts the home's controller, or says in the log why not.
pub(crate) async fn start(
    home: &Path,
    sealer: Option<Arc<dyn KeySealer>>,
) -> Option<Arc<MatterController>> {
    let sealer: Arc<dyn SecretSealer> = match sealer {
        Some(sealer) => Arc::new(Keystore(sealer)),
        #[cfg(not(target_os = "android"))]
        None => Arc::new(vesta_drivers::matter::Unsealed),
        #[cfg(target_os = "android")]
        None => {
            tracing::error!("Matter devices are off: there is no keystore to seal their keys");
            return None;
        }
    };
    let home = home.to_owned();
    let started = tokio::task::spawn_blocking(move || {
        MatterController::start(&home, sealer, ControllerOptions::home_network())
    })
    .await;
    match started {
        Ok(Ok(controller)) => {
            tracing::info!("Matter devices can be added to this home");
            Some(controller)
        }
        Ok(Err(error)) => {
            tracing::error!(%error, "Matter devices are off in this home until this is fixed");
            None
        }
        Err(error) => {
            tracing::error!(%error, "Matter devices are off in this home until this is fixed");
            None
        }
    }
}
