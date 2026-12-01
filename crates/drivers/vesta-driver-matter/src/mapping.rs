//! Matter's units to VESTA's and back (`matter.md`, section 8): the On/Off,
//! Level Control and Color Control clusters of lights and plugs.
//!
//! Every conversion is a pure function, tested here; the driver never
//! invents a value it was not told.

/// Matter cluster ids (Matter Application Cluster Specification).
pub mod cluster {
    pub const DESCRIPTOR: u32 = 0x001D;
    pub const ON_OFF: u32 = 0x0006;
    pub const LEVEL_CONTROL: u32 = 0x0008;
    pub const COLOR_CONTROL: u32 = 0x0300;
}

/// Attribute ids within those clusters.
pub mod attr {
    /// OnOff: `OnOff` (bool).
    pub const ON_OFF: u32 = 0x0000;
    /// Level Control: `CurrentLevel` (nullable u8, 1–254).
    pub const CURRENT_LEVEL: u32 = 0x0000;
    /// Color Control: `ColorTemperatureMireds` (u16).
    pub const COLOR_TEMPERATURE_MIREDS: u32 = 0x0007;
    /// Color Control: `ColorTempPhysicalMinMireds` (u16).
    pub const COLOR_TEMP_PHYSICAL_MIN_MIREDS: u32 = 0x400B;
    /// Color Control: `ColorTempPhysicalMaxMireds` (u16).
    pub const COLOR_TEMP_PHYSICAL_MAX_MIREDS: u32 = 0x400C;
    /// Global: `FeatureMap` (bitmap32).
    pub const FEATURE_MAP: u32 = 0xFFFC;
}

/// Matter device types this driver maps (Matter Device Library).
pub mod device_type {
    pub const ON_OFF_LIGHT: u32 = 0x0100;
    pub const DIMMABLE_LIGHT: u32 = 0x0101;
    pub const COLOR_TEMPERATURE_LIGHT: u32 = 0x010C;
    pub const EXTENDED_COLOR_LIGHT: u32 = 0x010D;
    pub const ON_OFF_PLUG_IN_UNIT: u32 = 0x010A;
    pub const DIMMABLE_PLUG_IN_UNIT: u32 = 0x010B;
    pub const MOUNTED_ON_OFF_CONTROL: u32 = 0x010F;
    pub const MOUNTED_DIMMABLE_LOAD_CONTROL: u32 = 0x0110;
}

/// Color Control's `CT` feature (bit 4 of its feature map).
pub const COLOR_FEATURE_COLOR_TEMPERATURE: u32 = 1 << 4;

/// Matter's level range for lights (`CurrentLevel`, Level Control with the
/// Lighting feature).
pub const MIN_MATTER_LEVEL: u8 = 1;
pub const MAX_MATTER_LEVEL: u8 = 254;

/// `CurrentLevel` to VESTA's percent: at least 1 % for any level above
/// zero, so a dim light never reads as 0 %.
pub fn level_to_percent(level: u8) -> u8 {
    if level == 0 {
        return 0;
    }
    let percent = (u32::from(level.min(MAX_MATTER_LEVEL)) * 100 + 127) / 254;
    percent.clamp(1, 100) as u8
}

/// VESTA's percent to a `CurrentLevel` to ask for: 1 to 254 (a light is
/// switched off with OnOff, never with level 0).
pub fn percent_to_level(percent: u8) -> u8 {
    let percent = u32::from(percent.min(100));
    let level = (percent * 254 + 50) / 100;
    (level as u8).clamp(MIN_MATTER_LEVEL, MAX_MATTER_LEVEL)
}

/// Mireds (micro reciprocal degrees) to Kelvin and back: K = 1 000 000 / M.
pub fn mireds_to_kelvin(mireds: u16) -> Option<u16> {
    if mireds == 0 {
        return None;
    }
    let kelvin = (1_000_000 + u32::from(mireds) / 2) / u32::from(mireds);
    u16::try_from(kelvin).ok()
}

pub fn kelvin_to_mireds(kelvin: u16) -> Option<u16> {
    if kelvin == 0 {
        return None;
    }
    let mireds = (1_000_000 + u32::from(kelvin) / 2) / u32::from(kelvin);
    u16::try_from(mireds).ok()
}

/// VESTA's transition (ms) to Matter's (tenths of a second), rounded, at
/// most what the field holds.
pub fn transition_tenths(ms: Option<u32>) -> u16 {
    match ms {
        None => 0,
        Some(ms) => u16::try_from(ms.saturating_add(50) / 100).unwrap_or(u16::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_round_trip_and_never_read_zero_when_on() {
        assert_eq!(level_to_percent(0), 0);
        assert_eq!(level_to_percent(1), 1);
        assert_eq!(level_to_percent(127), 50);
        assert_eq!(level_to_percent(254), 100);
        assert_eq!(level_to_percent(255), 100);
        assert_eq!(percent_to_level(0), 1);
        assert_eq!(percent_to_level(50), 127);
        assert_eq!(percent_to_level(100), 254);
        assert_eq!(percent_to_level(200), 254);
        for percent in 1..=100u8 {
            assert_eq!(level_to_percent(percent_to_level(percent)), percent);
        }
    }

    #[test]
    fn colour_temperatures_convert_between_mireds_and_kelvin() {
        assert_eq!(mireds_to_kelvin(370), Some(2703));
        assert_eq!(mireds_to_kelvin(153), Some(6536));
        assert_eq!(kelvin_to_mireds(2700), Some(370));
        assert_eq!(kelvin_to_mireds(6500), Some(154));
        assert_eq!(mireds_to_kelvin(0), None);
        assert_eq!(kelvin_to_mireds(0), None);
    }

    #[test]
    fn transitions_are_tenths_of_a_second() {
        assert_eq!(transition_tenths(None), 0);
        assert_eq!(transition_tenths(Some(300)), 3);
        assert_eq!(transition_tenths(Some(349)), 3);
        assert_eq!(transition_tenths(Some(350)), 4);
        assert_eq!(transition_tenths(Some(u32::MAX)), u16::MAX);
    }
}
