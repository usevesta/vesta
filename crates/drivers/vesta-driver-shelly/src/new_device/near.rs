//! The near part of setting up a new Shelly, over the radio a phone lends
//! (`new-devices.md`, section 4, steps 2 to 8): who it is and whether it is
//! still waiting, whether it is as it left the factory, what the physical
//! check reads, the networks it hears, and joining one.
//!
//! **Not verified on a device** (`new-devices.md`, "Unverified"): what a
//! factory-fresh device of each model holds (a setting of the list below a
//! model ships changed would refuse every new one of it, so the probe
//! prints the whole configuration first); how a wrong password shows (here:
//! no `got ip` within 30 s); and the security values `WiFi.Scan` gives a
//! WPA3 network.

use std::net::IpAddr;
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::time::Instant;
use vesta_core::account::{AddProblem, SeenNetwork, Signal, WifiProblem, WifiSecurity};
use vesta_core::{MAX_DEVICE_NAME_CHARS, clean_name};

use super::gatt::{BleError, BleRpc};
use super::setup::Setup;

/// How long joining may take ("WiFi.GetStatus every second for up to
/// 30 s").
pub const JOIN_WAIT: Duration = Duration::from_secs(30);
const JOIN_POLL: Duration = Duration::from_secs(1);
/// Networks listed at most.
const MAX_NETWORKS: usize = 30;
/// The longest network name (IEEE 802.11: 32 bytes).
const MAX_SSID_BYTES: usize = 32;

/// Calls one set-up request over the radio.
pub async fn ask(rpc: &mut BleRpc, setup: &Setup<'_>) -> Result<Value, BleError> {
    rpc.call(setup).await
}

/// Who a device says it is (`Shelly.GetDeviceInfo`). Untrusted: the id is
/// checked for its shape, the rest only shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub id: String,
    /// As the device writes it (`A8032ABE54DC`).
    pub mac: Option<String>,
    pub app: Option<String>,
    pub generation: Option<u64>,
    /// `pending`, `confirmed`, `complete`, `locked`; absent before 1.7.5.
    pub provision: Option<String>,
    pub auth_en: bool,
}

impl Identity {
    pub fn read(info: &Value) -> Option<Self> {
        let id = info.get("id")?.as_str()?;
        let shaped = !id.is_empty()
            && id.len() <= 64
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !shaped {
            return None;
        }
        let text = |key: &str, max: usize| {
            info.get(key)
                .and_then(Value::as_str)
                .filter(|text| text.len() <= max && text.bytes().all(|b| b.is_ascii_graphic()))
                .map(str::to_owned)
        };
        Some(Self {
            id: id.to_owned(),
            mac: text("mac", 17),
            app: text("app", 32),
            generation: info.get("gen").and_then(Value::as_u64),
            provision: text("provision", 16),
            auth_en: info
                .get("auth_en")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    /// What the person sees it as before anything else is known.
    pub fn shown_as(&self) -> String {
        self.app
            .as_deref()
            .and_then(|app| clean_name(&format!("Shelly {app}"), MAX_DEVICE_NAME_CHARS))
            .unwrap_or_else(|| "Shelly".to_owned())
    }

    /// Its address as bytes, from what it reports.
    pub fn mac_bytes(&self) -> Option<[u8; 6]> {
        let mac: String = self
            .mac
            .as_deref()?
            .chars()
            .filter(char::is_ascii_hexdigit)
            .collect();
        if mac.len() != 12 {
            return None;
        }
        let mut bytes = [0u8; 6];
        for (at, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&mac[at * 2..at * 2 + 2], 16).ok()?;
        }
        Some(bytes)
    }

    /// Whether what it says hangs together: an address, an id that ends
    /// with it (Shelly's ids are `<model>-<address>`, as in the
    /// documentation's `shellypro4pm-f008d1d8b8b8`), and the address its
    /// advertisement gave, if it gave one.
    pub fn consistent(&self, advertised: Option<[u8; 6]>) -> bool {
        let Some(mac) = self.mac_bytes() else {
            return false;
        };
        let suffix: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        self.id
            .to_ascii_lowercase()
            .ends_with(&format!("-{suffix}"))
            && advertised.is_none_or(|advertised| advertised == mac)
    }

    /// The last four characters of its address, for the label check. Not a
    /// secret: the device advertises its address. What makes the label
    /// check worth anything is that no other advertisement nearby claims
    /// the same address (the flow refuses then).
    pub fn label_tail(&self) -> Option<String> {
        let mac: String = self
            .mac
            .as_deref()?
            .chars()
            .filter(char::is_ascii_hexdigit)
            .collect();
        (mac.len() >= 4).then(|| mac[mac.len() - 4..].to_ascii_uppercase())
    }

    /// Whether it is still waiting to be set up (step 2): with secure
    /// provisioning, `pending` decides; before it, a device connected to a
    /// Wi-Fi of its own is set up already, one with a Wi-Fi configured but
    /// not connected (a failed earlier try) is offered again. A password on
    /// it: someone else got there first.
    pub fn waiting(&self, wifi_status: Option<&Value>) -> Result<(), AddProblem> {
        if self.auth_en {
            return Err(AddProblem::PasswordTaken);
        }
        match self.provision.as_deref() {
            Some("pending") => Ok(()),
            Some("locked") => Err(AddProblem::StoppedWaiting),
            Some(_) => Err(AddProblem::AlreadySetUp),
            None => {
                let status = wifi_status
                    .and_then(|status| status.get("status"))
                    .and_then(Value::as_str);
                if matches!(status, Some("got ip" | "connected")) {
                    Err(AddProblem::AlreadySetUp)
                } else {
                    Ok(())
                }
            }
        }
    }
}

/// What a device holds that it would not hold as it left the factory
/// (`new-devices.md`, "As it left the factory"): names of the settings
/// found changed; empty: factory state. A field that is absent counts as
/// unchanged.
pub fn changed_from_factory(found: &Found) -> Vec<&'static str> {
    let mut changed = Vec::new();
    let on = |value: &Value, pointer: &str| {
        value.pointer(pointer).and_then(Value::as_bool) == Some(true)
    };
    let non_empty = |value: &Value, pointer: &str| match value.pointer(pointer) {
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(items)) => !items.is_empty(),
        _ => false,
    };
    let config = &found.config;
    if on(config, "/mqtt/enable") {
        changed.push("mqtt");
    }
    if on(config, "/ws/enable") {
        changed.push("ws");
    }
    if on(config, "/sys/udp_rpc/enable")
        || config
            .pointer("/sys/udp_rpc/port")
            .is_some_and(|port| !port.is_null())
    {
        changed.push("udp_rpc");
    }
    for target in ["mqtt", "websocket", "udp"] {
        if on(config, &format!("/sys/debug/{target}/enable")) {
            changed.push("debug");
            break;
        }
    }
    let wifi = &found.wifi;
    if on(wifi, "/sta1/enable") {
        changed.push("sta1");
    }
    if wifi.pointer("/ap/is_open").and_then(Value::as_bool) == Some(false) {
        changed.push("ap_password");
    }
    if on(wifi, "/ap/range_extender/enable") {
        changed.push("range_extender");
    }
    if non_empty(&found.scripts, "/scripts") {
        changed.push("script");
    }
    if non_empty(&found.webhooks, "/hooks") {
        changed.push("webhook");
    }
    if non_empty(&found.schedules, "/jobs") {
        changed.push("schedule");
    }
    if non_empty(&found.kvs, "/keys") {
        changed.push("kvs");
    }
    if on(&found.sys, "/default_config/exists") {
        changed.push("default_config");
    }
    if found
        .matter
        .as_ref()
        .and_then(|matter| matter.get("num_fabrics"))
        .and_then(Value::as_u64)
        .is_some_and(|fabrics| fabrics > 0)
    {
        changed.push("matter");
    }
    changed
}

/// What the factory-state check reads.
#[derive(Debug, Clone, Default)]
pub struct Found {
    pub config: Value,
    pub wifi: Value,
    pub scripts: Value,
    pub webhooks: Value,
    pub schedules: Value,
    pub kvs: Value,
    pub sys: Value,
    /// Only on devices with a Matter component.
    pub matter: Option<Value>,
}

/// Reads what the factory-state check needs.
pub async fn read_found(rpc: &mut BleRpc, config: Value) -> Result<Found, BleError> {
    let matter = config.get("matter").is_some();
    Ok(Found {
        wifi: ask(rpc, &Setup::WifiGetConfig).await?,
        scripts: ask(rpc, &Setup::ScriptList).await?,
        webhooks: ask(rpc, &Setup::WebhookList).await?,
        schedules: ask(rpc, &Setup::ScheduleList).await?,
        kvs: ask(rpc, &Setup::KvsList).await?,
        sys: ask(rpc, &Setup::SysGetStatus).await?,
        matter: if matter {
            Some(ask(rpc, &Setup::MatterGetStatus).await?)
        } else {
            None
        },
        config,
    })
}

/// What the physical check reads (`new-devices.md`, "Is the person
/// looking at this device?").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watch {
    /// A switch input: the wall switch wired to it.
    Input(u8),
    /// A plug's output: its button.
    Output(u8),
    /// Neither: the code on its label.
    Label,
}

impl Watch {
    /// What the check reads on a device of application `app`, decided by
    /// its model, never by what the device reports it has: a device that
    /// should have a switch input and reports none is refused (`None`),
    /// not checked by its label instead. Plugs: their button. Meters (the
    /// PM Mini, the EM family): their label. Everything else: its switch
    /// input. Which models have which is read off Shelly's pages, not yet
    /// off real devices.
    pub fn for_model(app: Option<&str>, status: &Map<String, Value>) -> Option<Self> {
        let app = app.unwrap_or("").to_ascii_lowercase();
        if app.contains("plug") {
            return status.contains_key("switch:0").then_some(Self::Output(0));
        }
        if app.contains("pmmini") || app.ends_with("em") || app.contains("emg") {
            return Some(Self::Label);
        }
        status.contains_key("input:0").then_some(Self::Input(0))
    }
}

/// One reading of what the check watches.
pub async fn sample(rpc: &mut BleRpc, watch: Watch) -> Result<Option<bool>, BleError> {
    let (setup, field) = match watch {
        Watch::Input(id) => (Setup::InputGetStatus { id }, "state"),
        Watch::Output(id) => (Setup::SwitchGetStatus { id }, "output"),
        Watch::Label => return Ok(None),
    };
    Ok(ask(rpc, &setup).await?.get(field).and_then(Value::as_bool))
}

/// A network the device hears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heard {
    pub seen: SeenNetwork,
    pub rssi: i16,
}

/// The networks of `WiFi.Scan`'s answer, strongest first, each name once.
/// `auth`: 0 open, 1 WEP, 2 WPA, 3 WPA2, 4 WPA/WPA2, 5 WPA2 Enterprise
/// (Shelly's "WiFi" page); anything else is unknown.
pub fn networks(scan: &Value) -> Vec<Heard> {
    let mut heard: Vec<Heard> = Vec::new();
    let results = scan
        .get("results")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    for result in results {
        let rssi = result
            .get("rssi")
            .and_then(Value::as_i64)
            .and_then(|rssi| i16::try_from(rssi).ok())
            .unwrap_or(i16::MIN);
        let name = result
            .get("ssid")
            .and_then(Value::as_str)
            .filter(|ssid| !ssid.is_empty() && ssid.len() <= MAX_SSID_BYTES)
            .filter(|ssid| !ssid.chars().any(char::is_control))
            .map(str::to_owned);
        let security = match result.get("auth").and_then(Value::as_u64) {
            Some(0) => WifiSecurity::Open,
            Some(1) => WifiSecurity::Old,
            Some(2..=4) => WifiSecurity::Protected,
            Some(5) => WifiSecurity::NeedsUser,
            _ => WifiSecurity::Unknown,
        };
        let signal = if rssi >= -60 {
            Signal::Good
        } else if rssi >= -75 {
            Signal::Fair
        } else {
            Signal::Weak
        };
        if let Some(name) = &name
            && let Some(known) = heard
                .iter_mut()
                .find(|h| h.seen.name.as_ref() == Some(name))
        {
            if rssi > known.rssi {
                known.rssi = rssi;
                known.seen.signal = signal;
            }
            continue;
        }
        heard.push(Heard {
            seen: SeenNetwork {
                name,
                signal,
                security,
            },
            rssi,
        });
    }
    heard.sort_by_key(|h| std::cmp::Reverse(h.rssi));
    heard.truncate(MAX_NETWORKS);
    heard
}

/// Gives the device `ssid` and its password, then waits for it to get an
/// address (`got ip`), at most `wait` ([`JOIN_WAIT`] for real devices). The
/// address it reports, as it reports it: checked by whoever uses it.
pub async fn join(
    rpc: &mut BleRpc,
    ssid: &str,
    pass: Option<&str>,
    wait: Duration,
) -> Result<IpAddr, Joined> {
    ask(rpc, &Setup::WifiJoin { ssid, pass })
        .await
        .map_err(Joined::Radio)?;
    let deadline = Instant::now() + wait;
    loop {
        tokio::time::sleep(JOIN_POLL).await;
        let status = ask(rpc, &Setup::WifiGetStatus)
            .await
            .map_err(Joined::Radio)?;
        if status.get("status").and_then(Value::as_str) == Some("got ip") {
            return status
                .get("sta_ip")
                .and_then(Value::as_str)
                .and_then(|ip| ip.parse().ok())
                .ok_or(Joined::NotJoined);
        }
        if Instant::now() >= deadline {
            return Err(Joined::NotJoined);
        }
    }
}

/// Why joining did not end with an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Joined {
    /// No address within [`JOIN_WAIT`]: a wrong password, most likely.
    NotJoined,
    Radio(BleError),
}

impl Joined {
    /// What the person is told, given how loud the network is where the
    /// device is.
    pub fn problem(self, weak: bool) -> WifiProblem {
        if weak {
            WifiProblem::TooFar
        } else {
            WifiProblem::CouldNotJoin
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    fn identity(provision: Option<&str>, auth_en: bool) -> Identity {
        let mut info = json!({ "id": "shellyplus1pm-00005e005310", "mac": "00005E005310", "app": "Plus1PM", "auth_en": auth_en });
        if let Some(provision) = provision {
            info["provision"] = provision.into();
        }
        Identity::read(&info).unwrap()
    }

    #[test]
    fn only_a_device_still_waiting_goes_on() {
        assert_eq!(identity(Some("pending"), false).waiting(None), Ok(()));
        for state in ["confirmed", "complete"] {
            assert_eq!(
                identity(Some(state), false).waiting(None),
                Err(AddProblem::AlreadySetUp)
            );
        }
        assert_eq!(
            identity(Some("locked"), false).waiting(None),
            Err(AddProblem::StoppedWaiting)
        );
        assert_eq!(
            identity(Some("pending"), true).waiting(None),
            Err(AddProblem::PasswordTaken)
        );
        // Older firmware: connected is set up; configured but not
        // connected (a failed try) is offered again.
        let old = identity(None, false);
        assert_eq!(
            old.waiting(Some(&json!({ "status": "got ip" }))),
            Err(AddProblem::AlreadySetUp)
        );
        assert_eq!(
            old.waiting(Some(&json!({ "status": "disconnected" }))),
            Ok(())
        );
        assert_eq!(old.label_tail().as_deref(), Some("5310"));
        assert_eq!(old.shown_as(), "Shelly Plus1PM");
    }

    #[test]
    fn an_id_of_a_strange_shape_is_refused() {
        for id in ["", "a b", "x/../y", &"x".repeat(65)] {
            assert!(Identity::read(&json!({ "id": id })).is_none(), "{id}");
        }
    }

    #[test]
    fn what_someone_changed_while_it_waited_is_found() {
        let fresh = Found {
            config: json!({ "mqtt": { "enable": false }, "ws": { "enable": false } }),
            wifi: json!({ "ap": { "is_open": true, "range_extender": { "enable": false } }, "sta1": { "enable": false } }),
            scripts: json!({ "scripts": [] }),
            webhooks: json!({ "hooks": [] }),
            schedules: json!({ "jobs": [] }),
            kvs: json!({ "keys": {} }),
            sys: json!({ "default_config": { "exists": false } }),
            matter: None,
        };
        assert!(changed_from_factory(&fresh).is_empty());
        let mut changed = fresh.clone();
        changed.config["mqtt"]["enable"] = true.into();
        changed.wifi["ap"]["is_open"] = false.into();
        changed.scripts = json!({ "scripts": [{ "id": 1 }] });
        changed.kvs = json!({ "keys": { "k": {} } });
        changed.sys["default_config"]["exists"] = true.into();
        changed.matter = Some(json!({ "num_fabrics": 1 }));
        assert_eq!(
            changed_from_factory(&changed),
            [
                "mqtt",
                "ap_password",
                "script",
                "kvs",
                "default_config",
                "matter"
            ]
        );
        // Nothing read at all is not a change.
        assert!(changed_from_factory(&Found::default()).is_empty());
    }

    #[test]
    fn networks_are_listed_strongest_first_each_once() {
        let scan = json!({ "results": [
            { "ssid": "Home", "auth": 3, "rssi": -70 },
            { "ssid": "Home", "auth": 3, "rssi": -50 },
            { "ssid": "Cafe", "auth": 0, "rssi": -65 },
            { "ssid": "", "auth": 4, "rssi": -40 },
            { "ssid": "Office", "auth": 5, "rssi": -90 },
            { "ssid": "Old", "auth": 1, "rssi": -80 },
            { "ssid": "bad\u{7}name", "auth": 3, "rssi": -60 },
        ] });
        let heard = networks(&scan);
        let names: Vec<Option<&str>> = heard.iter().map(|h| h.seen.name.as_deref()).collect();
        assert_eq!(
            names,
            [
                None,
                Some("Home"),
                None,
                Some("Cafe"),
                Some("Old"),
                Some("Office")
            ]
        );
        assert_eq!(heard[1].seen.signal, Signal::Good);
        assert_eq!(heard[3].seen.security, WifiSecurity::Open);
        assert_eq!(heard[4].seen.security, WifiSecurity::Old);
        assert_eq!(heard[5].seen.security, WifiSecurity::NeedsUser);
        assert_eq!(heard[5].seen.signal, Signal::Weak);
    }

    #[test]
    fn what_the_check_watches_is_the_models_not_the_devices_say() {
        let input: Map<String, Value> =
            serde_json::from_value(json!({ "input:0": {}, "switch:0": {} })).unwrap();
        let relay_only: Map<String, Value> =
            serde_json::from_value(json!({ "switch:0": {} })).unwrap();
        assert_eq!(
            Watch::for_model(Some("Plus1PM"), &input),
            Some(Watch::Input(0))
        );
        // A 1PM that reports no input: refused, never checked by its label.
        assert_eq!(Watch::for_model(Some("Plus1PM"), &relay_only), None);
        assert_eq!(
            Watch::for_model(Some("PlusPlugS"), &relay_only),
            Some(Watch::Output(0))
        );
        assert_eq!(
            Watch::for_model(Some("PMMiniG3"), &relay_only),
            Some(Watch::Label)
        );
        assert_eq!(Watch::for_model(None, &relay_only), None);
    }

    #[test]
    fn what_a_device_says_must_hang_together() {
        let real = identity(Some("pending"), false);
        let mac = [0x00, 0x00, 0x5E, 0x00, 0x53, 0x10];
        assert!(real.consistent(None));
        assert!(real.consistent(Some(mac)));
        assert!(!real.consistent(Some([0; 6])), "another address advertised");
        let other_id =
            Identity::read(&json!({ "id": "shellyplus1pm-00005e0053ff", "mac": "00005E005310" }))
                .unwrap();
        assert!(!other_id.consistent(None), "an id that is not its address");
        let no_mac = Identity::read(&json!({ "id": "shellyplus1pm-00005e005310" })).unwrap();
        assert!(!no_mac.consistent(None));
    }
}
