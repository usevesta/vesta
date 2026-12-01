//! Battery sensors of the Shelly BLU line (door/window, motion, temperature
//! and humidity), heard over Bluetooth by a Shelly device that is already in
//! the home: no other hub, no cloud.
//!
//! A mains-powered Shelly device of the current generations (Pro, Gen3,
//! Gen4) listens for the sensors paired with it and keeps what they last
//! said in its own components, `bthomedevice:<id>` (one per sensor) and
//! `bthomesensor:<id>` (one per value). VESTA reads those through the
//! device's own driver ([`crate::ShellyDriver`]) and passes them on to a
//! [`BluDriver`] per sensor through a [`Hearing`] shared by every Shelly
//! device of the home. So:
//!
//! - **each sensor is a thing of its own** in the home (its own name, room
//!   and "not responding"), not a part of the device that hears it;
//! - **one sensor heard by two devices is one thing**: the newest reading
//!   wins, and it keeps working while either device hears it;
//! - **no extra connection** to the devices: the sensors ride on the
//!   channel the device's own driver already has open.
//!
//! | BTHome object (id) | VESTA capability |
//! |---|---|
//! | window (`0x2D`), door (`0x1A`), opening (`0x11`) | `contact` (`1`/`true` is open) |
//! | motion (`0x21`), occupancy (`0x23`) | `occupancy` (and `occupancy.detected` when it starts) |
//! | temperature (`0x02`, `0x45`) | `temperature` (°C) |
//! | humidity (`0x03`, `0x2E`) | `humidity` (%) |
//! | battery (`0x01`) and the device's own `battery` | `battery` (`low` at 20 % or less) |
//!
//! Not shown (no capability in `vesta-core` yet): button presses (`0x3A`),
//! illuminance (`0x05`) and light level (`0x64`), rotation (`0x3F`). The
//! README says what they would take.
//!
//! Sources: Shelly's Gen2+ API documentation, "Dynamic Components → BTHome"
//! (<https://shelly-api-docs.shelly.cloud/gen2/DynamicComponents/BTHome/>,
//! `…/BTHomeDevice`, `…/BTHomeSensor`), "Shelly.GetComponents"; Shelly's BLU
//! documentation (<https://shelly-api-docs.shelly.cloud/docs-ble/>: "Common
//! features", each device's "BTHome sensor data objects"); the BTHome
//! format (<https://bthome.io/format/>) for the object ids. The crate's
//! README lists the pages and what a real sensor must confirm.

mod driver;
mod hearing;
pub mod pairing;

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use vesta_core::{
    BatteryCapability, BatteryState, Capabilities, CapabilityState, ContactCapability,
    ContactState, DriverError, HumidityCapability, HumidityState, OccupancyCapability,
    OccupancyState, Percent, TemperatureCapability, TemperatureState,
};

pub use driver::BluDriver;
pub(crate) use driver::unix_now;
pub use hearing::Hearing;
pub(crate) use hearing::{Ears, GatewayMap, has_blu, read_map, touches};
pub use pairing::BluPairing;

/// Battery level at or below which a sensor's battery is shown as low.
pub const LOW_BATTERY_PERCENT: u8 = 20;
/// Most parts a sensor entry may list.
pub const MAX_PARTS: usize = 5;
/// Shortest and longest silence an installer may set (`max_silence_s`).
pub const MIN_SILENCE_S: u64 = 60;
pub const MAX_SILENCE_S: u64 = 86_400;

/// A sensor's Bluetooth address, `aa:bb:cc:dd:ee:ff` (lowercase), as its
/// gateways report it (`addr` in `BTHomeDevice` and `BTHomeSensor`).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BluAddr(String);

impl BluAddr {
    /// Six pairs of hex digits separated by `:`, any case.
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let pairs: Vec<&str> = raw.split(':').collect();
        let valid = raw.len() == 17
            && pairs.len() == 6
            && pairs
                .iter()
                .all(|pair| pair.len() == 2 && pair.bytes().all(|b| b.is_ascii_hexdigit()));
        valid.then(|| Self(raw.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Its six bytes, in order.
    pub(crate) fn bytes(&self) -> [u8; 6] {
        let mut bytes = [0u8; 6];
        for (byte, pair) in bytes.iter_mut().zip(self.0.split(':')) {
            *byte = u8::from_str_radix(pair, 16).unwrap_or(0);
        }
        bytes
    }
}

impl fmt::Debug for BluAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for BluAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for BluAddr {
    type Error = String;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw)
            .ok_or_else(|| "addr must be a Bluetooth address such as 00:00:5e:00:53:01".to_owned())
    }
}

impl From<BluAddr> for String {
    fn from(addr: BluAddr) -> Self {
        addr.0
    }
}

/// What a sensor reports, as VESTA capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Contact,
    Occupancy,
    Temperature,
    Humidity,
    Battery,
}

impl Part {
    /// The part a BTHome object is, if VESTA shows it (ids from the BTHome
    /// format and Shelly's BLU pages).
    pub(crate) const fn of_object(obj_id: u64) -> Option<Self> {
        match obj_id {
            // window, door, opening
            0x2D | 0x1A | 0x11 => Some(Self::Contact),
            // motion, occupancy
            0x21 | 0x23 => Some(Self::Occupancy),
            0x02 | 0x45 => Some(Self::Temperature),
            0x03 | 0x2E => Some(Self::Humidity),
            0x01 => Some(Self::Battery),
            _ => None,
        }
    }

    /// Whether it is worth a thing of its own (a sensor that only reports
    /// its battery, like a button, is not).
    pub(crate) const fn senses(self) -> bool {
        !matches!(self, Self::Battery)
    }

    /// The capability state of `value`, as a gateway reports it
    /// (`BTHomeSensor` status `value`: "number, string or boolean").
    /// Anything unreadable gives nothing: no value is made up.
    pub(crate) fn reading(self, value: &Value) -> Option<CapabilityState> {
        Some(match self {
            Self::Contact => ContactState { open: flag(value)? }.into(),
            Self::Occupancy => OccupancyState {
                occupied: flag(value)?,
            }
            .into(),
            Self::Temperature => {
                let celsius = number(value).filter(|c| (-80.0..=150.0).contains(c))?;
                TemperatureState { celsius }.into()
            }
            Self::Humidity => HumidityState {
                percent: percent(value)?,
            }
            .into(),
            Self::Battery => battery(value)?.into(),
        })
    }
}

/// A binary sensor's value: `true`/`false`, or `1`/`0` (BTHome: "1 - open,
/// 0 - closed").
fn flag(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => match number.as_u64() {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => match number.as_f64() {
                Some(0.0) => Some(false),
                Some(1.0) => Some(true),
                _ => None,
            },
        },
        _ => None,
    }
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite())
}

fn percent(value: &Value) -> Option<Percent> {
    // Saturating cast: the clamp keeps it in range.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    number(value).map(|n| Percent::saturating(n.clamp(0.0, 100.0).round() as u8))
}

/// A battery level, and whether it is low.
pub(crate) fn battery(value: &Value) -> Option<BatteryState> {
    let percent = percent(value)?;
    Some(BatteryState {
        percent,
        low: percent.get() <= LOW_BATTERY_PERCENT,
    })
}

/// A Shelly BLU model VESTA knows (Shelly's BLU documentation, "Common
/// features": "Shelly device model identification", and each ZB model's
/// "Shelly Bluetooth Device Id").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Model {
    pub id: u16,
    pub name: &'static str,
    /// How often it speaks at least, whatever happens (documented).
    pub speaks_every: Duration,
    /// The values it is documented to send that VESTA shows (BTHome
    /// object ids), added when it is paired from the panel.
    pub objects: &'static [u8],
}

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;

/// "every 1 minute" (H&T), the "Device-Id packet" of the ZB models
/// (60 or 120 minutes), and "every 6 hours" for the rest ("Common
/// features": the identification packet "is emited at device power on /
/// restart and every 6 hours").
const MODELS: [Model; 7] = [
    Model {
        id: 0x0001,
        name: "Shelly BLU Button1",
        speaks_every: Duration::from_secs(6 * HOUR),
        objects: &[],
    },
    Model {
        id: 0x0002,
        name: "Shelly BLU DoorWindow",
        speaks_every: Duration::from_secs(6 * HOUR),
        objects: &[0x2D],
    },
    Model {
        id: 0x0003,
        name: "Shelly BLU HT",
        speaks_every: Duration::from_secs(MINUTE),
        objects: &[0x2E, 0x45],
    },
    Model {
        id: 0x0005,
        name: "Shelly BLU Motion",
        speaks_every: Duration::from_secs(6 * HOUR),
        objects: &[0x21],
    },
    Model {
        id: 0x0011,
        name: "Shelly BLU H&T ZB",
        speaks_every: Duration::from_secs(MINUTE),
        objects: &[0x2E, 0x45],
    },
    Model {
        id: 0x0013,
        name: "Shelly BLU Motion ZB",
        speaks_every: Duration::from_secs(2 * HOUR),
        objects: &[0x21],
    },
    Model {
        id: 0x0014,
        name: "Shelly BLU Door/Window ZB",
        speaks_every: Duration::from_secs(HOUR),
        objects: &[0x2D],
    },
];

pub(crate) fn model(id: u16) -> Option<Model> {
    MODELS.iter().copied().find(|model| model.id == id)
}

/// How long a sensor may stay silent before it shows as not responding:
/// twice the longest it is documented to stay quiet, and ten minutes more
/// (one lost packet never makes it flicker). Unknown models: as the
/// quietest known ones.
pub(crate) fn max_silence(model_id: Option<u16>) -> Duration {
    let every = model_id
        .and_then(model)
        .map_or(Duration::from_secs(6 * HOUR), |model| model.speaks_every);
    every * 2 + Duration::from_secs(10 * MINUTE)
}

/// A BLU sensor's driver config (`devices[].config` in `config.json`):
///
/// ```json
/// { "blu": { "addr": "00:00:5e:00:53:01", "model": 2, "parts": ["contact", "battery"] } }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BluEntry {
    pub blu: BluConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BluConfig {
    /// The sensor's Bluetooth address: every Shelly device of the home
    /// that hears it is listened to.
    pub addr: BluAddr,
    /// Its Shelly BLU model id, when its gateway said (`attrs.model_id`):
    /// how long it may stay silent depends on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<u16>,
    /// What it reports, as found when it was added.
    pub parts: Vec<Part>,
    /// Seconds without a word before it shows as not responding (default:
    /// from its model, see [`max_silence`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_silence_s: Option<u64>,
}

impl BluConfig {
    pub fn validate(&self) -> Result<(), DriverError> {
        let invalid = |reason: String| Err(DriverError::InvalidConfig(reason));
        if self.parts.is_empty() {
            return invalid("blu.parts: list at least one".to_owned());
        }
        if self.parts.len() > MAX_PARTS {
            return invalid(format!("blu.parts: at most {MAX_PARTS}"));
        }
        let unique: BTreeSet<Part> = self.parts.iter().copied().collect();
        if unique.len() != self.parts.len() {
            return invalid("blu.parts: each part once".to_owned());
        }
        if self
            .max_silence_s
            .is_some_and(|s| !(MIN_SILENCE_S..=MAX_SILENCE_S).contains(&s))
        {
            return invalid(format!(
                "blu.max_silence_s must be between {MIN_SILENCE_S} and {MAX_SILENCE_S}"
            ));
        }
        Ok(())
    }

    pub(crate) fn max_silence(&self) -> Duration {
        self.max_silence_s
            .map_or_else(|| max_silence(self.model), Duration::from_secs)
    }

    /// Its one endpoint's capabilities.
    pub(crate) fn capabilities(&self) -> Capabilities {
        let has = |part: Part| self.parts.contains(&part);
        Capabilities {
            contact: has(Part::Contact).then(ContactCapability::default),
            occupancy: has(Part::Occupancy).then(OccupancyCapability::default),
            temperature: has(Part::Temperature).then(TemperatureCapability::default),
            humidity: has(Part::Humidity).then(HumidityCapability::default),
            battery: has(Part::Battery).then(BatteryCapability::default),
            ..Capabilities::default()
        }
    }
}

/// Whether a device entry's config is a BLU sensor's.
pub fn is_entry(config: &Value) -> bool {
    config.get("blu").is_some()
}

impl BluEntry {
    pub fn from_value(value: &Value) -> Result<Self, DriverError> {
        let entry = Self::deserialize(value).map_err(|e| {
            DriverError::InvalidConfig(format!("not a valid BLU sensor entry: {e}"))
        })?;
        entry.blu.validate()?;
        Ok(entry)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vesta_core::CapabilityKind;

    use super::*;

    #[test]
    fn addresses() {
        let addr = BluAddr::parse("00:00:5E:00:53:2A").unwrap();
        assert_eq!(addr.as_str(), "00:00:5e:00:53:2a", "lowercase");
        for bad in [
            "",
            "00:00:5e:00:53",
            "00-00-5e-00-53-2a",
            "00:00:5e:00:53:2g",
            "00:00:5e:00:53:2a:00",
        ] {
            assert!(BluAddr::parse(bad).is_none(), "{bad}");
        }
    }

    /// The ids of the BLU pages' "BTHome sensor data objects" tables.
    #[test]
    fn objects_of_the_documented_models() {
        // Door Window (SBDW-002C): battery, illuminance, window, button, rotation.
        let door: Vec<Option<Part>> = [0x01, 0x05, 0x2D, 0x3A, 0x3F]
            .into_iter()
            .map(Part::of_object)
            .collect();
        assert_eq!(
            door,
            [Some(Part::Battery), None, Some(Part::Contact), None, None]
        );
        // Motion (SBMO-003Z): battery, illuminance, button, motion.
        assert_eq!(Part::of_object(0x21), Some(Part::Occupancy));
        // H&T (SBHT-003C): humidity 0x2E, temperature 0x45.
        assert_eq!(Part::of_object(0x2E), Some(Part::Humidity));
        assert_eq!(Part::of_object(0x45), Some(Part::Temperature));
        // The BTHome format's other temperature and humidity.
        assert_eq!(Part::of_object(0x02), Some(Part::Temperature));
        assert_eq!(Part::of_object(0x03), Some(Part::Humidity));
        // Packet id, light level, firmware: nothing.
        for other in [0x00, 0x64, 0xF0, 0xF1] {
            assert_eq!(Part::of_object(other), None);
        }
        assert!(!Part::Battery.senses());
    }

    #[test]
    fn readings() {
        // BTHomeSensor.GetStatus example: `"value": false` (a door).
        assert_eq!(
            Part::Contact.reading(&json!(false)),
            Some(ContactState { open: false }.into())
        );
        assert_eq!(
            Part::Contact.reading(&json!(1)),
            Some(ContactState { open: true }.into())
        );
        assert_eq!(
            Part::Occupancy.reading(&json!(true)),
            Some(OccupancyState { occupied: true }.into())
        );
        assert_eq!(
            Part::Temperature.reading(&json!(21.5)),
            Some(TemperatureState { celsius: 21.5 }.into())
        );
        assert_eq!(
            Part::Humidity.reading(&json!(43.6)),
            Some(
                HumidityState {
                    percent: Percent::new(44).unwrap()
                }
                .into()
            )
        );
        assert_eq!(
            Part::Battery.reading(&json!(20)),
            Some(
                BatteryState {
                    percent: Percent::new(20).unwrap(),
                    low: true
                }
                .into()
            )
        );
        assert_eq!(
            battery(&json!(100)),
            Some(BatteryState {
                percent: Percent::MAX,
                low: false
            })
        );
        // Nothing made up from what cannot be read.
        for (part, value) in [
            (Part::Contact, json!(null)),
            (Part::Contact, json!(2)),
            (Part::Contact, json!("open")),
            (Part::Temperature, json!(null)),
            (Part::Temperature, json!(999.0)),
            (Part::Humidity, json!("x")),
            (Part::Battery, json!(null)),
        ] {
            assert_eq!(part.reading(&value), None, "{part:?} {value}");
        }
    }

    #[test]
    fn silence_by_model() {
        assert_eq!(max_silence(Some(0x0003)), Duration::from_secs(12 * MINUTE));
        assert_eq!(
            max_silence(Some(0x0002)),
            Duration::from_secs(12 * HOUR + 10 * MINUTE)
        );
        assert_eq!(
            max_silence(Some(0x0014)),
            Duration::from_secs(2 * HOUR + 10 * MINUTE)
        );
        assert_eq!(max_silence(None), max_silence(Some(0x0002)));
        assert_eq!(max_silence(Some(0x7777)), max_silence(None));
    }

    #[test]
    fn entries() {
        let entry = BluEntry::from_value(&json!({
            "blu": { "addr": "00:00:5E:00:53:01", "model": 2, "parts": ["contact", "battery"] }
        }))
        .unwrap();
        assert_eq!(entry.blu.addr.as_str(), "00:00:5e:00:53:01");
        assert_eq!(entry.blu.max_silence(), max_silence(Some(2)));
        let capabilities = entry.blu.capabilities();
        assert!(capabilities.has(CapabilityKind::Contact));
        assert!(capabilities.has(CapabilityKind::Battery));
        assert!(!capabilities.has(CapabilityKind::Occupancy));
        assert_eq!(
            serde_json::to_value(&entry).unwrap(),
            json!({ "blu": { "addr": "00:00:5e:00:53:01", "model": 2, "parts": ["contact", "battery"] } })
        );
        assert!(is_entry(&json!({ "blu": {} })));
        assert!(!is_entry(&json!({ "host": "192.0.2.21" })));

        let custom = BluEntry::from_value(&json!({
            "blu": { "addr": "00:00:5e:00:53:01", "parts": ["occupancy"], "max_silence_s": 600 }
        }))
        .unwrap();
        assert_eq!(custom.blu.max_silence(), Duration::from_secs(600));

        for bad in [
            json!({ "blu": { "addr": "nope", "parts": ["contact"] } }),
            json!({ "blu": { "addr": "00:00:5e:00:53:01", "parts": [] } }),
            json!({ "blu": { "addr": "00:00:5e:00:53:01", "parts": ["contact", "contact"] } }),
            json!({ "blu": { "addr": "00:00:5e:00:53:01", "parts": ["button"] } }),
            json!({ "blu": { "addr": "00:00:5e:00:53:01", "parts": ["contact"], "max_silence_s": 5 } }),
            json!({ "blu": { "addr": "00:00:5e:00:53:01", "parts": ["contact"], "key": "00" } }),
            json!({ "blu": { "addr": "00:00:5e:00:53:01", "parts": ["contact"] }, "host": "x" }),
        ] {
            assert!(
                matches!(
                    BluEntry::from_value(&bad),
                    Err(DriverError::InvalidConfig(_))
                ),
                "{bad} should be rejected"
            );
        }
    }
}
