//! The device's driver config (`devices[].config` in `config.json`).
//!
//! ```json
//! {
//!   "host": "192.0.2.21",
//!   "device_id": "shellyplus2pm-000000000001",
//!   "components": [
//!     { "type": "switch", "id": 0, "power": true },
//!     { "type": "switch", "id": 1, "power": true }
//!   ]
//! }
//! ```
//!
//! `components` are the device's parts VESTA shows, as the device itself
//! reported them when it was added (`Shelly.GetStatus`): the hub asks a
//! driver what a device can do before the driver has talked to it, so what
//! the device has is written down once, like a Tuya device's data points.
//! Finding the device from the panel fills them in; a hand-written entry
//! lists them (see the crate's README).

use std::collections::BTreeSet;
use std::fmt;
use std::net::Ipv4Addr;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use vesta_core::DriverError;

use crate::tls::{self, KeyPin};

/// Default time between two readings while the push channel is down.
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 5_000;
/// Never ask more often: the devices serve every request on a small chip,
/// and polling is only the fallback.
pub const MIN_POLL_INTERVAL_MS: u64 = 1_000;
pub const MAX_POLL_INTERVAL_MS: u64 = 60_000;
/// Default time the device has to answer one request.
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 3_000;
pub const MIN_REQUEST_TIMEOUT_MS: u64 = 200;
/// Stays below the Hub's 5 s command timeout.
pub const MAX_REQUEST_TIMEOUT_MS: u64 = 4_000;
/// Most components a device entry may list.
pub const MAX_COMPONENTS: usize = 16;
/// Longest password accepted (what a person can type on the panel).
pub const MAX_PASSWORD_CHARS: usize = 128;

/// One part of the device, by its Shelly component (`switch:0` is
/// `{ "type": "switch", "id": 0 }`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Component {
    /// A relay output (relays, plugs). `power`: it measures power.
    Switch {
        id: u8,
        #[serde(default, skip_serializing_if = "is_false")]
        power: bool,
    },
    /// A dimmable light output (dimmers). `power`: it measures power.
    Light {
        id: u8,
        #[serde(default, skip_serializing_if = "is_false")]
        power: bool,
    },
    /// A motor for blinds and shutters. `position`: it was calibrated, so
    /// it reports and goes to positions (`pos_control` in its status).
    Cover {
        id: u8,
        #[serde(default, skip_serializing_if = "is_false")]
        position: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        power: bool,
    },
    /// A three-phase energy meter (`em`), with its counters (`emdata`).
    Em { id: u8 },
    /// One channel of an energy meter (`em1`), with its counters
    /// (`em1data`).
    Em1 { id: u8 },
    /// A power meter (`pm1`).
    Pm1 { id: u8 },
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

impl Component {
    /// The component's key in the device's status (`switch:0`).
    pub fn key(self) -> String {
        format!("{}:{}", self.kind(), self.id())
    }

    /// The Shelly component type (`switch`).
    pub const fn kind(self) -> &'static str {
        match self {
            Self::Switch { .. } => "switch",
            Self::Light { .. } => "light",
            Self::Cover { .. } => "cover",
            Self::Em { .. } => "em",
            Self::Em1 { .. } => "em1",
            Self::Pm1 { .. } => "pm1",
        }
    }

    pub const fn id(self) -> u8 {
        match self {
            Self::Switch { id, .. }
            | Self::Light { id, .. }
            | Self::Cover { id, .. }
            | Self::Em { id }
            | Self::Em1 { id }
            | Self::Pm1 { id } => id,
        }
    }

    /// Where its energy counters are, for the meters that keep them apart.
    pub fn counters_key(self) -> Option<String> {
        match self {
            Self::Em { id } => Some(format!("emdata:{id}")),
            Self::Em1 { id } => Some(format!("em1data:{id}")),
            _ => None,
        }
    }
}

/// The device's own password (set in the Shelly app). A secret: it is never
/// logged, never in an error, and never leaves the Hub.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Password(String);

impl Password {
    pub fn new(password: impl Into<String>) -> Self {
        Self(password.into())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<hidden>")
    }
}

/// A device that asked for HTTPS when it was added: where it serves it, and
/// its key. Every request then goes there, and only to that key; plain HTTP
/// is never used for it again (`crate::tls`). Not a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Https {
    /// The SHA-256 of its certificate's public key, in base64.
    pub public_key_sha256: KeyPin,
    /// Its HTTPS port. Default 443.
    #[serde(
        default = "default_https_port",
        skip_serializing_if = "is_default_https_port"
    )]
    pub port: u16,
}

const fn default_https_port() -> u16 {
    tls::DEFAULT_PORT
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_default_https_port(port: &u16) -> bool {
    *port == tls::DEFAULT_PORT
}

impl Https {
    /// At `port` (443 is the default), with the key `public_key_sha256`.
    pub fn new(public_key_sha256: KeyPin, port: u16) -> Self {
        Self {
            public_key_sha256,
            port,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellyConfig {
    /// The device's address on the home network: an IPv4 address or a host
    /// name, optionally with `:port` (default 80). No scheme, no path.
    pub host: String,
    /// The device's own id (`shellyplus1pm-…`, as in its app and in every
    /// answer it sends). Optional: learnt from the first answer. With it,
    /// only this device is ever controlled, even if another one takes its
    /// address, and VESTA can find it again when its address changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// The device's password, when it has one (the Shelly app's "restrict
    /// access"). The user name is always `admin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Password>,
    /// The device asked for HTTPS when it was added (factory firmware 2.0.0
    /// and later): its port and the key it showed. With it, only HTTPS to
    /// that key; without it, plain HTTP, as for every device before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https: Option<Https>,
    /// The parts VESTA shows.
    pub components: Vec<Component>,
    /// Monitoring only: VESTA reads the device but never sends it a
    /// command. Every control is hidden and commands are refused.
    #[serde(default, skip_serializing_if = "is_false")]
    pub read_only: bool,
    /// Listen to the device's push channel (its WebSocket), so changes show
    /// at once. Without it, or while it is down, the device is read every
    /// `poll_interval_ms`. Default `true`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub push: bool,
    #[serde(
        default = "default_poll_interval_ms",
        skip_serializing_if = "is_default_poll"
    )]
    pub poll_interval_ms: u64,
    #[serde(
        default = "default_request_timeout_ms",
        skip_serializing_if = "is_default_timeout"
    )]
    pub request_timeout_ms: u64,
    /// When the device stops answering for a while, look for it (by its
    /// id) on the home network and follow it to its new address. Default
    /// `true`; needs `device_id`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub rediscover: bool,
    /// Set up by VESTA and saved with its password, which the device has
    /// not been given yet (`docs/architecture/new-devices.md`, step 11):
    /// until then the device asks for none, and anything on the home
    /// network can switch it. Not a secret. Cleared once it is protected.
    #[serde(default, skip_serializing_if = "is_false")]
    pub protection_pending: bool,
}

impl fmt::Debug for ShellyConfig {
    /// Without the password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShellyConfig")
            .field("host", &self.host)
            .field("device_id", &self.device_id)
            .field("password", &self.password.as_ref().map(|_| "<hidden>"))
            .field("https", &self.https)
            .field("components", &self.components)
            .field("read_only", &self.read_only)
            .field("push", &self.push)
            .field("poll_interval_ms", &self.poll_interval_ms)
            .field("request_timeout_ms", &self.request_timeout_ms)
            .field("rediscover", &self.rediscover)
            .field("protection_pending", &self.protection_pending)
            .finish()
    }
}

const fn default_true() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_true(value: &bool) -> bool {
    *value
}

const fn default_poll_interval_ms() -> u64 {
    DEFAULT_POLL_INTERVAL_MS
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_default_poll(value: &u64) -> bool {
    *value == DEFAULT_POLL_INTERVAL_MS
}

const fn default_request_timeout_ms() -> u64 {
    DEFAULT_REQUEST_TIMEOUT_MS
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_default_timeout(value: &u64) -> bool {
    *value == DEFAULT_REQUEST_TIMEOUT_MS
}

/// Whether `id` looks like a Shelly device id (`shellyplus1pm-000000000001`):
/// lowercase letters, digits and dashes.
pub(crate) fn valid_device_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl ShellyConfig {
    /// A device at `host` with these parts, everything else as default.
    pub fn new(host: impl Into<String>, components: Vec<Component>) -> Self {
        Self {
            host: host.into(),
            device_id: None,
            password: None,
            https: None,
            components,
            read_only: false,
            push: true,
            poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
            request_timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS,
            rediscover: true,
            protection_pending: false,
        }
    }

    /// Parses and validates the driver config JSON. Errors never quote the
    /// password.
    pub fn from_value(value: &serde_json::Value) -> Result<Self, DriverError> {
        let config = Self::deserialize(value).map_err(|e| {
            // serde quotes offending values; only where it failed is kept
            // when a password is involved.
            let message = e.to_string();
            if value.get("password").is_some() {
                DriverError::InvalidConfig("not a valid Shelly device entry".to_owned())
            } else {
                DriverError::InvalidConfig(message)
            }
        })?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), DriverError> {
        let invalid = |reason: String| Err(DriverError::InvalidConfig(reason));
        Address::parse(&self.host)?;
        if self.components.is_empty() {
            return invalid("components: list at least one part of the device".to_owned());
        }
        if self.components.len() > MAX_COMPONENTS {
            return invalid(format!("components: at most {MAX_COMPONENTS}"));
        }
        let mut keys = BTreeSet::new();
        for component in &self.components {
            if !keys.insert(component.key()) {
                return invalid(format!("components: {} is listed twice", component.key()));
            }
        }
        if self.read_only
            && self
                .components
                .iter()
                .any(|component| matches!(component, Component::Cover { .. }))
        {
            // A cover's buttons cannot be hidden yet: watching one only
            // would show buttons that never work.
            return invalid("read_only: a device with a cover cannot be watched only".to_owned());
        }
        if self
            .device_id
            .as_deref()
            .is_some_and(|id| !valid_device_id(id))
        {
            return invalid("device_id must be the device's id, such as shellyplus1-…".to_owned());
        }
        // Never quote the password.
        if self.password.as_ref().is_some_and(|password| {
            let password = password.expose();
            password.is_empty()
                || password.chars().count() > MAX_PASSWORD_CHARS
                || password.chars().any(char::is_control)
        }) {
            return invalid("password must be the one set for the device".to_owned());
        }
        if self.https.is_some_and(|https| https.port == 0) {
            return invalid("https.port must be a number from 1 to 65535".to_owned());
        }
        if !(MIN_POLL_INTERVAL_MS..=MAX_POLL_INTERVAL_MS).contains(&self.poll_interval_ms) {
            return invalid(format!(
                "poll_interval_ms must be between {MIN_POLL_INTERVAL_MS} and {MAX_POLL_INTERVAL_MS}"
            ));
        }
        if !(MIN_REQUEST_TIMEOUT_MS..=MAX_REQUEST_TIMEOUT_MS).contains(&self.request_timeout_ms) {
            return invalid(format!(
                "request_timeout_ms must be between {MIN_REQUEST_TIMEOUT_MS} and {MAX_REQUEST_TIMEOUT_MS}"
            ));
        }
        Ok(())
    }

    pub(crate) fn address(&self) -> Result<Address, DriverError> {
        Address::parse(&self.host)
    }

    /// How the device is reached: its address, over HTTPS to its key when
    /// it has one (the driver, and pairing a Bluetooth sensor through it).
    pub(crate) fn route(&self) -> Result<Route, DriverError> {
        Ok(Route {
            address: self.address()?,
            https: self.https,
        })
    }

    pub(crate) fn poll_interval(&self) -> Duration {
        Duration::from_millis(self.poll_interval_ms)
    }

    pub(crate) fn request_timeout(&self) -> Duration {
        Duration::from_millis(self.request_timeout_ms)
    }
}

/// Where the device is: `host[:port]`, split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Address {
    pub host: String,
    pub port: u16,
}

impl Address {
    pub(crate) const DEFAULT_PORT: u16 = 80;

    /// Parses `host` or `host:port`. Only plain host names and IPv4
    /// addresses: nothing that could turn the URL into something else.
    pub(crate) fn parse(raw: &str) -> Result<Self, DriverError> {
        let invalid = |reason: &str| Err(DriverError::InvalidConfig(format!("host: {reason}")));
        let raw = raw.trim();
        let (host, port) = match raw.rsplit_once(':') {
            Some((host, port)) => match port.parse::<u16>() {
                Ok(port) if port > 0 => (host, port),
                _ => return invalid("the port must be a number from 1 to 65535"),
            },
            None => (raw, Self::DEFAULT_PORT),
        };
        if host.is_empty() || host.len() > 253 {
            return invalid("must be an address such as 192.168.1.20");
        }
        let allowed = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '-';
        if !host.chars().all(allowed) || host.starts_with(['.', '-']) || host.ends_with('-') {
            return invalid("only an address or a host name, without http:// or a path");
        }
        Ok(Self {
            host: host.to_owned(),
            port,
        })
    }

    pub(crate) fn from_ip(ip: Ipv4Addr, port: u16) -> Self {
        Self {
            host: ip.to_string(),
            port,
        }
    }

    /// `http://host[:port]` + `path`.
    pub(crate) fn url(&self, scheme: &str, path: &str) -> String {
        if self.port == Self::DEFAULT_PORT {
            format!("{scheme}://{}{path}", self.host)
        } else {
            format!("{scheme}://{}:{}{path}", self.host, self.port)
        }
    }
}

/// How a device is reached: plain HTTP at its address, or HTTPS at the same
/// host, to its pinned key only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Route {
    pub address: Address,
    pub https: Option<Https>,
}

impl Route {
    /// Plain HTTP at `address` (a device not met yet, or one that never
    /// asked for HTTPS).
    pub(crate) fn plain(address: Address) -> Self {
        Self {
            address,
            https: None,
        }
    }

    /// `http://host[:port]path`, or `https://host[:port]path` (and `ws`,
    /// `wss` when `websocket`).
    pub(crate) fn url(&self, path: &str, websocket: bool) -> String {
        match (&self.https, websocket) {
            (None, false) => self.address.url("http", path),
            (None, true) => self.address.url("ws", path),
            (Some(https), websocket) => {
                let scheme = if websocket { "wss" } else { "https" };
                if https.port == tls::DEFAULT_PORT {
                    format!("{scheme}://{}{path}", self.address.host)
                } else {
                    format!("{scheme}://{}:{}{path}", self.address.host, https.port)
                }
            }
        }
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.port == Self::DEFAULT_PORT {
            f.write_str(&self.host)
        } else {
            write!(f, "{}:{}", self.host, self.port)
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn defaults() {
        let config = ShellyConfig::from_value(&json!({
            "host": "192.0.2.21",
            "components": [{ "type": "switch", "id": 0 }]
        }))
        .unwrap();
        assert_eq!(config.poll_interval_ms, 5_000);
        assert_eq!(config.request_timeout_ms, 3_000);
        assert!(config.push && config.rediscover && !config.read_only);
        assert_eq!(config.device_id, None);
        assert_eq!(config.password, None);
        assert_eq!(
            config.components,
            [Component::Switch {
                id: 0,
                power: false
            }]
        );
        assert_eq!(
            config.address().unwrap().url("http", "/rpc"),
            "http://192.0.2.21/rpc"
        );
        // Written back as it was given: defaults are left out.
        assert_eq!(
            serde_json::to_value(&config).unwrap(),
            json!({ "host": "192.0.2.21", "components": [{ "type": "switch", "id": 0 }] })
        );
    }

    #[test]
    fn every_kind_of_part() {
        let config = ShellyConfig::from_value(&json!({
            "host": "shelly.local:8080",
            "device_id": "shellypro3em-000000000001",
            "components": [
                { "type": "switch", "id": 0, "power": true },
                { "type": "light", "id": 1 },
                { "type": "cover", "id": 0, "position": true, "power": true },
                { "type": "em", "id": 0 },
                { "type": "em1", "id": 2 },
                { "type": "pm1", "id": 0 }
            ],
            "push": false,
            "poll_interval_ms": 2000,
            "request_timeout_ms": 1500,
            "rediscover": false
        }))
        .unwrap();
        let keys: Vec<String> = config.components.iter().map(|c| c.key()).collect();
        assert_eq!(
            keys,
            ["switch:0", "light:1", "cover:0", "em:0", "em1:2", "pm1:0"]
        );
        assert_eq!(
            config.components[3].counters_key().as_deref(),
            Some("emdata:0")
        );
        assert_eq!(
            config.components[4].counters_key().as_deref(),
            Some("em1data:2")
        );
        assert_eq!(config.components[0].counters_key(), None);
        let address = config.address().unwrap();
        assert_eq!(address.port, 8080);
        assert_eq!(address.url("ws", "/rpc"), "ws://shelly.local:8080/rpc");
        assert_eq!(address.to_string(), "shelly.local:8080");
        assert!(!config.push && !config.rediscover);

        // Watched only: fine for relays, lights and meters.
        let watched = ShellyConfig::from_value(&json!({
            "host": "192.0.2.21",
            "components": [{ "type": "switch", "id": 0 }, { "type": "em", "id": 0 }],
            "read_only": true
        }))
        .unwrap();
        assert!(watched.read_only);
    }

    #[test]
    fn the_password_is_a_secret() {
        let config = ShellyConfig::from_value(&json!({
            "host": "192.0.2.21",
            "password": "S3CRET pass",
            "components": [{ "type": "switch", "id": 0 }]
        }))
        .unwrap();
        let debug = format!("{config:?}");
        assert!(!debug.contains("S3CRET"), "{debug}");
        assert!(debug.contains("<hidden>"));
        assert_eq!(
            format!("{:?}", config.password.as_ref().unwrap()),
            "<hidden>"
        );
        // Errors never quote it, whatever is wrong.
        for bad in [
            json!({ "host": "192.0.2.21", "password": "S3CRET\u{7}",
                    "components": [{ "type": "switch", "id": 0 }] }),
            json!({ "host": "192.0.2.21", "password": "S3CRET", "components": "nope" }),
            json!({ "host": "192.0.2.21", "password": ["S3CRET"],
                    "components": [{ "type": "switch", "id": 0 }] }),
        ] {
            let error = ShellyConfig::from_value(&bad).unwrap_err().to_string();
            assert!(!error.contains("S3CRET"), "{error}");
        }
    }

    /// The pin of a key, as an entry holds it (32 bytes of 0x2a).
    const PIN: &str = "KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio=";

    #[test]
    fn a_device_that_asked_for_https() {
        let config = ShellyConfig::from_value(&json!({
            "host": "192.0.2.21",
            "device_id": "shelly1pmg4-000000000001",
            "https": { "public_key_sha256": PIN },
            "components": [{ "type": "switch", "id": 0 }]
        }))
        .unwrap();
        let https = config.https.unwrap();
        assert_eq!(https.port, 443);
        assert_eq!(https.public_key_sha256.to_base64(), PIN);
        let route = config.route().unwrap();
        assert_eq!(route.url("/rpc", false), "https://192.0.2.21/rpc");
        assert_eq!(route.url("/rpc", true), "wss://192.0.2.21/rpc");
        // Written back the same way, the default port left out.
        let written = serde_json::to_value(&config).unwrap();
        assert_eq!(written["https"], json!({ "public_key_sha256": PIN }));

        let mut elsewhere = config.clone();
        elsewhere.https = Some(Https::new(https.public_key_sha256, 8443));
        elsewhere.host = "192.0.2.21:8080".to_owned();
        let route = elsewhere.route().unwrap();
        assert_eq!(route.url("/rpc", false), "https://192.0.2.21:8443/rpc");
        assert_eq!(route.url("/rpc", true), "wss://192.0.2.21:8443/rpc");
        assert_eq!(
            serde_json::to_value(&elsewhere).unwrap()["https"],
            json!({ "public_key_sha256": PIN, "port": 8443 })
        );

        // Without it: plain HTTP, as always.
        let mut plain = config;
        plain.https = None;
        let route = plain.route().unwrap();
        assert_eq!(route.url("/rpc", false), "http://192.0.2.21/rpc");
        assert_eq!(route.url("/rpc", true), "ws://192.0.2.21/rpc");
        assert!(serde_json::to_value(&plain).unwrap().get("https").is_none());
    }

    #[test]
    fn rejects_bad_configs() {
        let switch = json!([{ "type": "switch", "id": 0 }]);
        for bad in [
            json!({}),
            json!({ "host": "192.0.2.21" }),
            json!({ "host": "192.0.2.21", "components": [] }),
            json!({ "host": "http://192.0.2.21", "components": switch }),
            json!({ "host": "192.0.2.21/rpc", "components": switch }),
            json!({ "host": "192.0.2.21:0", "components": switch }),
            json!({ "host": "user@192.0.2.21", "components": switch }),
            json!({ "host": "192.0.2.21", "components": [{ "type": "input", "id": 0 }] }),
            json!({ "host": "192.0.2.21", "components": [{ "type": "switch", "id": 0, "colour": true }] }),
            json!({ "host": "192.0.2.21", "components": [{ "type": "switch", "id": 300 }] }),
            json!({ "host": "192.0.2.21",
                    "components": [{ "type": "switch", "id": 0 }, { "type": "switch", "id": 0, "power": true }] }),
            json!({ "host": "192.0.2.21", "components": switch, "device_id": "Shelly Plus 1" }),
            json!({ "host": "192.0.2.21", "components": switch, "password": "" }),
            json!({ "host": "192.0.2.21", "components": switch, "password": "x".repeat(129) }),
            json!({ "host": "192.0.2.21", "components": switch, "poll_interval_ms": 10 }),
            json!({ "host": "192.0.2.21", "components": switch, "request_timeout_ms": 9_000 }),
            json!({ "host": "192.0.2.21", "components": switch, "local_key": "x" }),
            json!({ "host": "192.0.2.21", "components": [{ "type": "cover", "id": 0 }], "read_only": true }),
            json!({ "host": "192.0.2.21", "components": switch, "https": {} }),
            json!({ "host": "192.0.2.21", "components": switch, "https": { "public_key_sha256": "AAAA" } }),
            json!({ "host": "192.0.2.21", "components": switch,
                    "https": { "public_key_sha256": PIN, "port": 0 } }),
            json!({ "host": "192.0.2.21", "components": switch,
                    "https": { "public_key_sha256": PIN, "verify": false } }),
            json!("192.0.2.21"),
        ] {
            assert!(
                matches!(
                    ShellyConfig::from_value(&bad),
                    Err(DriverError::InvalidConfig(_))
                ),
                "{bad} should be rejected"
            );
        }
        let many: Vec<_> = (0..=16)
            .map(|id| json!({ "type": "switch", "id": id }))
            .collect();
        assert!(
            ShellyConfig::from_value(&json!({ "host": "192.0.2.21", "components": many })).is_err()
        );
    }
}
