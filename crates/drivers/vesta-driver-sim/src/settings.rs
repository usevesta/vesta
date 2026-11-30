//! What the household may change on a simulated device from the screen
//! (`vesta_core::settings`), so the development loop and the end-to-end
//! tests can try a device's settings without real hardware. Only the car
//! charger has any: whether the home has solar panels and a battery (its
//! `solar` and `battery` options). No secrets: a simulated device has none.

use serde_json::Value;
use vesta_core::{
    DeviceSetting, HouseholdSettings, LocalizedText, NewSetting, SettingChange, SettingRefusal,
    SettingValue,
};

use crate::{SimConfig, SimModel};

const SOLAR: &str = "solar";
const BATTERY: &str = "battery";

/// The simulator's settings from the screen.
#[derive(Debug, Clone, Copy, Default)]
pub struct SimSettings;

#[vesta_core::async_trait]
impl HouseholdSettings for SimSettings {
    fn settings(&self, config: &Value) -> Vec<DeviceSetting> {
        let Ok(config) = SimConfig::from_value(config) else {
            return Vec::new();
        };
        if config.model != SimModel::EvCharger {
            return Vec::new();
        }
        let switch = |key: &str, on: bool, en: &str, es: &str| DeviceSetting {
            key: key.to_owned(),
            label: LocalizedText::new(en, es),
            help: Vec::new(),
            value: SettingValue::Switch { on },
        };
        vec![
            switch(
                SOLAR,
                config.solar.unwrap_or(true),
                "Solar panels at home",
                "Placas solares en casa",
            ),
            switch(
                BATTERY,
                config.battery.unwrap_or(false),
                "A battery at home",
                "Una batería en casa",
            ),
        ]
    }

    fn apply(&self, config: &Value, changes: &[SettingChange]) -> Result<Value, SettingRefusal> {
        let model = SimConfig::from_value(config)
            .map_err(|_| SettingRefusal::Invalid)?
            .model;
        let mut next = config.clone();
        let object = next.as_object_mut().ok_or(SettingRefusal::Invalid)?;
        for change in changes {
            match (change.key.as_str(), &change.to) {
                (SOLAR | BATTERY, _) if model != SimModel::EvCharger => {
                    return Err(SettingRefusal::UnknownSetting);
                }
                (SOLAR | BATTERY, NewSetting::Switch { on }) => {
                    object.insert(change.key.clone(), Value::Bool(*on));
                }
                (SOLAR | BATTERY, _) => return Err(SettingRefusal::Invalid),
                _ => return Err(SettingRefusal::UnknownSetting),
            }
        }
        SimConfig::from_value(&next).map_err(|_| SettingRefusal::Invalid)?;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_the_car_charger_has_settings() {
        let charger = json!({ "model": "ev_charger" });
        let shown: Vec<(String, SettingValue)> = SimSettings
            .settings(&charger)
            .into_iter()
            .map(|setting| (setting.key, setting.value))
            .collect();
        assert_eq!(
            shown,
            [
                ("solar".to_owned(), SettingValue::Switch { on: true }),
                ("battery".to_owned(), SettingValue::Switch { on: false }),
            ]
        );
        assert!(
            SimSettings
                .settings(&json!({ "model": "light" }))
                .is_empty()
        );
        let next = SimSettings
            .apply(
                &charger,
                &[SettingChange {
                    key: "battery".to_owned(),
                    to: NewSetting::Switch { on: true },
                }],
            )
            .unwrap();
        assert_eq!(next, json!({ "model": "ev_charger", "battery": true }));
        let refused = |config: &Value, key: &str, to: NewSetting| {
            SimSettings
                .apply(
                    config,
                    &[SettingChange {
                        key: key.to_owned(),
                        to,
                    }],
                )
                .unwrap_err()
        };
        assert_eq!(
            refused(
                &json!({ "model": "light" }),
                "solar",
                NewSetting::Switch { on: true }
            ),
            SettingRefusal::UnknownSetting
        );
        assert_eq!(
            refused(&charger, "solar", NewSetting::Clear),
            SettingRefusal::Invalid
        );
        assert_eq!(
            refused(&charger, "model", NewSetting::Switch { on: true }),
            SettingRefusal::UnknownSetting
        );
    }
}
