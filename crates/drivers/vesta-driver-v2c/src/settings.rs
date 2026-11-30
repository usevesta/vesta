//! What the household may change on a charger from the screen (Settings →
//! Things in your home → the charger), through the Hub's brand-free device
//! settings (`vesta_core::settings`, `docs/architecture/device-settings.md`):
//!
//! | Key | Kind | Config | Shown |
//! |---|---|---|---|
//! | `solar` | switch | `meters.solar` | always |
//! | `battery` | switch | `meters.battery` | always |
//! | `cloud_key` | secret | `cloud_api_key` | unless `read_only` (no control at all, so no hours to change) |
//!
//! A new key is checked before it is saved: one `GET /device/reported` for
//! this charger ([`check_key`], from the closed list in `cloud.rs`). The
//! charger's ID is the one saved in its entry or, for an entry written by
//! hand without one, the one it reports now (`GET /RealTimeData`, the
//! driver's usual reading), which is then saved too. The key is never
//! shown, logged or put in an error: the screen sees only whether one is
//! set.

use std::time::Duration;

use serde_json::{Map, Value};
use vesta_core::{
    DeviceSetting, HouseholdSettings, LocalizedText, MAX_SETTING_SECRET_CHARS, NewSetting,
    SettingChange, SettingRefusal, SettingValue, async_trait,
};

use crate::cloud::{CLOUD_BASE, Cloud, CloudRequest, Unanswered};
use crate::config::V2cConfig;
use crate::http::Http;

const SOLAR: &str = "solar";
const BATTERY: &str = "battery";
const CLOUD_KEY: &str = "cloud_key";

/// The longest key accepted (the same as the config's own rule).
pub(crate) const MAX_KEY_CHARS: usize = 512;

/// How long the cloud and the charger each have to answer a check.
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

fn text(en: &str, es: &str) -> LocalizedText {
    LocalizedText::new(en, es)
}

/// The labels the person has to find on V2C's website on the way to the
/// key, **exactly as the website shows them** in each language (v2c.cloud,
/// read in English and in Spanish by someone signed in). They are quoted on
/// screen as they are, capitals included, even a word the glossary keeps out
/// of VESTA's own sentences ("Token"); the words around them stay plain. In
/// Spanish the first step is the person's own user, not a label, so the
/// sentence says it ("Pulsa en tu usuario") instead of quoting it. These and
/// the sentence in [`key_help`] are the only place they are written.
pub(crate) const SITE_USER_MENU_EN: &str = "User";
pub(crate) const SITE_API_MENU: &str = "API";
pub(crate) const SITE_KEY_BUTTON_EN: &str = "Get Token";
pub(crate) const SITE_KEY_BUTTON_ES: &str = "Obtener Token";

/// A website's label as a sentence quotes it: on one line (a no-break space
/// between its words), so it reads as the one thing to find there.
fn on_one_line(label: &str) -> String {
    label.replace(' ', "\u{a0}")
}

/// Where the key comes from and what it does, in the household's words.
/// Also the instructions of the key's step when a charger is added.
pub(crate) fn key_help() -> Vec<LocalizedText> {
    vec![
        text(
            "With this key, the charging hours can be changed from this panel. Without it, they are changed in V2C's app, and the panel still switches them on and off.",
            "Con esta clave, las horas de carga se pueden cambiar desde esta pantalla. Sin ella, se cambian en la app de V2C, y la pantalla las sigue activando y desactivando.",
        ),
        text(
            "V2C gives it on its website, not in the app: on a computer or in a phone's browser, open v2c.cloud and sign in with the account your charger is in.",
            "V2C la da en su web, no en la app: en un ordenador o en el navegador del móvil, abre v2c.cloud y entra con la cuenta en la que está tu cargador.",
        ),
        LocalizedText::new(
            format!(
                "Open “{user}” (top left), then “{api}”, and press “{button}”. What it shows is the key: copy it.",
                user = on_one_line(SITE_USER_MENU_EN),
                api = on_one_line(SITE_API_MENU),
                button = on_one_line(SITE_KEY_BUTTON_EN),
            ),
            format!(
                "Pulsa en tu usuario (arriba a la izquierda), luego en «{api}» y después en «{button}». Lo que aparece es la clave: cópiala.",
                api = on_one_line(SITE_API_MENU),
                button = on_one_line(SITE_KEY_BUTTON_ES),
            ),
        ),
        text(
            "Paste or type it here. Keep it to yourself: whoever has it can change your charger's hours.",
            "Pégala o escríbela aquí. No se la des a nadie: quien la tenga puede cambiar las horas de tu cargador.",
        ),
    ]
}

/// A key as typed, if it can be one: no spaces inside, nothing hidden,
/// not too long. Never quoted anywhere.
pub(crate) fn typed_key(value: &str) -> Option<&str> {
    let key = value.trim();
    (!key.is_empty()
        && key.chars().count() <= MAX_KEY_CHARS
        && key.chars().all(|c| c.is_ascii_graphic()))
    .then_some(key)
}

/// Why a key was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyRefused {
    /// The cloud refused it, or does not know this charger with it.
    NotAccepted,
    /// No internet, or the cloud (or the charger) did not answer.
    Offline,
    /// The daily limit is reached.
    TryLater,
}

impl From<KeyRefused> for SettingRefusal {
    fn from(refused: KeyRefused) -> Self {
        match refused {
            KeyRefused::NotAccepted => Self::NotAccepted,
            KeyRefused::Offline => Self::Offline,
            KeyRefused::TryLater => Self::TryLater,
        }
    }
}

/// Checks `key` with the cloud for the charger `device_id`: one
/// `GET /device/reported`. Any `2xx` takes it.
pub(crate) async fn check_key(
    cloud_base: &str,
    key: &str,
    device_id: &str,
    timeout: Duration,
) -> Result<(), KeyRefused> {
    let Ok(cloud) = Cloud::new(cloud_base, key, timeout) else {
        return Err(KeyRefused::NotAccepted);
    };
    let refused = match cloud.exchange(device_id, &CloudRequest::Reported).await {
        Ok(reply) if (200..300).contains(&reply.status) => return Ok(()),
        // Not this key, or not this charger with it.
        Ok(reply) if matches!(reply.status, 400 | 401 | 403 | 404) => KeyRefused::NotAccepted,
        Ok(reply) if reply.status == 429 => KeyRefused::TryLater,
        // The cloud in trouble, or no internet.
        Ok(_)
        | Err(
            Unanswered::Timeout
            | Unanswered::Unreachable
            | Unanswered::TooLarge
            | Unanswered::Other(_),
        ) => KeyRefused::Offline,
    };
    tracing::info!(?refused, "a key for the charging hours was not taken");
    Err(refused)
}

/// The charger settings the household may change from the screen.
#[derive(Debug, Clone)]
pub struct V2cSettings {
    cloud_base: String,
    timeout: Duration,
}

impl Default for V2cSettings {
    fn default() -> Self {
        Self::new()
    }
}

impl V2cSettings {
    /// Checks keys with V2C's cloud.
    pub fn new() -> Self {
        Self {
            cloud_base: CLOUD_BASE.to_owned(),
            timeout: CHECK_TIMEOUT,
        }
    }

    /// Checks keys with a pretend cloud at `base` (tests outside this
    /// crate, with `mock`). Never part of a hub.
    #[cfg(any(test, feature = "mock"))]
    pub fn with_cloud(base: &str) -> Self {
        Self {
            cloud_base: base.to_owned(),
            timeout: Duration::from_secs(2),
        }
    }
}

fn switch(key: &str, on: bool, label: LocalizedText, help: LocalizedText) -> DeviceSetting {
    DeviceSetting {
        key: key.to_owned(),
        label,
        help: vec![help],
        value: SettingValue::Switch { on },
    }
}

#[async_trait]
impl HouseholdSettings for V2cSettings {
    fn settings(&self, config: &Value) -> Vec<DeviceSetting> {
        let Ok(config) = V2cConfig::from_value(config) else {
            return Vec::new();
        };
        let mut settings = vec![
            switch(
                SOLAR,
                config.meters.solar,
                text("Solar panels at home", "Placas solares en casa"),
                text(
                    "Shows what they produce, and lets the charger charge with the sun.",
                    "Muestra lo que producen y deja que el cargador cargue con el sol.",
                ),
            ),
            switch(
                BATTERY,
                config.meters.battery,
                text("A battery at home", "Una batería en casa"),
                text(
                    "Shows when it is charging and when it gives power.",
                    "Muestra cuándo se carga y cuándo da energía.",
                ),
            ),
        ];
        if !config.read_only {
            settings.push(DeviceSetting {
                key: CLOUD_KEY.to_owned(),
                label: text(
                    "Key to change the charging hours",
                    "Clave para cambiar las horas de carga",
                ),
                help: key_help(),
                value: SettingValue::Secret {
                    set: config.cloud_api_key().is_some(),
                    max_chars: u16::try_from(MAX_KEY_CHARS.min(MAX_SETTING_SECRET_CHARS))
                        .unwrap_or(u16::MAX),
                },
            });
        }
        settings
    }

    fn apply(&self, config: &Value, changes: &[SettingChange]) -> Result<Value, SettingRefusal> {
        let current = V2cConfig::from_value(config).map_err(|_| SettingRefusal::Invalid)?;
        let mut next = config.clone();
        let object = next.as_object_mut().ok_or(SettingRefusal::Invalid)?;
        for change in changes {
            match (change.key.as_str(), &change.to) {
                (SOLAR | BATTERY, NewSetting::Switch { on }) => {
                    let meters = object
                        .entry("meters")
                        .or_insert_with(|| Value::Object(Map::new()))
                        .as_object_mut()
                        .ok_or(SettingRefusal::Invalid)?;
                    meters.insert(change.key.clone(), Value::Bool(*on));
                }
                (CLOUD_KEY, _) if current.read_only => return Err(SettingRefusal::UnknownSetting),
                (CLOUD_KEY, NewSetting::Secret { value }) => {
                    let key = typed_key(value).ok_or(SettingRefusal::Invalid)?;
                    object.insert("cloud_api_key".to_owned(), Value::String(key.to_owned()));
                }
                (CLOUD_KEY, NewSetting::Clear) => {
                    object.remove("cloud_api_key");
                }
                (SOLAR | BATTERY | CLOUD_KEY, _) => return Err(SettingRefusal::Invalid),
                _ => return Err(SettingRefusal::UnknownSetting),
            }
        }
        // The driver's own rules, as when the Hub starts. Its message may
        // name a field; it never reaches the screen.
        V2cConfig::from_value(&next).map_err(|_| SettingRefusal::Invalid)?;
        Ok(next)
    }

    async fn check(&self, before: &Value, mut after: Value) -> Result<Value, SettingRefusal> {
        let old = V2cConfig::from_value(before).map_err(|_| SettingRefusal::Invalid)?;
        let new = V2cConfig::from_value(&after).map_err(|_| SettingRefusal::Invalid)?;
        let Some(key) = new.cloud_api_key() else {
            return Ok(after);
        };
        if old.cloud_api_key() == Some(key) {
            return Ok(after);
        }
        // Which charger: its saved ID, else the one it reports now.
        let device_id = match &new.charger_id {
            Some(id) => id.clone(),
            None => {
                let address = new.address().map_err(|_| SettingRefusal::Invalid)?;
                let http = Http::new(self.timeout).map_err(|_| SettingRefusal::Offline)?;
                let id = http
                    .read(&address)
                    .await
                    .ok()
                    .and_then(|reading| reading.id)
                    .filter(|id| id.len() <= 64)
                    .ok_or(SettingRefusal::Offline)?;
                if let Some(object) = after.as_object_mut() {
                    object.insert("charger_id".to_owned(), Value::String(id.clone()));
                }
                id
            }
        };
        check_key(&self.cloud_base, key, &device_id, self.timeout).await?;
        Ok(after)
    }
}

#[cfg(test)]
mod tests;
