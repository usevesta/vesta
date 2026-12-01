//! The set-up requests: a closed list of their own (`new-devices.md`, "The
//! set-up requests: a closed list"), apart from the driver's everyday one
//! (`rpc::Request`), which never writes settings and stays so. Used only to
//! set up something new and to protect it; never anything else, in
//! particular never a reset, an update, a reboot, an input mode, a power
//! limit, a profile, script code, a backup or a default configuration.

use serde::Serialize;
use serde_json::{Value, json};

/// One set-up request. The Wi-Fi password and the device's `ha1` are
/// borrowed, never copied into a JSON value: [`Setup::send`] writes them
/// straight into the frame.
pub enum Setup<'a> {
    // Reading: over Bluetooth while it is set up, and on the home network
    // when it is checked again.
    GetDeviceInfo,
    GetStatus,
    GetConfig,
    InputGetStatus {
        id: u8,
    },
    SwitchGetStatus {
        id: u8,
    },
    WifiGetConfig,
    WifiGetStatus,
    WifiScan,
    ScriptList,
    WebhookList,
    ScheduleList,
    KvsList,
    SysGetStatus,
    MatterGetStatus,
    BleGetConfig,
    // Writing, each at one step of the set-up only.
    /// `Cloud.SetConfig { enable: false }`, over Bluetooth, before joining.
    CloudOff,
    /// `WiFi.SetConfig { sta: { ssid, pass, enable: true } }`, over
    /// Bluetooth, at most three times.
    WifiJoin {
        ssid: &'a str,
        pass: Option<&'a str>,
    },
    /// `Shelly.SetAuth`, on the home network, once the entry is saved.
    SetAuth {
        realm: &'a str,
        ha1: &'a str,
    },
    /// `WiFi.SetConfig { ap: { enable: false } }`, on the home network.
    ApOff,
    /// `BLE.SetConfig { rpc: { enable: false } }`, on the home network.
    BleRpcOff,
}

impl std::fmt::Debug for Setup<'_> {
    /// The method only: never a password or `ha1`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.method())
    }
}

#[derive(Serialize)]
pub struct Sta<'a> {
    ssid: &'a str,
    pass: Option<&'a str>,
    enable: bool,
}

#[derive(Serialize)]
pub struct StaConfig<'a> {
    sta: Sta<'a>,
}

#[derive(Serialize)]
pub struct Config<T> {
    config: T,
}

#[derive(Serialize)]
pub struct Auth<'a> {
    user: &'a str,
    realm: &'a str,
    ha1: &'a str,
}

/// The parameters of a [`Setup`], serialized without copies of a secret.
pub enum Params<'a> {
    Plain(Value),
    Join(Config<StaConfig<'a>>),
    Auth(Auth<'a>),
}

impl Serialize for Params<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Plain(value) => value.serialize(serializer),
            Self::Join(join) => join.serialize(serializer),
            Self::Auth(auth) => auth.serialize(serializer),
        }
    }
}

impl Setup<'_> {
    pub fn method(&self) -> &'static str {
        match self {
            Self::GetDeviceInfo => "Shelly.GetDeviceInfo",
            Self::GetStatus => "Shelly.GetStatus",
            Self::GetConfig => "Shelly.GetConfig",
            Self::InputGetStatus { .. } => "Input.GetStatus",
            Self::SwitchGetStatus { .. } => "Switch.GetStatus",
            Self::WifiGetConfig => "WiFi.GetConfig",
            Self::WifiGetStatus => "WiFi.GetStatus",
            Self::WifiScan => "WiFi.Scan",
            Self::ScriptList => "Script.List",
            Self::WebhookList => "Webhook.List",
            Self::ScheduleList => "Schedule.List",
            Self::KvsList => "KVS.List",
            Self::SysGetStatus => "Sys.GetStatus",
            Self::MatterGetStatus => "Matter.GetStatus",
            Self::BleGetConfig => "BLE.GetConfig",
            Self::CloudOff => "Cloud.SetConfig",
            Self::WifiJoin { .. } | Self::ApOff => "WiFi.SetConfig",
            Self::SetAuth { .. } => "Shelly.SetAuth",
            Self::BleRpcOff => "BLE.SetConfig",
        }
    }

    pub fn params(&self) -> Params<'_> {
        match self {
            Self::InputGetStatus { id } | Self::SwitchGetStatus { id } => {
                Params::Plain(json!({ "id": id }))
            }
            Self::KvsList => Params::Plain(json!({ "match": "*" })),
            Self::CloudOff => Params::Plain(json!({ "config": { "enable": false } })),
            Self::ApOff => Params::Plain(json!({ "config": { "ap": { "enable": false } } })),
            Self::BleRpcOff => Params::Plain(json!({ "config": { "rpc": { "enable": false } } })),
            Self::WifiJoin { ssid, pass } => Params::Join(Config {
                config: StaConfig {
                    sta: Sta {
                        ssid,
                        pass: *pass,
                        enable: true,
                    },
                },
            }),
            Self::SetAuth { realm, ha1 } => Params::Auth(Auth {
                user: "admin",
                realm,
                ha1,
            }),
            _ => Params::Plain(json!({})),
        }
    }

    /// Whether it may go over Bluetooth: everything but the protection of
    /// step 4b, which goes over the home network only (`ha1` never crosses
    /// the air).
    pub fn over_bluetooth(&self) -> bool {
        !matches!(self, Self::SetAuth { .. } | Self::ApOff | Self::BleRpcOff)
    }

    /// Whether it changes the device.
    pub fn writes(&self) -> bool {
        matches!(
            self,
            Self::CloudOff
                | Self::WifiJoin { .. }
                | Self::SetAuth { .. }
                | Self::ApOff
                | Self::BleRpcOff
        )
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn every() -> Vec<Setup<'static>> {
        vec![
            Setup::GetDeviceInfo,
            Setup::GetStatus,
            Setup::GetConfig,
            Setup::InputGetStatus { id: 0 },
            Setup::SwitchGetStatus { id: 0 },
            Setup::WifiGetConfig,
            Setup::WifiGetStatus,
            Setup::WifiScan,
            Setup::ScriptList,
            Setup::WebhookList,
            Setup::ScheduleList,
            Setup::KvsList,
            Setup::SysGetStatus,
            Setup::MatterGetStatus,
            Setup::BleGetConfig,
            Setup::CloudOff,
            Setup::WifiJoin {
                ssid: "Home",
                pass: Some("secret"),
            },
            Setup::SetAuth {
                realm: "shellyplus1pm-000000000001",
                ha1: "ha1",
            },
            Setup::ApOff,
            Setup::BleRpcOff,
        ]
    }

    /// Each variant's place in [`every`]. No wildcard: a new request fails
    /// to build here until it is listed, and the test below checks the
    /// list has each once.
    fn place(setup: &Setup<'_>) -> usize {
        match setup {
            Setup::GetDeviceInfo => 0,
            Setup::GetStatus => 1,
            Setup::GetConfig => 2,
            Setup::InputGetStatus { .. } => 3,
            Setup::SwitchGetStatus { .. } => 4,
            Setup::WifiGetConfig => 5,
            Setup::WifiGetStatus => 6,
            Setup::WifiScan => 7,
            Setup::ScriptList => 8,
            Setup::WebhookList => 9,
            Setup::ScheduleList => 10,
            Setup::KvsList => 11,
            Setup::SysGetStatus => 12,
            Setup::MatterGetStatus => 13,
            Setup::BleGetConfig => 14,
            Setup::CloudOff => 15,
            Setup::WifiJoin { .. } => 16,
            Setup::SetAuth { .. } => 17,
            Setup::ApOff => 18,
            Setup::BleRpcOff => 19,
        }
    }

    #[test]
    fn the_protection_never_goes_over_the_air() {
        let over_the_air: Vec<&str> = every()
            .iter()
            .filter(|setup| !setup.over_bluetooth())
            .map(Setup::method)
            .collect();
        assert_eq!(
            over_the_air,
            ["Shelly.SetAuth", "WiFi.SetConfig", "BLE.SetConfig"]
        );
        assert!(!Setup::ApOff.over_bluetooth());
        assert!(
            Setup::WifiJoin {
                ssid: "Home",
                pass: None
            }
            .over_bluetooth()
        );
    }

    #[test]
    fn every_request_is_listed_once() {
        let places: Vec<usize> = every().iter().map(place).collect();
        assert_eq!(places, (0..20).collect::<Vec<_>>());
    }

    /// The list the design gives, and nothing else.
    #[test]
    fn the_set_up_list_is_closed() {
        let mut methods: Vec<&str> = every().iter().map(Setup::method).collect();
        methods.sort_unstable();
        methods.dedup();
        assert_eq!(
            methods,
            [
                "BLE.GetConfig",
                "BLE.SetConfig",
                "Cloud.SetConfig",
                "Input.GetStatus",
                "KVS.List",
                "Matter.GetStatus",
                "Schedule.List",
                "Script.List",
                "Shelly.GetConfig",
                "Shelly.GetDeviceInfo",
                "Shelly.GetStatus",
                "Shelly.SetAuth",
                "Switch.GetStatus",
                "Sys.GetStatus",
                "Webhook.List",
                "WiFi.GetConfig",
                "WiFi.GetStatus",
                "WiFi.Scan",
                "WiFi.SetConfig",
            ]
        );
        for never in [
            "Shelly.FactoryReset",
            "Shelly.ResetWiFiConfig",
            "Shelly.Update",
            "Shelly.Reboot",
            "Sys.SetConfig",
            "Input.SetConfig",
            "Switch.SetConfig",
            "Script.PutCode",
        ] {
            assert!(!methods.contains(&never), "{never}");
        }
        let writes: Vec<&str> = every()
            .iter()
            .filter(|s| s.writes())
            .map(Setup::method)
            .collect();
        assert_eq!(
            writes,
            [
                "Cloud.SetConfig",
                "WiFi.SetConfig",
                "Shelly.SetAuth",
                "WiFi.SetConfig",
                "BLE.SetConfig"
            ]
        );
    }

    #[test]
    fn what_each_writes_and_nothing_secret_printed() {
        let join = Setup::WifiJoin {
            ssid: "Home",
            pass: Some("hunter2-SECRET"),
        };
        assert_eq!(
            serde_json::to_value(join.params()).unwrap(),
            json!({ "config": { "sta": { "ssid": "Home", "pass": "hunter2-SECRET", "enable": true } } })
        );
        assert!(!format!("{join:?}").contains("SECRET"));
        let auth = Setup::SetAuth {
            realm: "shellyplus1pm-000000000001",
            ha1: "SECRET-HA1",
        };
        assert_eq!(
            serde_json::to_value(auth.params()).unwrap(),
            json!({ "user": "admin", "realm": "shellyplus1pm-000000000001", "ha1": "SECRET-HA1" })
        );
        assert!(!format!("{auth:?}").contains("SECRET"));
        assert_eq!(
            serde_json::to_value(Setup::ApOff.params()).unwrap(),
            json!({ "config": { "ap": { "enable": false } } })
        );
        assert_eq!(
            serde_json::to_value(Setup::BleRpcOff.params()).unwrap(),
            json!({ "config": { "rpc": { "enable": false } } })
        );
        assert_eq!(
            serde_json::to_value(Setup::CloudOff.params()).unwrap(),
            json!({ "config": { "enable": false } })
        );
    }
}
