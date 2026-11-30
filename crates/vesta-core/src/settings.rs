//! Settings of a device that the household may change from the screen
//! (Settings → Things in your home → a thing): declared by its driver,
//! typed, some of them secret. The Hub validates a change through the
//! driver's own rules, saves it through the home's config store, rebuilds
//! the device and publishes its new description
//! (`docs/architecture/device-settings.md`).
//!
//! Two layers, as for "connect an app" ([`crate::account`]):
//! - **Wire types** ([`DeviceSettings`], [`SettingsChange`]): brand-free
//!   data. A setting's label and instructions arrive as text the driver
//!   supplies ([`LocalizedText`]); its key is opaque. A secret is shown
//!   only as whether it is set, never as its value.
//! - **The seam** ([`HouseholdSettings`]): implemented by a driver crate
//!   for its driver key and registered in `vesta-drivers`. It reads and
//!   writes the device's driver config, which holds device secrets and
//!   never reaches a client.

use std::fmt;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::account::LocalizedText;

/// Longest secret the household can type into a setting.
pub const MAX_SETTING_SECRET_CHARS: usize = 512;

/// `GET /api/v1/devices/{id}/settings`, and the answer to a change: what
/// the household may set on this device, as it is now. Empty when its
/// driver declares nothing.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
pub struct DeviceSettings {
    pub settings: Vec<DeviceSetting>,
}

/// One setting, as the screen shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceSetting {
    /// Stable and opaque to the frontend (`snake_case`).
    pub key: String,
    pub label: LocalizedText,
    /// Numbered instructions (for a key: where to get it). May be empty.
    #[serde(default)]
    pub help: Vec<LocalizedText>,
    pub value: SettingValue,
}

/// A setting's kind and its value now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SettingValue {
    /// On or off.
    Switch { on: bool },
    /// Something secret the household types, such as a key: only whether
    /// one is set, never its value.
    Secret { set: bool, max_chars: u16 },
}

/// `PUT /api/v1/devices/{id}/settings`. Prints without the PIN and without
/// any secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SettingsChange {
    /// The settings PIN.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub pin: Option<String>,
    pub changes: Vec<SettingChange>,
}

impl fmt::Debug for SettingsChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsChange")
            .field("pin", &self.pin.as_ref().map(|_| "<redacted>"))
            .field("changes", &self.changes)
            .finish()
    }
}

/// One setting to change.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SettingChange {
    pub key: String,
    pub to: NewSetting,
}

impl fmt::Debug for SettingChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingChange")
            .field("key", &self.key)
            .field("to", &self.to)
            .finish()
    }
}

/// What a setting becomes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NewSetting {
    Switch {
        on: bool,
    },
    /// A new secret, as typed.
    Secret {
        value: String,
    },
    /// No secret any more.
    Clear,
}

impl fmt::Debug for NewSetting {
    /// Without the secret.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Switch { on } => write!(f, "Switch {{ on: {on} }}"),
            Self::Secret { .. } => f.write_str("Secret(<redacted>)"),
            Self::Clear => f.write_str("Clear"),
        }
    }
}

/// Why a change was refused: a closed list the screen can explain. Never
/// carries the value that was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SettingRefusal {
    /// The driver declares no setting with this key (or not for this
    /// device).
    #[error("no such setting")]
    UnknownSetting,
    /// Not a value this setting takes (the wrong kind, empty, too long).
    #[error("not a value this setting takes")]
    Invalid,
    /// The vendor's service refused it: a key that is wrong, or not one for
    /// this device.
    #[error("not accepted")]
    NotAccepted,
    /// It could not be checked: no internet, or the service or the device
    /// did not answer. Nothing was saved.
    #[error("could not be checked")]
    Offline,
    /// The service takes no more requests for now (a daily limit).
    #[error("the service takes no more requests for now")]
    TryLater,
}

/// The settings a driver lets the household change from the screen.
/// Implemented by a driver crate for its driver key and registered in
/// `vesta-drivers`; the Hub only sees `Arc<dyn HouseholdSettings>`, keyed
/// by the device's `driver` (it never knows which brand that is).
#[async_trait]
pub trait HouseholdSettings: Send + Sync + 'static {
    /// What the household may set on a device whose driver config is
    /// `config`, with the current values (a secret: only whether it is
    /// set).
    fn settings(&self, config: &serde_json::Value) -> Vec<DeviceSetting>;

    /// `config` with `changes` applied and checked by the driver's own
    /// rules (the same as when the Hub starts). Every other setting in it
    /// stays as it is.
    fn apply(
        &self,
        config: &serde_json::Value,
        changes: &[SettingChange],
    ) -> Result<serde_json::Value, SettingRefusal>;

    /// Checks a changed config before it is saved (a new key, with the
    /// vendor's service) and may complete it (the device's own id, learned
    /// on the way). Called only when [`apply`](Self::apply) changed
    /// something. The default checks nothing.
    async fn check(
        &self,
        _before: &serde_json::Value,
        after: serde_json::Value,
    ) -> Result<serde_json::Value, SettingRefusal> {
        Ok(after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_never_print() {
        let change = SettingsChange {
            pin: Some("4321".to_owned()),
            changes: vec![
                SettingChange {
                    key: "cloud_key".to_owned(),
                    to: NewSetting::Secret {
                        value: "SECRET-k3y".to_owned(),
                    },
                },
                SettingChange {
                    key: "solar".to_owned(),
                    to: NewSetting::Switch { on: true },
                },
            ],
        };
        let printed = format!("{change:?}");
        assert!(!printed.contains("SECRET"), "{printed}");
        assert!(!printed.contains("4321"), "{printed}");
        assert!(printed.contains("cloud_key") && printed.contains("on: true"));
    }

    #[test]
    fn the_wire_shape() {
        let settings = DeviceSettings {
            settings: vec![DeviceSetting {
                key: "cloud_key".to_owned(),
                label: LocalizedText::new("Key", "Clave"),
                help: Vec::new(),
                value: SettingValue::Secret {
                    set: true,
                    max_chars: 512,
                },
            }],
        };
        assert_eq!(
            serde_json::to_value(&settings).unwrap(),
            serde_json::json!({ "settings": [{
                "key": "cloud_key",
                "label": { "en": "Key", "es": "Clave" },
                "help": [],
                "value": { "kind": "secret", "set": true, "max_chars": 512 },
            }] })
        );
        let change: SettingsChange = serde_json::from_value(serde_json::json!({
            "pin": "1234",
            "changes": [
                { "key": "cloud_key", "to": { "kind": "secret", "value": "k" } },
                { "key": "cloud_key", "to": { "kind": "clear" } },
                { "key": "solar", "to": { "kind": "switch", "on": false } },
            ],
        }))
        .unwrap();
        assert_eq!(change.changes.len(), 3);
        assert_eq!(change.changes[1].to, NewSetting::Clear);
    }
}
