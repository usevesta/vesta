//! For tests with virtual devices only (`test-support`, never in an app): a
//! virtual light on loopback, and the CHIP SDK's test root its credentials
//! chain to.

#![allow(clippy::unwrap_used, clippy::expect_used)]

pub mod light;

use crate::attest::Roots;

/// The CHIP SDK's test root (`Chip-Test-PAA-FFF1-Cert.der`, `data/SOURCE.md`),
/// which rs-matter's test device credentials chain to. Its key is not here.
pub const TEST_PAA: &[u8] = include_bytes!("data/Chip-Test-PAA-FFF1-Cert.der");

/// Roots with only the CHIP SDK's test root: for [`crate::Policy::TestDevices`].
pub fn test_roots() -> Roots {
    let mut roots = Roots::default();
    roots.add_der(TEST_PAA).expect("the test root");
    roots
}

/// The virtual light's 11-digit number, as another app would show it.
pub fn light_code() -> String {
    rs_matter::dm::devices::test::TEST_BASIC_COMM
        .compute_pairing_code()
        .as_str()
        .to_owned()
}
