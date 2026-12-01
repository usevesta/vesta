//! Matter devices, any brand (`docs/architecture/matter.md`): the Hub as a
//! Matter controller with a fabric of its own, on rs-matter.
//!
//! - [`fabric`]: the home's fabric, made once and kept, its keys sealed.
//! - [`controller`]: the stack on a thread of its own, shared by every
//!   Matter device of the home.
//! - [`device`]: one device as a [`vesta_core::DeviceDriver`].
//! - [`mapping`], [`config`]: Matter's units and the device's entry.
//!
//! Step 1 of the plan: no build a household uses can add a Matter device
//! yet. Adding one needs the attestation check (step 2) and the way in from
//! the panel (step 3); until then only tests add devices, without checking
//! them (`test-support`).
#![forbid(unsafe_code)]

pub mod attest;
pub mod commission;
pub mod config;
pub mod controller;
pub mod device;
pub mod discover;
pub(crate) mod fabric;
pub mod mapping;
pub mod provider;
pub mod seal;
#[cfg(feature = "test-support")]
pub mod testing;

pub use attest::{Failure, Policy, Roots, Verdict};
pub use commission::{Added, NotAdded, Question, Unverified};
pub use controller::{ControllerError, ControllerOptions, MatterController};
pub use device::{MatterDevice, endpoints_from};
pub use discover::{Finder, Mdns};
pub use provider::SharedDevices;
#[cfg(not(target_os = "android"))]
pub use seal::Unsealed;
pub use seal::{SealError, SecretSealer};

/// The `driver` key of a Matter device in `config.json`.
pub const DRIVER: &str = "matter";
