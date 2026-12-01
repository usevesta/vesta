//! The device's RPC protocol (JSON-RPC 2.0 frames) and the **closed list**
//! of requests VESTA ever sends.
//!
//! Sources, Shelly's Gen2+ API documentation:
//! - "RPC Protocol" (<https://shelly-api-docs.shelly.cloud/gen2/General/RPCProtocol>):
//!   request frames `{ id, src, method, params }`, response frames
//!   `{ id, src, dst, result | error }`, notification frames
//!   `{ src, dst, method, params }`.
//! - "RPC Channels" (<https://shelly-api-docs.shelly.cloud/gen2/General/RPCChannels>):
//!   `POST /rpc` with the whole frame as the body; the WebSocket at
//!   `ws://<device>/rpc`.
//! - The pages of the `Shelly`, `Switch`, `Light` and `Cover` components
//!   (`Shelly.GetComponents` for the Bluetooth sensors a device hears)
//!   (<https://shelly-api-docs.shelly.cloud/gen2/ComponentsAndServices/Shelly>, `…/Switch`,
//!   `…/Light`, `…/Cover`) for each method and its parameters.
//!
//! The per-method examples of those pages show the answer's payload under
//! `params` (`{"id":1,"src":"…","params":{"was_on":false}}`), the protocol
//! page and the HTTP example under `result`. Both are read here.
//!
//! Nothing outside [`Request`] is ever sent: no configuration
//! (`*.SetConfig`), no safety setting (power limits, calibration,
//! protections), no `Shelly.Reboot`, `Shelly.Update`, `Shelly.FactoryReset`
//! or `Shelly.SetAuth` (AGENTS.md rule 7). A test asserts the list.
//!
//! Four requests change a device's own settings, all to pair a Bluetooth
//! sensor with it when the household asks from the panel
//! ([`Request::pairs`], sent only by `blu::pairing`, a test checks it):
//! `BTHome.StartDeviceDiscovery`, `BTHome.AddDevice`, `BTHome.AddSensor`,
//! and `BTHome.DeleteDevice` to undo an add of its own that stopped
//! halfway. Sources: "Dynamic Components → BTHome" and its `BTHomeDevice`
//! page (<https://shelly-api-docs.shelly.cloud/gen2/DynamicComponents/BTHome/>).

use serde_json::{Map, Value, json};
use vesta_core::DriverError;

use crate::blu::pairing::Pairs;

/// Every request VESTA sends to a Shelly device.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Request {
    /// Who the device is: id, model, generation, whether it has a
    /// password. Answered without the password (documented).
    GetDeviceInfo,
    /// The status of every component.
    GetStatus,
    /// The names of the device and its parts, read once when it is found.
    GetConfig,
    /// Its dynamic components with their settings, from `offset`: which
    /// Bluetooth sensor each `bthomedevice` and `bthomesensor` component
    /// is (`Shelly.GetComponents { dynamic_only, include: ["config"] }`).
    /// Read when the device is found and when its settings change.
    GetComponents { offset: u16 },
    /// `Switch.Set { id, on }`.
    SwitchSet { id: u8, on: bool },
    /// `Switch.Toggle { id }`.
    SwitchToggle { id: u8 },
    /// `Light.Set { id, on?, brightness?, transition_duration? }`.
    LightSet {
        id: u8,
        on: Option<bool>,
        brightness: Option<u8>,
        /// Seconds.
        transition_s: Option<f64>,
    },
    /// `Light.Toggle { id }`.
    LightToggle { id: u8 },
    /// `Cover.Open { id }`: fully open (the device stops at its own limits).
    CoverOpen { id: u8 },
    /// `Cover.Close { id }`.
    CoverClose { id: u8 },
    /// `Cover.Stop { id }`.
    CoverStop { id: u8 },
    /// `Cover.GoToPosition { id, pos }`: only on a calibrated cover.
    CoverGoToPosition { id: u8, pos: u8 },
    /// `BTHome.StartDeviceDiscovery { duration }`: the device looks for
    /// Bluetooth sensors nearby for `duration_s` seconds and tells each one
    /// it hears (`device_discovered`) on the push channel. Only when the
    /// household asks to add a new sensor.
    BluDiscover { duration_s: u8, by: Pairs },
    /// `BTHome.AddDevice { config: { addr } }`: pairs the sensor `addr`
    /// with the device (a new `bthomedevice` component). Only for a sensor
    /// the household chose.
    BluAddDevice { addr: [u8; 6], by: Pairs },
    /// `BTHomeDevice.GetKnownObjects { id }`: which values a paired sensor
    /// has sent so far (reads only).
    BluKnownObjects { id: u16 },
    /// `BTHome.AddSensor { config: { addr, obj_id, idx } }`: one value of a
    /// paired sensor that VESTA shows (open or closed, movement,
    /// temperature, humidity), so the device reports it.
    BluAddSensor {
        addr: [u8; 6],
        obj_id: u8,
        idx: u8,
        by: Pairs,
    },
    /// `BTHome.DeleteDevice { id }`: undoes a pairing of VESTA's own that
    /// stopped before the sensor could report anything, so no sensor is
    /// left that nobody can see. Never for a sensor VESTA did not add in
    /// the same pairing.
    BluDeleteDevice { id: u16, by: Pairs },
}

/// `aa:bb:cc:dd:ee:ff`.
fn addr_text(addr: [u8; 6]) -> String {
    addr.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

impl Request {
    /// The method names of the closed list, in order.
    #[cfg(test)]
    pub(crate) const METHODS: [&'static str; 17] = [
        "Shelly.GetDeviceInfo",
        "Shelly.GetStatus",
        "Shelly.GetConfig",
        "Shelly.GetComponents",
        "Switch.Set",
        "Switch.Toggle",
        "Light.Set",
        "Light.Toggle",
        "Cover.Open",
        "Cover.Close",
        "Cover.Stop",
        "Cover.GoToPosition",
        "BTHome.StartDeviceDiscovery",
        "BTHome.AddDevice",
        "BTHomeDevice.GetKnownObjects",
        "BTHome.AddSensor",
        "BTHome.DeleteDevice",
    ];

    pub(crate) const fn method(&self) -> &'static str {
        match self {
            Self::GetDeviceInfo => "Shelly.GetDeviceInfo",
            Self::GetStatus => "Shelly.GetStatus",
            Self::GetConfig => "Shelly.GetConfig",
            Self::GetComponents { .. } => "Shelly.GetComponents",
            Self::SwitchSet { .. } => "Switch.Set",
            Self::SwitchToggle { .. } => "Switch.Toggle",
            Self::LightSet { .. } => "Light.Set",
            Self::LightToggle { .. } => "Light.Toggle",
            Self::CoverOpen { .. } => "Cover.Open",
            Self::CoverClose { .. } => "Cover.Close",
            Self::CoverStop { .. } => "Cover.Stop",
            Self::CoverGoToPosition { .. } => "Cover.GoToPosition",
            Self::BluDiscover { .. } => "BTHome.StartDeviceDiscovery",
            Self::BluAddDevice { .. } => "BTHome.AddDevice",
            Self::BluKnownObjects { .. } => "BTHomeDevice.GetKnownObjects",
            Self::BluAddSensor { .. } => "BTHome.AddSensor",
            Self::BluDeleteDevice { .. } => "BTHome.DeleteDevice",
        }
    }

    /// Whether it is one of the four that change a device's own settings
    /// to pair a Bluetooth sensor (sent only when the household asks).
    #[cfg(test)]
    pub(crate) const fn pairs(&self) -> bool {
        matches!(
            self,
            Self::BluDiscover { .. }
                | Self::BluAddDevice { .. }
                | Self::BluAddSensor { .. }
                | Self::BluDeleteDevice { .. }
        )
    }

    /// Whether it changes something on the device (an everyday command).
    #[cfg(test)]
    pub(crate) const fn is_command(&self) -> bool {
        !matches!(
            self,
            Self::GetDeviceInfo
                | Self::GetStatus
                | Self::GetConfig
                | Self::GetComponents { .. }
                | Self::BluKnownObjects { .. }
        )
    }

    pub(crate) fn params(&self) -> Option<Value> {
        match *self {
            Self::GetDeviceInfo | Self::GetStatus | Self::GetConfig => None,
            Self::GetComponents { offset } => Some(json!({
                "offset": offset,
                "include": ["config"],
                "dynamic_only": true,
            })),
            Self::SwitchSet { id, on } => Some(json!({ "id": id, "on": on })),
            Self::SwitchToggle { id }
            | Self::LightToggle { id }
            | Self::CoverOpen { id }
            | Self::CoverClose { id }
            | Self::CoverStop { id } => Some(json!({ "id": id })),
            Self::LightSet {
                id,
                on,
                brightness,
                transition_s,
            } => {
                let mut params = Map::new();
                params.insert("id".to_owned(), id.into());
                if let Some(on) = on {
                    params.insert("on".to_owned(), on.into());
                }
                if let Some(brightness) = brightness {
                    params.insert("brightness".to_owned(), brightness.into());
                }
                if let Some(seconds) = transition_s {
                    params.insert("transition_duration".to_owned(), seconds.into());
                }
                Some(Value::Object(params))
            }
            Self::CoverGoToPosition { id, pos } => Some(json!({ "id": id, "pos": pos })),
            Self::BluDiscover { duration_s, .. } => Some(json!({ "duration": duration_s })),
            Self::BluAddDevice { addr, .. } => {
                Some(json!({ "config": { "addr": addr_text(addr) } }))
            }
            Self::BluKnownObjects { id } | Self::BluDeleteDevice { id, .. } => {
                Some(json!({ "id": id }))
            }
            Self::BluAddSensor {
                addr, obj_id, idx, ..
            } => Some(json!({
                "config": { "addr": addr_text(addr), "obj_id": obj_id, "idx": idx }
            })),
        }
    }

    /// The request frame.
    pub(crate) fn frame(&self, id: u64, src: &str) -> Map<String, Value> {
        let mut frame = Map::new();
        frame.insert("jsonrpc".to_owned(), "2.0".into());
        frame.insert("id".to_owned(), id.into());
        frame.insert("src".to_owned(), src.into());
        frame.insert("method".to_owned(), self.method().into());
        if let Some(params) = self.params() {
            frame.insert("params".to_owned(), params);
        }
        frame
    }
}

/// A successful answer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Answer {
    /// Who answered: the device's id.
    pub src: Option<String>,
    pub result: Value,
}

/// Why a request did not work. Never holds the password; messages are for
/// the Hub's log only.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub(crate) enum Failure {
    #[error("the device did not answer in time")]
    Timeout,
    #[error("the device cannot be reached")]
    Unreachable,
    #[error("the device has a password and none is set")]
    NeedsPassword,
    #[error("the device did not accept the password")]
    WrongPassword,
    #[error("the device is slowing down attempts (too many requests or wrong passwords)")]
    Throttled,
    #[error("the device refused the request (code {code}: {message})")]
    Refused { code: i64, message: String },
    /// It answered plain HTTP with a redirect to HTTPS (factory firmware
    /// 2.0.0 and later, `crate::tls`). Never followed.
    #[error(
        "the device asks for a secure connection and the home has no key noted for it: remove it from the home and add it again from the panel"
    )]
    AsksForHttps { port: u16 },
    /// Its secure connection showed another key than the pinned one.
    #[error(
        "the device's secure connection shows another key than the one noted when it was added, so it is not used: if it was reset or given a new certificate on purpose, remove it from the home and add it again from the panel"
    )]
    KeyChanged,
    #[error("{0}")]
    Protocol(String),
}

impl From<Failure> for DriverError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Timeout => Self::Timeout,
            Failure::Unreachable => Self::Offline,
            other => Self::Protocol(other.to_string()),
        }
    }
}

/// An error object: `{ "code": -105, "message": "Bad id=12" }`.
fn error_of(error: &Value) -> Failure {
    let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
    let message: String = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(200)
        .collect();
    Failure::Refused { code, message }
}

/// Reads a response frame. `401` error frames (WebSocket) are left to the
/// caller, which answers the challenge.
pub(crate) fn answer_of(frame: &Value) -> Result<Answer, Failure> {
    let src = frame.get("src").and_then(Value::as_str).map(str::to_owned);
    if let Some(error) = frame.get("error") {
        return Err(error_of(error));
    }
    let result = frame
        .get("result")
        .or_else(|| frame.get("params"))
        .cloned()
        .unwrap_or(Value::Null);
    Ok(Answer { src, result })
}

/// The id of a response frame, if it is one (notifications have none).
pub(crate) fn frame_id(frame: &Value) -> Option<u64> {
    frame.get("id").and_then(Value::as_u64)
}

/// A WebSocket error frame asking for the password: its challenge text.
pub(crate) fn auth_challenge(frame: &Value) -> Option<&str> {
    let error = frame.get("error")?;
    (error.get("code").and_then(Value::as_i64) == Some(401))
        .then(|| error.get("message").and_then(Value::as_str))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every request there is. A new one must be added here on purpose,
    /// and none may write settings, reboot or update the device.
    fn every_request() -> Vec<Request> {
        vec![
            Request::GetDeviceInfo,
            Request::GetStatus,
            Request::GetConfig,
            Request::GetComponents { offset: 0 },
            Request::SwitchSet { id: 0, on: true },
            Request::SwitchToggle { id: 0 },
            Request::LightSet {
                id: 0,
                on: Some(true),
                brightness: Some(50),
                transition_s: Some(20.0),
            },
            Request::LightToggle { id: 0 },
            Request::CoverOpen { id: 0 },
            Request::CoverClose { id: 0 },
            Request::CoverStop { id: 0 },
            Request::CoverGoToPosition { id: 0, pos: 50 },
            Request::BluDiscover {
                duration_s: 30,
                by: Pairs::TEST,
            },
            Request::BluAddDevice {
                addr: [0, 0, 0x5e, 0, 0x53, 1],
                by: Pairs::TEST,
            },
            Request::BluKnownObjects { id: 200 },
            Request::BluAddSensor {
                addr: [0, 0, 0x5e, 0, 0x53, 1],
                obj_id: 45,
                idx: 0,
                by: Pairs::TEST,
            },
            Request::BluDeleteDevice {
                id: 200,
                by: Pairs::TEST,
            },
        ]
    }

    #[test]
    fn the_closed_list() {
        let methods: Vec<&str> = every_request().iter().map(Request::method).collect();
        assert_eq!(methods, Request::METHODS);
        for method in Request::METHODS {
            for forbidden in [
                "SetConfig",
                "SetAuth",
                "Reboot",
                "Update",
                "FactoryReset",
                "Calibrate",
                "ResetCounters",
                "Script",
                "Webhook",
                "Schedule",
                "KVS",
                "SetProfile",
            ] {
                assert!(!method.contains(forbidden), "{method}");
            }
        }
        let commands: Vec<&str> = every_request()
            .iter()
            .filter(|request| request.is_command())
            .map(Request::method)
            .collect();
        assert_eq!(
            commands,
            [
                "Switch.Set",
                "Switch.Toggle",
                "Light.Set",
                "Light.Toggle",
                "Cover.Open",
                "Cover.Close",
                "Cover.Stop",
                "Cover.GoToPosition",
                "BTHome.StartDeviceDiscovery",
                "BTHome.AddDevice",
                "BTHome.AddSensor",
                "BTHome.DeleteDevice"
            ]
        );
        // The only ones that change a device's own settings: pairing a
        // Bluetooth sensor.
        let pairing: Vec<&str> = every_request()
            .iter()
            .filter(|request| request.pairs())
            .map(Request::method)
            .collect();
        assert_eq!(
            pairing,
            [
                "BTHome.StartDeviceDiscovery",
                "BTHome.AddDevice",
                "BTHome.AddSensor",
                "BTHome.DeleteDevice"
            ]
        );
    }

    /// Only the panel's pairing (`blu/pairing.rs`) builds a request that
    /// pairs. The compiler enforces it (they carry `Pairs`, which only that
    /// module can make); this also catches one named elsewhere by mistake.
    #[test]
    fn only_the_pairing_flow_pairs() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![src.clone()];
        let mut checked = 0;
        while let Some(path) = files.pop() {
            if path.is_dir() {
                for entry in std::fs::read_dir(&path).unwrap() {
                    files.push(entry.unwrap().path());
                }
                continue;
            }
            let name = path
                .strip_prefix(&src)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if !name.ends_with(".rs") || name == "rpc.rs" || name == "blu/pairing.rs" {
                continue;
            }
            checked += 1;
            let text = std::fs::read_to_string(&path).unwrap();
            for variant in [
                "BluDiscover",
                "BluAddDevice",
                "BluAddSensor",
                "BluDeleteDevice",
            ] {
                assert!(
                    !text.contains(&format!("Request::{variant}")),
                    "{name} builds {variant}"
                );
            }
        }
        assert!(checked >= 10, "the sources were read");
    }

    /// The frames of the documentation's BTHome examples.
    #[test]
    fn pairing_frames_like_the_documented_ones() {
        let addr = [0x00, 0x00, 0x5e, 0x00, 0x53, 0x2a];
        assert_eq!(
            Request::BluDiscover {
                duration_s: 25,
                by: Pairs::TEST
            }
            .params(),
            Some(json!({ "duration": 25 }))
        );
        assert_eq!(
            Request::BluAddDevice {
                addr,
                by: Pairs::TEST
            }
            .params(),
            Some(json!({ "config": { "addr": "00:00:5e:00:53:2a" } }))
        );
        assert_eq!(
            Request::BluAddSensor {
                addr,
                obj_id: 2,
                idx: 3,
                by: Pairs::TEST
            }
            .params(),
            Some(json!({ "config": { "addr": "00:00:5e:00:53:2a", "obj_id": 2, "idx": 3 } }))
        );
        assert_eq!(
            Request::BluDeleteDevice {
                id: 200,
                by: Pairs::TEST
            }
            .params(),
            Some(json!({ "id": 200 }))
        );
        assert_eq!(
            Request::BluKnownObjects { id: 200 }.params(),
            Some(json!({ "id": 200 }))
        );
    }

    /// The request frames of the documentation's examples ("RPC Protocol",
    /// Switch.Set, Light.Set, Cover.GoToPosition).
    #[test]
    fn frames_like_the_documented_ones() {
        let frame = Value::Object(Request::SwitchSet { id: 1, on: true }.frame(2, "user_1"));
        assert_eq!(
            frame,
            json!({ "jsonrpc": "2.0", "id": 2, "src": "user_1", "method": "Switch.Set",
                    "params": { "id": 1, "on": true } })
        );
        let light = Request::LightSet {
            id: 0,
            on: Some(true),
            brightness: Some(50),
            transition_s: Some(20.0),
        };
        assert_eq!(
            light.params(),
            Some(json!({ "id": 0, "on": true, "brightness": 50, "transition_duration": 20.0 }))
        );
        let dim = Request::LightSet {
            id: 0,
            on: None,
            brightness: Some(0),
            transition_s: None,
        };
        assert_eq!(dim.params(), Some(json!({ "id": 0, "brightness": 0 })));
        assert_eq!(
            Request::CoverGoToPosition { id: 0, pos: 50 }.params(),
            Some(json!({ "id": 0, "pos": 50 }))
        );
        let status = Value::Object(Request::GetStatus.frame(1, "vesta"));
        assert_eq!(status.get("params"), None);
        assert_eq!(status["method"], "Shelly.GetStatus");
        // "Shelly.GetComponents": paging, dynamic components only, their
        // settings.
        assert_eq!(
            Request::GetComponents { offset: 4 }.params(),
            Some(json!({ "offset": 4, "include": ["config"], "dynamic_only": true }))
        );
    }

    #[test]
    fn reads_both_documented_answer_shapes() {
        // "RPC Protocol", response frame example 1.
        let answer = answer_of(&json!({ "id": 2, "src": "shellypro4pm-000000000001",
            "dst": "user_1", "result": { "was_on": false } }))
        .unwrap();
        assert_eq!(answer.src.as_deref(), Some("shellypro4pm-000000000001"));
        assert_eq!(answer.result, json!({ "was_on": false }));
        // Switch.Set example ("Curl Response"): under `params`.
        let answer = answer_of(&json!({ "id": 1, "src": "shellypro4pm-000000000001",
            "params": { "was_on": false } }))
        .unwrap();
        assert_eq!(answer.result, json!({ "was_on": false }));
        // Light.Set example: `null`.
        let answer =
            answer_of(&json!({ "id": 1, "src": "shellypluswdus-000000000001", "params": null }))
                .unwrap();
        assert_eq!(answer.result, Value::Null);
        // "RPC Protocol", response frame example 2.
        let refused = answer_of(&json!({ "id": 1, "src": "shellypro4pm-000000000001",
            "dst": "user_1", "error": { "code": -105, "message": "Bad id=12" } }))
        .unwrap_err();
        assert_eq!(
            refused,
            Failure::Refused {
                code: -105,
                message: "Bad id=12".to_owned()
            }
        );
        assert!(matches!(
            DriverError::from(refused),
            DriverError::Protocol(_)
        ));
        assert!(matches!(
            DriverError::from(Failure::Timeout),
            DriverError::Timeout
        ));
        assert!(matches!(
            DriverError::from(Failure::Unreachable),
            DriverError::Offline
        ));
    }

    #[test]
    fn spots_a_password_challenge() {
        // "Authentication", over WebSocket.
        let frame = json!({ "id": 1, "src": "shellypro4pm-000000000001", "dst": "user_1",
            "error": { "code": 401, "message": "{\"auth_type\": \"digest\", \"nonce\": \"AAAA\", \"realm\": \"shellypro4pm-000000000001\", \"algorithm\": \"SHA-256\"}" } });
        assert!(auth_challenge(&frame).is_some());
        assert_eq!(frame_id(&frame), Some(1));
        assert_eq!(auth_challenge(&json!({ "error": { "code": -105 } })), None);
        assert_eq!(frame_id(&json!({ "method": "NotifyStatus" })), None);
    }
}
