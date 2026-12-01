//! Something new: a Shelly out of its box, set up through the Bluetooth a
//! phone lends to the home (`docs/architecture/new-devices.md`, step 4).
//!
//! Built from Shelly's documentation and proven against pretend devices
//! only. What only a real device can settle is marked in each module and
//! listed in the design's "Unverified"; `examples/shelly_probe.rs` asks it
//! of a real device.

pub mod air;
pub mod flow;
pub mod gatt;
pub mod near;
#[cfg(any(test, feature = "mock"))]
pub mod pretend;
pub mod protect;
pub mod setup;
#[cfg(test)]
mod tests;
