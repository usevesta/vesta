//! A proof, not for merging: rs-matter as a Matter **controller** inside a Rust
//! process, the way VESTA's Hub would hold it, against a **virtual** on/off light.
//!
//! - [`light`]: the virtual light, an rs-matter node with one On/Off Light
//!   endpoint, listening on loopback only, announcing nothing.
//! - [`controller`]: makes a fabric of its own, commissions the light into it
//!   over IP (PASE, then CASE), then switches it and reads its state back.
//!
//! Nothing here leaves the machine: both sides use `[::1]`, and neither runs
//! mDNS. Operational discovery (finding the light after it joined the fabric)
//! is answered by hand with the light's loopback address ([`controller`]),
//! which is what the brief allows when discovery cannot be confined to the
//! machine.
//!
//! The test credentials (`TEST_DEV_*`, the test DAC) are rs-matter's own test
//! fixtures, the same as `chip-all-clusters-app`'s: no real device's secrets.

#![forbid(unsafe_code)]

pub mod controller;
pub mod light;

use std::net::{Ipv6Addr, SocketAddrV6};

/// Where the virtual light listens: loopback, Matter's port.
pub const LIGHT_ADDR: SocketAddrV6 = SocketAddrV6::new(Ipv6Addr::LOCALHOST, 5540, 0, 0);

/// The setup passcode of rs-matter's test commissioning data (`TEST_DEV_COMM`),
/// the one printed on a real device's label as part of its code.
pub const PASSCODE: u32 = 20202021;

/// The light's endpoint carrying On/Off.
pub const LIGHT_ENDPOINT: u16 = 1;

/// Run `fut` on a thread with a large stack: rs-matter's futures are big in
/// debug builds (its own tests do the same).
pub fn run_big<M, F, T>(make: M) -> Result<T, String>
where
    M: FnOnce() -> F + Send + 'static,
    F: core::future::Future<Output = T>,
    T: Send + 'static,
{
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || futures_lite::future::block_on(make()))
        .map_err(|e| format!("cannot start the proof's thread: {e}"))?
        .join()
        .map_err(|_| "the proof's thread panicked".to_string())
}
