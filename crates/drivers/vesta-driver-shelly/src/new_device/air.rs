//! What a Shelly says about itself over the air, before anyone connects:
//! the blocks of its manufacturer data, under Allterco's company id
//! (Shelly's "Common features" page for its Bluetooth devices, "Manufacturer
//! data in scan response"; the `locked` bit from the "Sys" page).
//!
//! **Not verified on a device** (`new-devices.md`, "Unverified"): that a
//! Gen2+ device waiting to be set up uses these blocks (the page documents
//! Shelly's battery sensors), and the byte order of its multi-byte fields,
//! which the page does not state: they are read in Bluetooth's usual order,
//! least significant byte first.

/// Allterco Robotics' company id: Shelly's manufacturer data carries it.
pub const ALLTERCO: u16 = 0x0BA9;

/// Flag bits of block `0x01`.
pub mod flag {
    pub const DISCOVERABLE: u16 = 1 << 0;
    pub const AUTH: u16 = 1 << 1;
    /// RPC over Bluetooth is on.
    pub const RPC: u16 = 1 << 2;
    pub const BUZZER: u16 = 1 << 3;
    pub const PAIRING: u16 = 1 << 4;
    /// The set-up window ended without the device going online: nothing
    /// but its generic profile answers until it is switched off and on.
    pub const LOCKED: u16 = 1 << 5;
}

const FLAGS: u8 = 0x01;
const MAC: u8 = 0x0A;
const MODEL: u8 = 0x0B;

/// The blocks of a Shelly's manufacturer data that are understood. A block
/// of an unknown type ends the reading: its length is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShellyAdvert {
    pub flags: Option<u16>,
    pub mac: Option<[u8; 6]>,
    pub model: Option<u16>,
}

impl ShellyAdvert {
    /// Reads the manufacturer data that came under [`ALLTERCO`]. Anything
    /// can advertise anything: this only says what this advertisement
    /// claims.
    pub fn read(data: &[u8]) -> Self {
        let mut advert = Self::default();
        let mut rest = data;
        while let Some((&kind, after)) = rest.split_first() {
            let len = match kind {
                FLAGS | MODEL => 2,
                MAC => 6,
                _ => break,
            };
            let Some((block, after)) = after.split_at_checked(len) else {
                break;
            };
            match kind {
                FLAGS => advert.flags = Some(u16::from_le_bytes([block[0], block[1]])),
                MODEL => advert.model = Some(u16::from_le_bytes([block[0], block[1]])),
                _ => {
                    let mut mac = [0u8; 6];
                    mac.copy_from_slice(block);
                    advert.mac = Some(mac);
                }
            }
            rest = after;
        }
        advert
    }

    /// RPC over Bluetooth on, as the advertisement claims. Absent flags:
    /// not known, so not left out.
    pub fn rpc_on(&self) -> bool {
        self.flags.is_none_or(|flags| flags & flag::RPC != 0)
    }

    /// The set-up window ended without the device going online.
    pub fn locked(&self) -> bool {
        self.flags.is_some_and(|flags| flags & flag::LOCKED != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_blocks_are_read_and_an_unknown_one_ends_it() {
        let data = [
            0x01, 0x05, 0x00, // flags: discoverable, RPC
            0x0A, 0x00, 0x00, 0x5E, 0x00, 0x53, 0x10, // MAC
            0x0B, 0x08, 0x00, // model
            0x7F, 0x01, 0x02, // unknown: the rest is not read
        ];
        let advert = ShellyAdvert::read(&data);
        assert_eq!(advert.flags, Some(flag::DISCOVERABLE | flag::RPC));
        assert_eq!(advert.mac, Some([0x00, 0x00, 0x5E, 0x00, 0x53, 0x10]));
        assert_eq!(advert.model, Some(8));
        assert!(advert.rpc_on());
        assert!(!advert.locked());
    }

    #[test]
    fn short_or_strange_data_is_never_a_panic() {
        for data in [
            &[][..],
            &[0x01],
            &[0x01, 0x20],
            &[0x0A, 1, 2, 3],
            &[0xFF; 40],
        ] {
            let _ = ShellyAdvert::read(data);
        }
        let locked = ShellyAdvert::read(&[0x01, 0x20, 0x00]);
        assert!(locked.locked());
        assert!(!locked.rpc_on());
        assert!(ShellyAdvert::default().rpc_on(), "no flags: not left out");
    }
}
