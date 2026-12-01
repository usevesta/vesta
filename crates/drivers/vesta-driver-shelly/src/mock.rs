//! A pretend Shelly device on loopback, for tests and the development loop
//! (feature `mock`; never part of a hub).
//!
//! It answers like the documentation says a Gen2+ device does: `POST /rpc`
//! with whole frames, the WebSocket at `/rpc` with notifications to clients
//! that sent a request with a `src`, and digest authentication when it has
//! a password (checked for real: realm, nonce, a count that goes up, the
//! response). Its starting status comes from the documentation's examples
//! (`fixtures/`), with placeholder ids. It records every request, can stop
//! answering and come back, and can change state by itself (someone
//! pressed its button).
//!
//! A pretend gateway ([`MockDevice::gateway`]) also hears two Shelly BLU
//! sensors, a door/window sensor ([`DOOR`]) and a motion sensor
//! ([`MOTION`]), as `bthomedevice`/`bthomesensor` components (shaped like
//! the documentation's examples), lists them with `Shelly.GetComponents`
//! (a few per page), and keeps a clock (`sys.unixtime`);
//! [`MockShelly::hear`] makes a sensor speak. Sensors nearby that are not
//! paired yet ([`MockDevice::with_nearby`]) are told on the push channel
//! when someone asks it to look (`BTHome.StartDeviceDiscovery`, events
//! shaped like the documentation's), and can be paired with
//! `BTHome.AddDevice` and `BTHome.AddSensor` (and removed with
//! `BTHome.DeleteDevice`); [`MockShelly::fail`] makes one method fail.
//!
//! A device that left the factory with firmware 2.0.0 or later
//! ([`MockDevice::factory_2`]) serves HTTPS with a certificate of its own
//! (a fresh key, as Shelly's own authority's certificates cannot be had
//! here) on a second port, and answers plain HTTP, `POST /rpc` and the
//! WebSocket's upgrade alike, with a redirect there ("Setting up HTTPS":
//! port 80 "will redirect all requests to HTTPS when enhanced_security is
//! enabled"). What a real device answers exactly is not documented, so it
//! can give either of the plausible answers ([`Redirect`]), and redirect
//! only some requests ([`Redirected`]). [`MockShelly::change_key`] gives
//! it a new key, as a reset or a new certificate would.
//!
//! Nothing here talks to real hardware.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use rustls::ServerConfig;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Map, Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::digest;
use crate::tls::KeyPin;

fn object(text: &str) -> Map<String, Value> {
    match serde_json::from_str(text) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn part(text: &str, id: u8) -> Value {
    let mut part = object(text);
    part.insert("id".to_owned(), id.into());
    Value::Object(part)
}

const SWITCH: &str = include_str!("../fixtures/switch-status.json");
const LIGHT: &str = include_str!("../fixtures/light-status.json");
const COVER: &str = include_str!("../fixtures/cover-status.json");
const EM: &str = include_str!("../fixtures/em-status.json");
const EMDATA: &str = include_str!("../fixtures/emdata-status.json");
const EM1: &str = include_str!("../fixtures/em1-status.json");
const EM1DATA: &str = include_str!("../fixtures/em1data-status.json");
const PM1: &str = include_str!("../fixtures/pm1-status.json");
const PRO4PM: &str = include_str!("../fixtures/pro4pm-status.json");
const BTHOMEDEVICE: &str = include_str!("../fixtures/bthomedevice-status.json");

/// The pretend gateway's door/window sensor (a placeholder address).
pub const DOOR: &str = "00:00:5e:00:53:01";
/// The pretend gateway's motion sensor.
pub const MOTION: &str = "00:00:5e:00:53:02";
/// A button a gateway may also hear ([`MockDevice::with_button`]).
pub const BUTTON: &str = "00:00:5e:00:53:03";
/// A temperature and humidity sensor near the pretend gateway, not paired
/// yet ([`MockDevice::with_nearby`]).
pub const NEW_HT: &str = "00:00:5e:00:53:04";
/// A door sensor near it, locked with a code (encrypted).
pub const LOCKED_DOOR: &str = "00:00:5e:00:53:05";

/// A sensor near the device, not paired with it.
#[derive(Debug, Clone)]
struct Nearby {
    addr: String,
    model_id: u16,
    local_name: String,
    rssi: i64,
    encrypted: bool,
    /// It has sent its values since it was paired (else
    /// `GetKnownObjects` lists none yet).
    spoke: bool,
}
/// How many components a page of `Shelly.GetComponents` holds.
const PAGE: usize = 4;

/// The real clock, in Unix seconds.
fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |since| since.as_secs_f64())
}

/// What a device with HTTPS answers to plain HTTP. The documentation says
/// it redirects, not with what; both of these are plausible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redirect {
    /// `301 Moved Permanently` to `https://<host>:<port>/rpc`.
    Moved,
    /// `308 Permanent Redirect` to `https://<host>:<port>/`.
    Permanent,
}

/// Which plain-HTTP requests a device with HTTPS redirects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redirected {
    /// Every one (what the documentation says).
    All,
    /// `POST /rpc` only; its WebSocket still answers plain.
    OnlyRpc,
    /// The WebSocket's upgrade only; `POST /rpc` still answers plain.
    OnlyWebSocket,
}

/// What a pretend device is.
#[derive(Debug, Clone)]
pub struct MockDevice {
    id: String,
    app: String,
    model: String,
    status: Map<String, Value>,
    config: Map<String, Value>,
    password: Option<String>,
    /// Its digest secret as `Shelly.SetAuth` gives it (only `ha1`, never
    /// the password): when set, it is what proofs are checked against.
    ha1: Option<String>,
    /// Power a relay's load draws while on, in W.
    load_w: f64,
    generation: u8,
    /// Dynamic components (ids from 200): `key` → `{ config, attrs }`.
    dynamic: Map<String, Value>,
    /// Its clock against the real one, in seconds; `None`: it does not
    /// know the time (`sys.unixtime` is `null`).
    clock: Option<f64>,
    nearby: Vec<Nearby>,
    /// It serves HTTPS (factory firmware 2.0.0 and later), and how it
    /// answers plain HTTP.
    https: Option<(Redirect, Redirected)>,
    firmware: &'static str,
    /// Out of its box ([`MockDevice::fresh_1pm`]): what it does while it is
    /// set up over Bluetooth. `None`: an ordinary device on the network.
    fresh: Option<Fresh>,
}

/// A device out of its box, as Shelly's pages describe one (`Sys`,
/// "Provisioning"; `WiFi`; `BLE`): its set-up window on tokio's clock, the
/// home's Wi-Fi as the pretend router has it, and what it was told.
#[derive(Debug, Clone)]
struct Fresh {
    /// Firmware with secure provisioning (`provision` in its answers);
    /// `false`: older firmware, whose window never ends.
    provisioning: bool,
    /// When its power came on.
    started: tokio::time::Instant,
    /// The network it heard, as `WiFi.Scan` lists it, and the one the
    /// pretend router accepts with its password.
    networks: Vec<Value>,
    network: (String, String),
    /// What it was told to join, and when.
    told: Option<(String, Option<String>, tokio::time::Instant)>,
    /// When it got its address.
    joined: Option<tokio::time::Instant>,
    /// The address it reports once joined.
    sta_ip: String,
    cloud: bool,
    ap: bool,
    ble_rpc: bool,
    mac: [u8; 6],
    model_id: u16,
    rssi: i16,
    /// Its advertisement leaves its address out.
    hides_address: bool,
    /// What someone changed while it waited, as names of the settings.
    changed: Vec<&'static str>,
}

/// How long a pretend device takes to join a network.
const JOINING: Duration = Duration::from_secs(2);
/// Shelly's set-up window, and the grace once it is online ("Sys").
const WINDOW: Duration = Duration::from_secs(15 * 60);
const GRACE: Duration = Duration::from_secs(5 * 60);

impl Fresh {
    /// Its `provision` state now; `None` on older firmware.
    fn provision(&self) -> Option<&'static str> {
        if !self.provisioning {
            return None;
        }
        let now = tokio::time::Instant::now();
        Some(match self.joined {
            Some(at) if now < at + GRACE => "confirmed",
            Some(_) => "complete",
            None if now < self.started + WINDOW => "pending",
            None => "locked",
        })
    }

    /// Whether RPC over Bluetooth answers now.
    fn ble_open(&self) -> bool {
        self.ble_rpc && matches!(self.provision(), None | Some("pending" | "confirmed"))
    }

    /// `WiFi.GetStatus`'s `status`, moving on with the clock.
    fn wifi_status(&mut self) -> &'static str {
        let Some((ssid, pass, at)) = &self.told else {
            return "disconnected";
        };
        if tokio::time::Instant::now() < *at + JOINING {
            return "connecting";
        }
        let right = *ssid == self.network.0 && pass.as_deref() == Some(self.network.1.as_str());
        if right {
            self.joined.get_or_insert(*at + JOINING);
            "got ip"
        } else {
            "disconnected"
        }
    }

    fn mac_text(&self) -> String {
        self.mac.iter().map(|b| format!("{b:02X}")).collect()
    }
}

impl MockDevice {
    /// Whether it asks for a password.
    fn protected(&self) -> bool {
        self.password.is_some() || self.ha1.is_some()
    }

    fn new(id: &str, app: &str, model: &str, status: Map<String, Value>) -> Self {
        let mut config = Map::new();
        for key in status.keys() {
            if let Some((_, id)) = key.split_once(':')
                && let Ok(id) = id.parse::<u8>()
            {
                config.insert(key.clone(), json!({ "id": id, "name": null }));
            }
        }
        config.insert("sys".to_owned(), json!({ "device": { "name": null } }));
        Self {
            id: id.to_owned(),
            app: app.to_owned(),
            model: model.to_owned(),
            status,
            config,
            password: None,
            ha1: None,
            load_w: 42.5,
            generation: 2,
            dynamic: Map::new(),
            clock: Some(0.0),
            nearby: Vec::new(),
            https: None,
            firmware: "1.4.4",
            fresh: None,
        }
    }

    /// A Plus 1PM out of its box (firmware 1.7.5 or later: secure
    /// provisioning): a relay with its switch input, its power just on,
    /// waiting to be set up over Bluetooth. Not on any network until it is
    /// told the home's Wi-Fi with `network`'s password; it then reports
    /// `198.51.100.7` (a documentation address: no network has it) unless
    /// told otherwise ([`MockDevice::reporting`]).
    pub fn fresh_1pm(network: &str, password: &str) -> Self {
        let mut status = Map::new();
        status.insert("switch:0".to_owned(), Value::Object(object(SWITCH)));
        status.insert("input:0".to_owned(), json!({ "id": 0, "state": false }));
        status.insert(
            "sys".to_owned(),
            json!({ "mac": "00005E005310", "uptime": 10, "unixtime": null, "cfg_rev": 1 }),
        );
        let mut device = Self::new(
            "shellyplus1pm-00005e005310",
            "Plus1PM",
            "SNSW-001P16EU",
            status,
        );
        device.firmware = "1.7.5";
        for (key, value) in [
            ("mqtt", json!({ "enable": false, "server": null })),
            ("ws", json!({ "enable": false, "server": null })),
            (
                "cloud",
                json!({ "enable": true, "server": "shelly-cloud.example:6022/jrpc" }),
            ),
            ("ble", json!({ "enable": true, "rpc": { "enable": true } })),
            (
                "input:0",
                json!({ "id": 0, "name": null, "type": "switch" }),
            ),
        ] {
            device.config.insert(key.to_owned(), value);
        }
        device.fresh = Some(Fresh {
            provisioning: true,
            started: tokio::time::Instant::now(),
            networks: vec![
                json!({ "ssid": network, "bssid": "02:00:5e:00:53:01", "auth": 3, "channel": 6, "rssi": -58 }),
                json!({ "ssid": "Neighbours", "bssid": "02:00:5e:00:53:02", "auth": 4, "channel": 1, "rssi": -82 }),
                json!({ "ssid": "Cafe", "bssid": "02:00:5e:00:53:03", "auth": 0, "channel": 11, "rssi": -75 }),
            ],
            network: (network.to_owned(), password.to_owned()),
            told: None,
            joined: None,
            sta_ip: "198.51.100.7".to_owned(),
            cloud: true,
            ap: true,
            ble_rpc: true,
            mac: [0x00, 0x00, 0x5E, 0x00, 0x53, 0x10],
            model_id: 0x0020,
            rssi: -55,
            hides_address: false,
            changed: Vec::new(),
        });
        device
    }

    /// A Plus PM Mini out of its box: a meter, with neither a switch input
    /// nor a button (its check is the code on its label).
    pub fn fresh_pm_mini(network: &str, password: &str) -> Self {
        let mut device = Self::fresh_1pm(network, password);
        let fresh = device.fresh.take();
        let mut mini = Self::pm_mini();
        "shellypluspmmini-00005e005311".clone_into(&mut mini.id);
        mini.firmware = "1.7.5";
        mini.config = device.config.clone();
        mini.config.remove("input:0");
        mini.status.insert(
            "sys".to_owned(),
            json!({ "mac": "00005E005311", "uptime": 10, "unixtime": null, "cfg_rev": 1 }),
        );
        mini.fresh = fresh.map(|mut fresh| {
            fresh.mac = [0x00, 0x00, 0x5E, 0x00, 0x53, 0x11];
            fresh
        });
        device = mini;
        device
    }

    /// A pretend meter of its own address that ends like this one's (all
    /// the label shows): a consistent id and address, advertised, louder.
    #[must_use]
    pub fn sharing_the_label(mut self) -> Self {
        if let Some(fresh) = &mut self.fresh {
            let tail = [fresh.mac[4], fresh.mac[5]];
            fresh.mac = [0xAA, 0xBB, 0xCC, 0xDD, tail[0], tail[1]];
            fresh.rssi = -40;
            let suffix: String = fresh.mac.iter().map(|b| format!("{b:02x}")).collect();
            let model = self.id.split('-').next().unwrap_or("shelly").to_owned();
            self.id = format!("{model}-{suffix}");
        }
        self
    }

    /// A twin: another device that copies this one's id and address, and
    /// leaves the address out of its advertisement so nothing over the air
    /// says two claim it. Louder than the real one.
    #[must_use]
    pub fn as_twin(mut self) -> Self {
        if let Some(fresh) = &mut self.fresh {
            fresh.hides_address = true;
            fresh.rssi = -40;
        }
        self
    }

    /// Older firmware (before 1.7.5): no `provision` in its answers, and a
    /// window that never ends.
    #[must_use]
    pub fn without_provisioning(mut self) -> Self {
        if let Some(fresh) = &mut self.fresh {
            fresh.provisioning = false;
        }
        self
    }

    /// Reports `ip` once it has joined.
    #[must_use]
    pub fn reporting(mut self, ip: &str) -> Self {
        if let Some(fresh) = &mut self.fresh {
            ip.clone_into(&mut fresh.sta_ip);
        }
        self
    }

    /// Someone in range changed it while it waited: `what` is `mqtt`,
    /// `script`, `webhook`, `schedule`, `kvs`, `sta1`, `ap_password` or
    /// `default_config`.
    #[must_use]
    pub fn changed(mut self, what: &'static str) -> Self {
        if let Some(fresh) = &mut self.fresh {
            fresh.changed.push(what);
        }
        if what == "mqtt" {
            self.config.insert(
                "mqtt".to_owned(),
                json!({ "enable": true, "server": "broker.example:1883" }),
            );
        }
        self
    }

    /// Another device, claiming the same address over the air (a pretend
    /// impostor next to the real one): a different id, the same MAC.
    #[must_use]
    pub fn as_impostor(mut self) -> Self {
        self.id = "shellyplus1pm-00005e0053ff".to_owned();
        if let Some(fresh) = &mut self.fresh {
            fresh.rssi = -40;
        }
        self
    }

    /// Its power came on longer ago than its set-up window: it stopped
    /// waiting (`locked`).
    #[must_use]
    pub fn waited_too_long(mut self) -> Self {
        if let Some(fresh) = &mut self.fresh
            && let Some(started) =
                tokio::time::Instant::now().checked_sub(WINDOW + Duration::from_secs(60))
        {
            fresh.started = started;
        }
        self
    }

    /// Heard at `rssi` dBm.
    #[must_use]
    pub fn heard_at(mut self, rssi: i16) -> Self {
        if let Some(fresh) = &mut self.fresh {
            fresh.rssi = rssi;
        }
        self
    }

    /// A Shelly BLU sensor nearby, not paired: `model_id` from the BLU
    /// table (`0x0003` an H&T), its own short name (`SBHT-003C`), how
    /// well it is heard, and whether it is locked with a code. It sends
    /// its values as soon as it is paired; [`MockDevice::quiet`] makes it
    /// wait.
    #[must_use]
    pub fn with_nearby(
        mut self,
        addr: &str,
        model_id: u16,
        local_name: &str,
        rssi: i64,
        encrypted: bool,
    ) -> Self {
        self.nearby.push(Nearby {
            addr: addr.to_owned(),
            model_id,
            local_name: local_name.to_owned(),
            rssi,
            encrypted,
            spoke: true,
        });
        self
    }

    /// Sensor `addr` (a model of the BLU table) is already paired with it,
    /// with none of its values added: a pairing that stopped halfway.
    #[must_use]
    pub fn with_paired(self, addr: &str, model_id: u16) -> Self {
        let id = (200..300)
            .find(|id| !self.dynamic.contains_key(&format!("bthomedevice:{id}")))
            .unwrap_or(299);
        let heard = (unix_now() - 60.0).round();
        self.with_blu(id, addr, None, (model_id, ""), 100, heard)
    }

    /// The nearby sensor `addr` has not said what it sends yet.
    #[must_use]
    pub fn quiet(mut self, addr: &str) -> Self {
        for nearby in &mut self.nearby {
            if nearby.addr == addr {
                nearby.spoke = false;
            }
        }
        self
    }

    /// The pretend gateway with two sensors nearby, not paired: an H&T
    /// ([`NEW_HT`]) and a door sensor locked with a code ([`LOCKED_DOOR`]).
    pub fn gateway_with_new_sensors() -> Self {
        Self::gateway()
            .with_nearby(NEW_HT, 0x0003, "SBHT-003C", -61, false)
            .with_nearby(LOCKED_DOOR, 0x0002, "SBDW-002C", -70, true)
    }

    /// A Shelly 1PM Mini Gen3 (Gen3 devices list "BTHome components") with
    /// its metered relay, off, that hears a door/window sensor
    /// ([`DOOR`], "Front door", closed) and a motion sensor ([`MOTION`],
    /// "Hallway motion", no motion), both last heard a minute ago.
    pub fn gateway() -> Self {
        let mut device = Self::plug();
        device.id = "shelly1pmminig3-000000000001".to_owned();
        device.app = "Mini1PMG3".to_owned();
        device.model = "S3SW-001P8EU".to_owned();
        device.generation = 3;
        device.status.insert(
            "sys".to_owned(),
            json!({ "mac": "000000000001", "uptime": 100, "unixtime": null, "cfg_rev": 7 }),
        );
        device
            .config
            .insert("sys".to_owned(), json!({ "device": { "name": null } }));
        let heard = (unix_now() - 60.0).round();
        device
            .with_blu(200, DOOR, Some("Front door"), (2, "SBDW-002C"), 95, heard)
            .with_blu_value(200, DOOR, 45, json!(false), heard)
            .with_blu_value(201, DOOR, 63, json!(0.0), heard)
            .with_blu(
                201,
                MOTION,
                Some("Hallway motion"),
                (5, "SBMO-003Z"),
                88,
                heard,
            )
            .with_blu_value(202, MOTION, 33, json!(false), heard)
            .with_blu_value(203, MOTION, 5, json!(120.0), heard)
    }

    /// Also hears a Shelly BLU Button1 ([`BUTTON`]): only presses and its
    /// battery, nothing VESTA shows.
    #[must_use]
    pub fn with_button(self) -> Self {
        let heard = (unix_now() - 60.0).round();
        self.with_blu(202, BUTTON, None, (1, "SBBT-002C"), 100, heard)
    }

    /// A sensor (`bthomedevice:<id>`), shaped like the documentation's
    /// `BTHomeDevice.GetStatus` example.
    fn with_blu(
        mut self,
        id: u16,
        addr: &str,
        name: Option<&str>,
        (model_id, model_name): (u16, &str),
        battery: u8,
        heard: f64,
    ) -> Self {
        let key = format!("bthomedevice:{id}");
        let mut status = object(BTHOMEDEVICE);
        status.insert("id".to_owned(), id.into());
        status.insert("battery".to_owned(), battery.into());
        status.insert("packet_id".to_owned(), 1.into());
        status.insert("last_updated_ts".to_owned(), heard.into());
        self.status.insert(key.clone(), Value::Object(status));
        let config = json!({ "id": id, "addr": addr, "name": name, "meta": null });
        self.config.insert(key.clone(), config.clone());
        self.dynamic.insert(
            key,
            json!({ "config": config, "attrs": { "model_id": model_id, "model_idname": model_name } }),
        );
        self
    }

    /// One value of a sensor (`bthomesensor:<id>`, object `obj_id`).
    fn with_blu_value(
        mut self,
        id: u16,
        addr: &str,
        obj_id: u64,
        value: Value,
        heard: f64,
    ) -> Self {
        let key = format!("bthomesensor:{id}");
        self.status.insert(
            key.clone(),
            json!({ "id": id, "value": value, "last_updated_ts": heard }),
        );
        let config = json!({ "id": id, "addr": addr, "name": null, "obj_id": obj_id, "idx": 0, "meta": null });
        self.config.insert(key.clone(), config.clone());
        self.dynamic.insert(key, json!({ "config": config }));
        self
    }

    /// Shows the encryption key of sensor `addr` in `Shelly.GetComponents`
    /// (the documentation says a device never displays it: this one does,
    /// to prove VESTA never keeps or logs it anyway).
    #[must_use]
    pub fn with_shown_key(mut self, addr: &str, key: &str) -> Self {
        for component in self.dynamic.values_mut() {
            if let Some(config) = component.get_mut("config")
                && config.get("addr").and_then(Value::as_str) == Some(addr)
                && config.get("obj_id").is_none()
            {
                config["key"] = key.into();
            }
        }
        // In `Shelly.GetConfig` too.
        for (component, config) in &mut self.config {
            if component.starts_with("bthomedevice:")
                && config.get("addr").and_then(Value::as_str) == Some(addr)
            {
                config["key"] = key.into();
            }
        }
        for part in self
            .status
            .iter_mut()
            .filter(|(k, _)| k.starts_with("bthomedevice:"))
        {
            part.1["key"] = true.into();
        }
        self
    }

    /// A plug that measures power (a Plus Plug S), off.
    pub fn plug() -> Self {
        let mut status = Map::new();
        let mut switch = object(SWITCH);
        switch.insert("source".to_owned(), "init".into());
        switch.remove("ret_aenergy");
        switch.remove("counts");
        status.insert("switch:0".to_owned(), Value::Object(switch));
        status.insert(
            "sys".to_owned(),
            json!({ "mac": "000000000001", "uptime": 100 }),
        );
        Self::new(
            "shellyplusplugs-000000000001",
            "PlusPlugS",
            "SNPL-00112EU",
            status,
        )
    }

    /// Four metered relays (a Pro 4PM), as in the documentation's
    /// `Shelly.GetStatus` example.
    pub fn pro_4pm() -> Self {
        Self::new(
            "shellypro4pm-000000000001",
            "FourPro",
            "SPSW-004PE16EU",
            object(PRO4PM),
        )
    }

    /// A dimmer (a Plus Wall Dimmer), as in the `Light.GetStatus` example.
    pub fn dimmer() -> Self {
        let mut status = Map::new();
        status.insert("light:0".to_owned(), part(LIGHT, 0));
        Self::new(
            "shellypluswd-000000000001",
            "PlusWallDimmer",
            "SNDM-0013US",
            status,
        )
    }

    /// A shutter motor (a Plus 2PM in cover mode), as in the
    /// `Cover.GetStatus` example; `calibrated: false` takes its positions
    /// away.
    pub fn shutter(calibrated: bool) -> Self {
        let mut cover = object(COVER);
        if !calibrated {
            cover.insert("pos_control".to_owned(), false.into());
            cover.remove("current_pos");
        }
        let mut status = Map::new();
        status.insert("cover:0".to_owned(), Value::Object(cover));
        Self::new(
            "shellyplus2pm-000000000001",
            "Plus2PM",
            "SNSW-102P16EU",
            status,
        )
    }

    /// A three-phase energy meter (a Pro 3EM), as in the `EM.GetStatus` and
    /// `EMData.GetStatus` examples.
    pub fn pro_3em() -> Self {
        let mut status = Map::new();
        status.insert("em:0".to_owned(), part(EM, 0));
        status.insert("emdata:0".to_owned(), part(EMDATA, 0));
        Self::new(
            "shellypro3em-000000000001",
            "Pro3EM",
            "SPEM-003CEBEU",
            status,
        )
    }

    /// A two-channel energy meter with a relay (a Pro EM), from the `EM1`
    /// and `EM1Data` examples.
    pub fn pro_em() -> Self {
        let mut status = Map::new();
        status.insert(
            "switch:0".to_owned(),
            json!({ "id": 0, "source": "init", "output": false }),
        );
        for id in 0..2 {
            status.insert(format!("em1:{id}"), part(EM1, id));
            status.insert(format!("em1data:{id}"), part(EM1DATA, id));
        }
        Self::new(
            "shellyproem50-000000000001",
            "ProEM",
            "SPEM-002CEBEU50",
            status,
        )
    }

    /// A power meter (a Plus PM Mini), from the `PM1.GetStatus` example,
    /// without its errors.
    pub fn pm_mini() -> Self {
        let mut pm1 = object(PM1);
        pm1.insert("errors".to_owned(), json!([]));
        pm1.insert("apower".to_owned(), 115.3.into());
        let mut status = Map::new();
        status.insert("pm1:0".to_owned(), Value::Object(pm1));
        Self::new(
            "shellypluspmmini-000000000001",
            "PlusPMMini",
            "SNPM-001PCEU16",
            status,
        )
    }

    /// A sensor on batteries (nothing this driver shows).
    pub fn sensor() -> Self {
        let mut status = Map::new();
        status.insert(
            "temperature:0".to_owned(),
            json!({ "id": 0, "tC": 20.0, "tF": 68.0 }),
        );
        status.insert("humidity:0".to_owned(), json!({ "id": 0, "rh": 50.0 }));
        Self::new("shellyplusht-000000000001", "PlusHT", "SNSN-0013A", status)
    }

    /// Protected with `password`.
    #[must_use]
    pub fn with_password(mut self, password: &str) -> Self {
        self.password = Some(password.to_owned());
        self
    }

    /// Named `name` in the Shelly app.
    #[must_use]
    pub fn with_name(mut self, name: &str) -> Self {
        self.config
            .insert("sys".to_owned(), json!({ "device": { "name": name } }));
        self
    }

    /// Part `key` (`switch:1`) named `name` in the Shelly app.
    #[must_use]
    pub fn with_part_name(mut self, key: &str, name: &str) -> Self {
        if let Some(Value::Object(part)) = self.config.get_mut(key) {
            part.insert("name".to_owned(), name.into());
        }
        self
    }

    /// Its clock `offset` seconds ahead of the real one; `None`: it does not
    /// know the time.
    #[must_use]
    pub fn with_clock(mut self, offset: Option<f64>) -> Self {
        self.clock = offset;
        self
    }

    /// Left the factory with firmware 2.0.0 or later: HTTPS with a key of
    /// its own, and every plain-HTTP request redirected there (`301`).
    #[must_use]
    pub fn factory_2(self) -> Self {
        self.redirecting(Redirect::Moved, Redirected::All)
    }

    /// Serves HTTPS, and answers plain HTTP with `redirect` for `which`
    /// requests.
    #[must_use]
    pub fn redirecting(mut self, redirect: Redirect, which: Redirected) -> Self {
        self.https = Some((redirect, which));
        self.firmware = "2.2.1";
        self
    }

    /// With this device id (`shellyplusplugs-000000000002`).
    #[must_use]
    pub fn with_id(mut self, id: &str) -> Self {
        id.clone_into(&mut self.id);
        self
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

/// One request the device received.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// `http`, `ws`, `https` or `wss`.
    pub channel: &'static str,
    pub method: String,
    pub params: Value,
    /// It carried a proof the device accepted.
    pub authenticated: bool,
}

struct Inner {
    device: MockDevice,
    /// Nonces given out in challenges, each with the highest count seen
    /// (replay protection). A new one with every challenge, as the
    /// "Authentication" page describes.
    nonces: HashMap<String, u64>,
    /// Nonces that expired: a right proof with one gets `stale=true`.
    expired: Vec<String>,
    calls: Vec<Call>,
    away: bool,
    push: bool,
    refused_passwords: u32,
    /// Methods that fail when called.
    failing: Vec<String>,
}

struct Shared {
    inner: Mutex<Inner>,
    /// Its HTTPS port and set-up, when it has one.
    https: Option<Secure>,
    /// Plain-HTTP requests answered with a redirect.
    redirected: AtomicU64,
    notify: broadcast::Sender<Map<String, Value>>,
    /// Events (`NotifyEvent`) for the clients that listen.
    events: broadcast::Sender<Value>,
    /// Bumped when the device goes away: its WebSockets close.
    generation: watch::Sender<u64>,
    nonces: AtomicU64,
    /// WebSockets open right now.
    open_channels: AtomicU64,
}

/// A pretend device over the air: what it advertises under Allterco's id,
/// how loud, and its RPC over Bluetooth.
pub struct OnAir {
    pub manufacturer_data: Vec<u8>,
    pub rssi: i16,
    pub handler: crate::new_device::gatt::device::Handler,
}

/// A device's HTTPS: where, and its current certificate.
struct Secure {
    port: u16,
    config: Mutex<Arc<ServerConfig>>,
    pin: Mutex<KeyPin>,
}

/// A certificate with a fresh key for `id`, and the pin of that key.
fn certificate(id: &str) -> std::io::Result<(Arc<ServerConfig>, KeyPin)> {
    let error = |e: &dyn std::fmt::Display| std::io::Error::other(e.to_string());
    let made = rcgen::generate_simple_self_signed(vec![id.to_owned()]).map_err(|e| error(&e))?;
    let pin = KeyPin::of(made.cert.der()).map_err(|e| error(&e))?;
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(made.signing_key.serialize_der()));
    let config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| error(&e))?
            .with_no_client_auth()
            .with_single_cert(vec![made.cert.der().clone()], key)
            .map_err(|e| error(&e))?;
    Ok((Arc::new(config), pin))
}

/// The HTTPS port: a TLS handshake with the current certificate, then the
/// same routes.
struct TlsListener {
    tcp: TcpListener,
    shared: Arc<Shared>,
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let Ok((tcp, addr)) = self.tcp.accept().await else {
                tokio::time::sleep(Duration::from_millis(10)).await;
                continue;
            };
            let Some(secure) = &self.shared.https else {
                continue;
            };
            let config = Arc::clone(&secure.config.lock().unwrap_or_else(PoisonError::into_inner));
            let handshake = TlsAcceptor::from(config).accept(tcp);
            if let Ok(Ok(tls)) = tokio::time::timeout(Duration::from_secs(2), handshake).await {
                return (tls, addr);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

/// Which port served a request.
#[derive(Clone)]
struct Served {
    shared: Arc<Shared>,
    secure: bool,
}

/// Counts a WebSocket as open while it lives.
struct Open<'a>(&'a AtomicU64);

impl<'a> Open<'a> {
    fn new(count: &'a AtomicU64) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn new_nonce(&self) -> String {
        format!(
            "AAAAAAB{}bm9uY2U",
            self.nonces.fetch_add(1, Ordering::Relaxed)
        )
    }
}

/// A running pretend device. Stops when dropped.
pub struct MockShelly {
    addr: SocketAddr,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
    secure_task: Option<JoinHandle<()>>,
}

impl Drop for MockShelly {
    fn drop(&mut self) {
        self.task.abort();
        if let Some(task) = &self.secure_task {
            task.abort();
        }
    }
}

impl MockShelly {
    /// On a free port of 127.0.0.1.
    pub async fn start(device: MockDevice) -> std::io::Result<Self> {
        Self::start_on(SocketAddr::from(([127, 0, 0, 1], 0)), device).await
    }

    /// On `addr`.
    pub async fn start_on(addr: SocketAddr, device: MockDevice) -> std::io::Result<Self> {
        Self::start_with(addr, device, None).await
    }

    /// The same device (its id, its state and, with HTTPS, its key) at a
    /// new address on 127.0.0.1, as after a new lease.
    pub async fn moved(&self) -> std::io::Result<Self> {
        let device = self.shared.lock().device.clone();
        let key = self.shared.https.as_ref().map(|secure| {
            (
                Arc::clone(&secure.config.lock().unwrap_or_else(PoisonError::into_inner)),
                *secure.pin.lock().unwrap_or_else(PoisonError::into_inner),
            )
        });
        Self::start_with(SocketAddr::from(([127, 0, 0, 1], 0)), device, key).await
    }

    async fn start_with(
        addr: SocketAddr,
        device: MockDevice,
        key: Option<(Arc<ServerConfig>, KeyPin)>,
    ) -> std::io::Result<Self> {
        let (notify, _) = broadcast::channel(64);
        let (events, _) = broadcast::channel(64);
        let (generation, _) = watch::channel(0);
        // Out of its box: not on any network until it joins one.
        let device_is_fresh = device.fresh.is_some();
        let secure_listener = if device.https.is_some() {
            let tcp = TcpListener::bind(SocketAddr::new(addr.ip(), 0)).await?;
            let (config, pin) = match key {
                Some(key) => key,
                None => certificate(&device.id)?,
            };
            let secure = Secure {
                port: tcp.local_addr()?.port(),
                config: Mutex::new(config),
                pin: Mutex::new(pin),
            };
            Some((tcp, secure))
        } else {
            None
        };
        let (secure_tcp, https) = match secure_listener {
            Some((tcp, secure)) => (Some(tcp), Some(secure)),
            None => (None, None),
        };
        let shared = Arc::new(Shared {
            https,
            redirected: AtomicU64::new(0),
            inner: Mutex::new(Inner {
                device,
                nonces: HashMap::new(),
                expired: Vec::new(),
                calls: Vec::new(),
                away: device_is_fresh,
                push: true,
                refused_passwords: 0,
                failing: Vec::new(),
            }),
            notify,
            events,
            generation,
            nonces: AtomicU64::new(1),
            open_channels: AtomicU64::new(0),
        });
        let routes = |secure: bool| {
            Router::new()
                .route("/rpc", get(websocket).post(http_rpc))
                .with_state(Served {
                    shared: Arc::clone(&shared),
                    secure,
                })
        };
        let app = routes(false);
        let listener = TcpListener::bind(addr).await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let secure_task = secure_tcp.map(|tcp| {
            let listener = TlsListener {
                tcp,
                shared: Arc::clone(&shared),
            };
            let app = routes(true);
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            })
        });
        Ok(Self {
            addr,
            shared,
            task,
            secure_task,
        })
    }

    /// Its HTTPS port, when it has one.
    pub fn https_port(&self) -> Option<u16> {
        self.shared.https.as_ref().map(|secure| secure.port)
    }

    /// The pin of its current HTTPS key, when it has one.
    pub fn key_pin(&self) -> Option<KeyPin> {
        self.shared
            .https
            .as_ref()
            .map(|secure| *secure.pin.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// A new HTTPS key (a reset, a new certificate, or another device that
    /// took its place): new connections get the new certificate.
    pub fn change_key(&self) -> std::io::Result<()> {
        let Some(secure) = &self.shared.https else {
            return Ok(());
        };
        let (config, pin) = certificate(&self.id())?;
        *secure.config.lock().unwrap_or_else(PoisonError::into_inner) = config;
        *secure.pin.lock().unwrap_or_else(PoisonError::into_inner) = pin;
        Ok(())
    }

    /// Plain-HTTP requests it answered with a redirect so far.
    pub fn redirected(&self) -> u64 {
        self.shared.redirected.load(Ordering::SeqCst)
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `127.0.0.1:<port>`, as a device entry's `host`.
    pub fn host(&self) -> String {
        self.addr.to_string()
    }

    pub fn id(&self) -> String {
        self.shared.lock().device.id.clone()
    }

    /// Every request received so far.
    pub fn calls(&self) -> Vec<Call> {
        self.shared.lock().calls.clone()
    }

    /// The methods received so far, in order.
    pub fn methods(&self) -> Vec<String> {
        self.calls().into_iter().map(|call| call.method).collect()
    }

    /// Push channels (WebSockets) open right now: a client that stopped
    /// has closed its own.
    pub fn open_channels(&self) -> u64 {
        self.shared.open_channels.load(Ordering::SeqCst)
    }

    /// Proofs refused (wrong password).
    pub fn refused_passwords(&self) -> u32 {
        self.shared.lock().refused_passwords
    }

    /// The status of part `key` now.
    pub fn part(&self, key: &str) -> Value {
        self.shared
            .lock()
            .device
            .status
            .get(key)
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// Changes part `key` (only the fields given) and tells the clients
    /// that listen, like a press of the device's own button.
    pub fn change(&self, key: &str, fields: Value) {
        let mut patch = Map::new();
        patch.insert(key.to_owned(), fields);
        let mut inner = self.shared.lock();
        crate::model::overlay(&mut inner.device.status, &patch);
        drop(inner);
        let _ = self.shared.notify.send(patch);
    }

    /// Changes part `key` without telling anyone (only a fresh reading
    /// sees it).
    pub fn change_quietly(&self, key: &str, fields: Value) {
        let mut patch = Map::new();
        patch.insert(key.to_owned(), fields);
        crate::model::overlay(&mut self.shared.lock().device.status, &patch);
    }

    /// What the device is over the air while it waits to be set up: its
    /// advertisement (Allterco's id, the flags, MAC and model blocks), and
    /// its RPC over Bluetooth while that is open (`pending` or `confirmed`,
    /// and not switched off). `None` for an ordinary device.
    pub fn on_air(&self) -> Option<OnAir> {
        let (mac, model_id, rssi, locked, rpc, hides) = {
            let inner = self.shared.lock();
            let fresh = inner.device.fresh.as_ref()?;
            (
                fresh.mac,
                fresh.model_id,
                fresh.rssi,
                fresh.provision() == Some("locked"),
                fresh.ble_rpc,
                fresh.hides_address,
            )
        };
        let mut flags: u16 = 1; // discoverable
        if rpc {
            flags |= 1 << 2;
        }
        if locked {
            flags |= 1 << 5;
        }
        let mut data = vec![0x01];
        data.extend_from_slice(&flags.to_le_bytes());
        if !hides {
            data.push(0x0A);
            data.extend_from_slice(&mac);
        }
        data.push(0x0B);
        data.extend_from_slice(&model_id.to_le_bytes());
        let shared = Arc::clone(&self.shared);
        let handler: crate::new_device::gatt::device::Handler =
            Arc::new(move |method: &str, params: &Value| {
                let mut inner = shared.lock();
                let open = inner.device.fresh.as_ref().is_some_and(Fresh::ble_open);
                if !open {
                    return Err((-1, "RPC over Bluetooth is off".to_owned()));
                }
                inner.calls.push(Call {
                    channel: "ble",
                    method: method.to_owned(),
                    params: params.clone(),
                    authenticated: false,
                });
                run(&mut inner, &shared, method, params)
            });
        Some(OnAir {
            manufacturer_data: data,
            rssi,
            handler,
        })
    }

    /// Flips its switch input (`input:0`), as a hand on the wall switch
    /// would: the relay follows, as a 1PM's does by default.
    pub fn flip(&self) {
        let mut inner = self.shared.lock();
        let device = &mut inner.device;
        let state = device
            .status
            .get("input:0")
            .and_then(|input| input.get("state"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut patch = Map::new();
        patch.insert("input:0".to_owned(), json!({ "state": !state }));
        patch.insert("switch:0".to_owned(), json!({ "output": !state }));
        crate::model::overlay(&mut device.status, &patch);
    }

    /// Someone else puts a password on it.
    pub fn take_with_password(&self, password: &str) {
        self.shared.lock().device.password = Some(password.to_owned());
    }

    /// Someone changes `what` on it (see [`MockDevice::changed`]).
    pub fn someone_changes(&self, what: &'static str) {
        let mut inner = self.shared.lock();
        if let Some(fresh) = &mut inner.device.fresh {
            fresh.changed.push(what);
        }
        if what == "mqtt" {
            inner.device.config.insert(
                "mqtt".to_owned(),
                json!({ "enable": true, "server": "broker.example:1883" }),
            );
        }
    }

    /// Its `ha1`, once `Shelly.SetAuth` gave it one.
    pub fn ha1(&self) -> Option<String> {
        self.shared.lock().device.ha1.clone()
    }

    /// Whether its access point, and its RPC over Bluetooth, are on.
    pub fn open_ways(&self) -> (bool, bool) {
        self.shared
            .lock()
            .device
            .fresh
            .as_ref()
            .map_or((false, false), |fresh| (fresh.ap, fresh.ble_rpc))
    }

    /// Whether its cloud connection is on.
    pub fn cloud_on(&self) -> bool {
        self.shared
            .lock()
            .device
            .fresh
            .as_ref()
            .is_none_or(|fresh| fresh.cloud)
    }

    /// Unplugged (`true`): stops answering, closes its push channel.
    /// Plugged in again (`false`).
    pub fn set_away(&self, away: bool) {
        self.shared.lock().away = away;
        if away {
            self.shared
                .generation
                .send_modify(|generation| *generation += 1);
        }
    }

    /// Without a push channel (`false`): its WebSocket is refused.
    pub fn set_push(&self, push: bool) {
        self.shared.lock().push = push;
        if !push {
            self.shared
                .generation
                .send_modify(|generation| *generation += 1);
        }
    }

    /// Another device takes this address (a new id).
    pub fn replace_with(&self, id: &str) {
        id.clone_into(&mut self.shared.lock().device.id);
    }

    /// Every nonce given out expires: the next proof with one gets
    /// `stale=true`.
    pub fn expire_nonce(&self) {
        let mut inner = self.shared.lock();
        let expired: Vec<String> = inner.nonces.drain().map(|(nonce, _)| nonce).collect();
        inner.expired.extend(expired);
    }

    /// Method `method` fails from now on (`true`), or works again.
    pub fn fail(&self, method: &str, failing: bool) {
        let mut inner = self.shared.lock();
        inner.failing.retain(|m| m != method);
        if failing {
            inner.failing.push(method.to_owned());
        }
    }

    /// Whether the device has paired sensor `addr` (a `bthomedevice`).
    pub fn has_blu(&self, addr: &str) -> bool {
        blu_device_key(&self.shared.lock().device, addr).is_some()
    }

    /// The values sensor `addr` is reported with (`bthomesensor` objects).
    pub fn blu_values(&self, addr: &str) -> Vec<u64> {
        let inner = self.shared.lock();
        let mut values: Vec<u64> = inner
            .device
            .dynamic
            .iter()
            .filter(|(key, c)| {
                key.starts_with("bthomesensor:")
                    && c["config"].get("addr").and_then(Value::as_str) == Some(addr)
            })
            .filter_map(|(_, c)| c["config"].get("obj_id").and_then(Value::as_u64))
            .collect();
        values.sort_unstable();
        values
    }

    /// The device's clock now (Unix seconds), as it stamps what it hears.
    pub fn clock(&self) -> f64 {
        (unix_now() + self.shared.lock().device.clock.unwrap_or(0.0)).round()
    }

    /// Sensor `addr` speaks: each `(obj_id, value)` is a value it sends
    /// (`1`, its battery, goes to the sensor itself), stamped now, and the
    /// clients that listen are told.
    pub fn hear(&self, addr: &str, values: &[(u64, Value)]) {
        let now = self.clock();
        let mut patch = Map::new();
        {
            let inner = self.shared.lock();
            let device = &inner.device;
            for (key, component) in &device.dynamic {
                let config = &component["config"];
                if config.get("addr").and_then(Value::as_str) != Some(addr) {
                    continue;
                }
                if key.starts_with("bthomedevice:") {
                    let packet = device.status[key]["packet_id"].as_u64().unwrap_or(0) + 1;
                    let mut fields = json!({ "last_updated_ts": now, "packet_id": packet });
                    if let Some((_, battery)) = values.iter().find(|(obj, _)| *obj == 1) {
                        fields["battery"] = battery.clone();
                    }
                    patch.insert(key.clone(), fields);
                } else if let Some((_, value)) = values
                    .iter()
                    .find(|(obj, _)| Some(*obj) == config.get("obj_id").and_then(Value::as_u64))
                {
                    patch.insert(
                        key.clone(),
                        json!({ "value": value, "last_updated_ts": now }),
                    );
                }
            }
        }
        let mut inner = self.shared.lock();
        crate::model::overlay(&mut inner.device.status, &patch);
        drop(inner);
        let _ = self.shared.notify.send(patch);
    }

    /// Sensor `addr` was last heard `seconds` ago (nobody is told: only a
    /// fresh reading sees it).
    pub fn heard_ago(&self, addr: &str, seconds: f64) {
        let at = self.clock() - seconds;
        let keys: Vec<String> = {
            let inner = self.shared.lock();
            inner
                .device
                .dynamic
                .iter()
                .filter(|(_, c)| c["config"].get("addr").and_then(Value::as_str) == Some(addr))
                .map(|(key, _)| key.clone())
                .collect()
        };
        for key in keys {
            self.change_quietly(&key, json!({ "last_updated_ts": at }));
        }
    }

    /// The device reports errors for sensor `addr` (such as
    /// `decrypt_failed`), and tells the clients that listen.
    pub fn blu_errors(&self, addr: &str, errors: &[&str]) {
        let key = {
            let inner = self.shared.lock();
            inner.device.dynamic.iter().find_map(|(key, c)| {
                (key.starts_with("bthomedevice:")
                    && c["config"].get("addr").and_then(Value::as_str) == Some(addr))
                .then(|| key.clone())
            })
        };
        if let Some(key) = key {
            self.change(&key, json!({ "errors": errors }));
        }
    }

    /// A moving cover reaches where it was going.
    pub fn finish_moving(&self, key: &str) {
        let part = self.part(key);
        let target = part.get("target_pos").and_then(Value::as_u64);
        let state = part
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("stopped");
        let (state, position) = match (state, target) {
            (_, Some(100)) | ("opening", None) => ("open", 100),
            (_, Some(0)) | ("closing", None) => ("closed", 0),
            (_, Some(other)) => ("stopped", other),
            (other, None) => (
                other,
                part.get("current_pos").and_then(Value::as_u64).unwrap_or(0),
            ),
        };
        let mut fields = json!({ "state": state, "target_pos": null });
        if part.get("pos_control").and_then(Value::as_bool) == Some(true) {
            fields["current_pos"] = position.into();
        }
        self.change(key, fields);
    }
}

/// What a request asked, and who asks.
struct Asked {
    id: Value,
    src: Option<String>,
    method: String,
    params: Value,
}

fn asked(frame: &Value) -> Option<Asked> {
    Some(Asked {
        id: frame.get("id").cloned().unwrap_or(Value::Null),
        src: frame.get("src").and_then(Value::as_str).map(str::to_owned),
        method: frame.get("method")?.as_str()?.to_owned(),
        params: frame.get("params").cloned().unwrap_or(Value::Null),
    })
}

/// A new nonce for a challenge.
fn challenge_nonce(inner: &mut Inner, shared: &Shared) -> String {
    let nonce = shared.new_nonce();
    inner.nonces.insert(nonce.clone(), 0);
    nonce
}

/// The device's challenge text for its WebSocket (the "Authentication"
/// page's error frame).
fn ws_challenge(inner: &mut Inner, shared: &Shared) -> String {
    let nonce = challenge_nonce(inner, shared);
    json!({
        "auth_type": "digest",
        "nonce": nonce,
        "realm": inner.device.id,
        "algorithm": "SHA-256",
    })
    .to_string()
}

/// Checks a proof: the nonce is the current one, its count goes up, the
/// response is right. `Err(stale)` when it is not accepted.
fn check(
    inner: &mut Inner,
    nonce: &str,
    nc: &str,
    cnonce: &str,
    response: &str,
    method: &str,
    uri: &str,
) -> Result<(), bool> {
    let ha1 = match (&inner.device.ha1, &inner.device.password) {
        (Some(ha1), _) => ha1.clone(),
        (None, Some(password)) => digest::ha1(digest::USER, &inner.device.id, password),
        (None, None) => return Ok(()),
    };
    let expected = digest::response(&ha1, nonce, nc, cnonce, method, uri);
    if expected != response {
        inner.refused_passwords += 1;
        return Err(false);
    }
    if inner.expired.iter().any(|old| old == nonce) {
        return Err(true);
    }
    let count = u64::from_str_radix(nc, 16).map_err(|_| false)?;
    let Some(last) = inner.nonces.get_mut(nonce) else {
        return Err(false);
    };
    if count <= *last {
        return Err(false);
    }
    *last = count;
    Ok(())
}

fn status_frame(device: &MockDevice) -> Value {
    let mut status = device.status.clone();
    if let Some(Value::Object(sys)) = status.get_mut("sys")
        && sys.contains_key("unixtime")
    {
        let unixtime = device
            .clock
            .map_or(Value::Null, |offset| (unix_now() + offset).round().into());
        sys.insert("unixtime".to_owned(), unixtime);
    }
    Value::Object(status)
}

/// `Shelly.GetComponents`: the dynamic components (only those are asked
/// for), a page of them from `offset`, with their settings if asked.
fn components_page(device: &MockDevice, params: &Value) -> Value {
    let offset = params
        .get("offset")
        .and_then(Value::as_u64)
        .and_then(|offset| usize::try_from(offset).ok())
        .unwrap_or(0);
    let with_config = params
        .get("include")
        .and_then(Value::as_array)
        .is_some_and(|include| include.iter().any(|i| i == "config"));
    let page: Vec<Value> = device
        .dynamic
        .iter()
        .skip(offset)
        .take(PAGE)
        .map(|(key, component)| {
            let mut entry = json!({ "key": key });
            if with_config {
                entry["config"] = component["config"].clone();
            }
            if let Some(attrs) = component.get("attrs") {
                entry["attrs"] = attrs.clone();
            }
            entry
        })
        .collect();
    json!({
        "components": page,
        "cfg_rev": device.status.get("sys").and_then(|sys| sys.get("cfg_rev")).cloned().unwrap_or(Value::Null),
        "offset": offset,
        "total": device.dynamic.len(),
    })
}

/// Runs one request on the device. `Err((code, message))` like the
/// documented error frames.
fn run(
    inner: &mut Inner,
    shared: &Shared,
    method: &str,
    params: &Value,
) -> Result<Value, (i64, String)> {
    if inner.failing.iter().any(|m| m == method) {
        return Err((-1, "Internal error".to_owned()));
    }
    if method == "Shelly.SetAuth" {
        // As the "Shelly" page describes it: `user` is always `admin`, the
        // realm its id; only `ha1` is kept (`null` takes the password off).
        let realm = params.get("realm").and_then(Value::as_str);
        if params.get("user").and_then(Value::as_str) != Some(digest::USER)
            || realm != Some(inner.device.id.as_str())
        {
            return Err((-103, "Invalid argument".to_owned()));
        }
        inner.device.ha1 = params.get("ha1").and_then(Value::as_str).map(str::to_owned);
        inner.device.password = None;
        return Ok(Value::Null);
    }
    if inner.device.fresh.is_some() && set_up_method(method) {
        let joined = |inner: &Inner| {
            inner
                .device
                .fresh
                .as_ref()
                .and_then(|fresh| fresh.joined)
                .is_some()
        };
        let before = joined(inner);
        let result = set_up(&mut inner.device, method, params)?;
        if joined(inner) && !before {
            // On the network now: it answers there.
            inner.away = false;
        }
        return Ok(result);
    }
    let id = params.get("id").and_then(Value::as_u64).unwrap_or(0);
    let key_of = |kind: &str| format!("{kind}:{id}");
    let bad_id = || (-105, format!("Bad id={id}"));
    let device = &mut inner.device;
    let mut patch = Map::new();
    let result = match method {
        "Shelly.GetDeviceInfo" => {
            let mut info = json!({
                "id": device.id,
                "mac": "000000000001",
                "model": device.model,
                "gen": device.generation,
                "fw_id": format!("20241011-114455/{}-g6d2a586", device.firmware),
                "ver": device.firmware,
                "app": device.app,
                "auth_en": device.protected(),
                "auth_domain": device.protected().then(|| device.id.clone()),
            });
            if let Some(fresh) = &device.fresh {
                info["mac"] = fresh.mac_text().into();
                if let Some(provision) = fresh.provision() {
                    info["provision"] = provision.into();
                }
            }
            info
        }
        "Shelly.GetStatus" => status_frame(device),
        "Shelly.GetConfig" => Value::Object(device.config.clone()),
        "Shelly.GetComponents" => components_page(device, params),
        "Switch.Set" | "Switch.Toggle" => {
            let key = key_of("switch");
            let part = device.status.get(&key).ok_or_else(bad_id)?;
            let was_on = part.get("output").and_then(Value::as_bool).unwrap_or(false);
            let on = if method == "Switch.Toggle" {
                !was_on
            } else {
                params
                    .get("on")
                    .and_then(Value::as_bool)
                    .ok_or((-103, "Missing argument 'on'".to_owned()))?
            };
            let mut fields = json!({ "output": on, "source": "http" });
            if part.get("apower").is_some() {
                fields["apower"] = if on { device.load_w } else { 0.0 }.into();
            }
            patch.insert(key, fields);
            json!({ "was_on": was_on })
        }
        "Light.Set" | "Light.Toggle" => {
            let key = key_of("light");
            let part = device.status.get(&key).ok_or_else(bad_id)?;
            let was_on = part.get("output").and_then(Value::as_bool).unwrap_or(false);
            let mut fields = json!({ "source": "http" });
            if method == "Light.Toggle" {
                fields["output"] = (!was_on).into();
            } else {
                if let Some(on) = params.get("on").and_then(Value::as_bool) {
                    fields["output"] = on.into();
                }
                if let Some(brightness) = params.get("brightness").and_then(Value::as_u64) {
                    if brightness > 100 {
                        return Err((-103, "Invalid argument 'brightness'".to_owned()));
                    }
                    fields["brightness"] = brightness.into();
                }
            }
            patch.insert(key, fields);
            Value::Null
        }
        "Cover.Open" | "Cover.Close" | "Cover.Stop" | "Cover.GoToPosition" => {
            let key = key_of("cover");
            let part = device.status.get(&key).ok_or_else(bad_id)?;
            let calibrated = part.get("pos_control").and_then(Value::as_bool) == Some(true);
            let current = part.get("current_pos").and_then(Value::as_u64).unwrap_or(0);
            let fields = match method {
                "Cover.Open" => {
                    json!({ "state": "opening", "source": "http", "last_direction": "open" })
                }
                "Cover.Close" => {
                    json!({ "state": "closing", "source": "http", "last_direction": "close" })
                }
                "Cover.Stop" => json!({ "state": "stopped", "source": "http", "target_pos": null }),
                _ => {
                    if !calibrated {
                        return Err((-103, "Cover not calibrated".to_owned()));
                    }
                    let pos = params
                        .get("pos")
                        .and_then(Value::as_u64)
                        .filter(|pos| *pos <= 100)
                        .ok_or((-103, "Invalid argument 'pos'".to_owned()))?;
                    let state = if pos >= current { "opening" } else { "closing" };
                    json!({ "state": state, "source": "http", "target_pos": pos })
                }
            };
            patch.insert(key, fields);
            Value::Null
        }
        "BTHome.StartDeviceDiscovery" => {
            // The documentation's `device_discovered` and `discovery_done`.
            let ts = unix_now();
            for nearby in &device.nearby {
                let _ = shared.events.send(json!({
                    "component": "bthome",
                    "event": "device_discovered",
                    "device": {
                        "addr": nearby.addr,
                        "local_name": nearby.local_name,
                        "rssi": nearby.rssi,
                        "encrypted": nearby.encrypted,
                        "shelly_mfdata": { "flags": 25, "model_id": nearby.model_id, "mac": nearby.addr },
                    },
                    "ts": ts,
                }));
            }
            let _ = shared.events.send(json!({
                "component": "bthome",
                "event": "discovery_done",
                "device_count": device.nearby.len(),
                "ts": ts,
            }));
            Value::Null
        }
        "BTHome.AddDevice" => {
            let addr = params
                .get("config")
                .and_then(|c| c.get("addr"))
                .and_then(Value::as_str)
                .ok_or((-103, "Missing argument 'addr'".to_owned()))?
                .to_owned();
            if blu_device_key(device, &addr).is_some() {
                return Err((-103, "Device already exists".to_owned()));
            }
            let id = free_dynamic_id(device, "bthomedevice");
            let key = format!("bthomedevice:{id}");
            let model_id = device
                .nearby
                .iter()
                .find(|n| n.addr == addr)
                .map_or(0, |n| n.model_id);
            let mut status = object(BTHOMEDEVICE);
            status.insert("id".to_owned(), id.into());
            status.insert("last_updated_ts".to_owned(), unix_now().round().into());
            let config = json!({ "id": id, "addr": addr, "name": null, "meta": null });
            device.config.insert(key.clone(), config.clone());
            device.dynamic.insert(
                key.clone(),
                json!({ "config": config, "attrs": { "model_id": model_id } }),
            );
            patch.insert(key.clone(), Value::Object(status));
            patch.insert("sys".to_owned(), json!({ "cfg_rev": next_rev(device) }));
            json!({ "added": key })
        }
        "BTHomeDevice.GetKnownObjects" => {
            let key = key_of("bthomedevice");
            let addr = device
                .dynamic
                .get(&key)
                .and_then(|c| c["config"].get("addr"))
                .and_then(Value::as_str)
                .ok_or_else(bad_id)?
                .to_owned();
            let nearby = device.nearby.iter().find(|n| n.addr == addr);
            let mut sent: Vec<u64> = vec![1];
            if let Some(nearby) = nearby.filter(|n| n.spoke) {
                let documented = crate::blu::model(nearby.model_id).map_or(&[][..], |m| m.objects);
                sent.extend(documented.iter().map(|obj| u64::from(*obj)));
            }
            let objects: Vec<Value> = sent
                .into_iter()
                .map(|obj_id| {
                    let component = device.dynamic.iter().find_map(|(k, c)| {
                        (k.starts_with("bthomesensor:")
                            && c["config"].get("addr").and_then(Value::as_str) == Some(&addr)
                            && c["config"].get("obj_id").and_then(Value::as_u64) == Some(obj_id))
                        .then(|| k.clone())
                    });
                    json!({ "obj_id": obj_id, "idx": 0, "component": component })
                })
                .collect();
            json!({ "id": id, "objects": objects })
        }
        "BTHome.AddSensor" => {
            let config = params.get("config").cloned().unwrap_or(Value::Null);
            let addr = config
                .get("addr")
                .and_then(Value::as_str)
                .ok_or((-103, "Missing argument 'addr'".to_owned()))?
                .to_owned();
            let obj_id = config
                .get("obj_id")
                .and_then(Value::as_u64)
                .ok_or((-103, "Missing argument 'obj_id'".to_owned()))?;
            let idx = config.get("idx").and_then(Value::as_u64).unwrap_or(0);
            if blu_device_key(device, &addr).is_none() {
                return Err((-103, "BTHomeDevice must be created first".to_owned()));
            }
            let id = free_dynamic_id(device, "bthomesensor");
            let key = format!("bthomesensor:{id}");
            let config = json!({ "id": id, "addr": addr, "name": null, "obj_id": obj_id, "idx": idx, "meta": null });
            device.config.insert(key.clone(), config.clone());
            device
                .dynamic
                .insert(key.clone(), json!({ "config": config }));
            patch.insert(key.clone(), json!({ "id": id, "value": null }));
            patch.insert("sys".to_owned(), json!({ "cfg_rev": next_rev(device) }));
            json!({ "added": key })
        }
        "BTHome.DeleteDevice" => {
            let key = key_of("bthomedevice");
            if device.dynamic.remove(&key).is_none() {
                return Err(bad_id());
            }
            device.config.remove(&key);
            patch.insert(key, Value::Null);
            patch.insert("sys".to_owned(), json!({ "cfg_rev": next_rev(device) }));
            Value::Null
        }
        other => return Err((-114, format!("Method {other} not found"))),
    };
    if !patch.is_empty() {
        crate::model::overlay(&mut device.status, &patch);
        let _ = shared.notify.send(patch);
    }
    Ok(result)
}

/// The requests a device out of its box answers besides the everyday ones.
fn set_up_method(method: &str) -> bool {
    matches!(
        method,
        "WiFi.Scan"
            | "WiFi.SetConfig"
            | "WiFi.GetStatus"
            | "WiFi.GetConfig"
            | "Cloud.SetConfig"
            | "Input.GetStatus"
            | "Switch.GetStatus"
            | "Script.List"
            | "Webhook.List"
            | "Schedule.List"
            | "KVS.List"
            | "Sys.GetStatus"
            | "Matter.GetStatus"
            | "BLE.GetConfig"
            | "BLE.SetConfig"
    )
}

/// Answers a set-up request of a device out of its box, as Shelly's pages
/// describe the answers (`WiFi`, `Cloud`, `Input`, `Script`, `Webhook`,
/// `Schedule`, `KVS`, `Sys`, `BLE`).
fn set_up(device: &mut MockDevice, method: &str, params: &Value) -> Result<Value, (i64, String)> {
    let id = params.get("id").and_then(Value::as_u64).unwrap_or(0);
    let Some(fresh) = device.fresh.as_mut() else {
        return Err((-114, format!("Method {method} not found")));
    };
    let changed = fresh.changed.clone();
    let has = |what: &str| changed.contains(&what);
    Ok(match method {
        "WiFi.Scan" => json!({ "results": fresh.networks }),
        "WiFi.SetConfig" => {
            let config = params.get("config").cloned().unwrap_or(Value::Null);
            if let Some(sta) = config.get("sta") {
                let ssid = sta
                    .get("ssid")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let pass = sta.get("pass").and_then(Value::as_str).map(str::to_owned);
                fresh.told = Some((ssid, pass, tokio::time::Instant::now()));
                fresh.joined = None;
            }
            if let Some(enable) = config.pointer("/ap/enable").and_then(Value::as_bool) {
                fresh.ap = enable;
            }
            json!({ "restart_required": false })
        }
        "WiFi.GetStatus" => {
            let status = fresh.wifi_status();
            let ssid = fresh.told.as_ref().map(|(ssid, ..)| ssid.clone());
            if status == "got ip" {
                json!({ "sta_ip": fresh.sta_ip, "status": status, "ssid": ssid, "rssi": -58 })
            } else {
                json!({ "sta_ip": null, "status": status, "ssid": ssid, "rssi": 0 })
            }
        }
        "WiFi.GetConfig" => json!({
            "ap": {
                "ssid": device.id,
                "is_open": !has("ap_password"),
                "enable": fresh.ap,
                "range_extender": { "enable": false },
            },
            "sta": {
                "ssid": fresh.told.as_ref().map(|(ssid, ..)| ssid.clone()),
                "is_open": false,
                "enable": fresh.told.is_some(),
            },
            "sta1": { "ssid": if has("sta1") { Value::from("Elsewhere") } else { Value::Null }, "enable": has("sta1") },
        }),
        "Cloud.SetConfig" => {
            if let Some(enable) = params.pointer("/config/enable").and_then(Value::as_bool) {
                fresh.cloud = enable;
                device.config.insert(
                    "cloud".to_owned(),
                    json!({ "enable": enable, "server": "shelly-cloud.example:6022/jrpc" }),
                );
            }
            json!({ "restart_required": false })
        }
        "Input.GetStatus" | "Switch.GetStatus" => {
            let kind = if method == "Input.GetStatus" {
                "input"
            } else {
                "switch"
            };
            device
                .status
                .get(&format!("{kind}:{id}"))
                .cloned()
                .ok_or((-105, format!("Bad id={id}")))?
        }
        "Script.List" => json!({
            "scripts": if has("script") { vec![json!({ "id": 1, "name": "added", "enable": true, "running": true })] } else { Vec::new() },
        }),
        "Webhook.List" => json!({
            "hooks": if has("webhook") { vec![json!({ "id": 1, "event": "input.toggle_on", "enable": true })] } else { Vec::new() },
            "rev": 0,
        }),
        "Schedule.List" => json!({
            "jobs": if has("schedule") { vec![json!({ "id": 1, "enable": true, "timespec": "0 0 * * * *" })] } else { Vec::new() },
            "rev": 0,
        }),
        "KVS.List" => json!({
            "keys": if has("kvs") { json!({ "added": { "etag": "x" } }) } else { json!({}) },
            "rev": 0,
        }),
        "Sys.GetStatus" => {
            let mut sys = device.status.get("sys").cloned().unwrap_or(json!({}));
            sys["default_config"] = json!({ "exists": has("default_config") });
            sys
        }
        "BLE.GetConfig" => json!({ "enable": true, "rpc": { "enable": fresh.ble_rpc } }),
        "BLE.SetConfig" => {
            if let Some(enable) = params
                .pointer("/config/rpc/enable")
                .and_then(Value::as_bool)
            {
                fresh.ble_rpc = enable;
            }
            json!({ "restart_required": false })
        }
        // No Matter component on this model.
        _ => return Err((-114, format!("Method {method} not found"))),
    })
}

/// The `bthomedevice` key of sensor `addr`, if paired.
fn blu_device_key(device: &MockDevice, addr: &str) -> Option<String> {
    device.dynamic.iter().find_map(|(key, c)| {
        (key.starts_with("bthomedevice:")
            && c["config"].get("addr").and_then(Value::as_str) == Some(addr))
        .then(|| key.clone())
    })
}

/// The first free id from 200 for a new `kind` component.
fn free_dynamic_id(device: &MockDevice, kind: &str) -> u64 {
    (200..300)
        .find(|id| !device.dynamic.contains_key(&format!("{kind}:{id}")))
        .unwrap_or(299)
}

/// The settings changed: the next revision.
fn next_rev(device: &MockDevice) -> u64 {
    device
        .status
        .get("sys")
        .and_then(|sys| sys.get("cfg_rev"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        + 1
}

fn answer(inner: &Inner, asked: &Asked, result: Result<Value, (i64, String)>) -> Value {
    let mut frame = json!({ "id": asked.id, "src": inner.device.id });
    if let Some(src) = &asked.src {
        frame["dst"] = src.clone().into();
    }
    match result {
        Ok(result) => frame["result"] = result,
        Err((code, message)) => frame["error"] = json!({ "code": code, "message": message }),
    }
    frame
}

/// A plain-HTTP request this device answers with a redirect to HTTPS, if it
/// does (`websocket`: the WebSocket's upgrade).
fn redirect(served: &Served, websocket: bool) -> Option<Response> {
    if served.secure {
        return None;
    }
    let shared = &served.shared;
    let port = shared.https.as_ref()?.port;
    let (style, which) = shared.lock().device.https?;
    let redirects = match which {
        Redirected::All => true,
        Redirected::OnlyRpc => !websocket,
        Redirected::OnlyWebSocket => websocket,
    };
    if !redirects {
        return None;
    }
    shared.redirected.fetch_add(1, Ordering::SeqCst);
    let (status, location) = match style {
        Redirect::Moved => (
            StatusCode::MOVED_PERMANENTLY,
            format!("https://127.0.0.1:{port}/rpc"),
        ),
        Redirect::Permanent => (
            StatusCode::PERMANENT_REDIRECT,
            format!("https://127.0.0.1:{port}/"),
        ),
    };
    Some((status, [(header::LOCATION, location)]).into_response())
}

async fn http_rpc(State(served): State<Served>, headers: HeaderMap, body: Bytes) -> Response {
    let shared = Arc::clone(&served.shared);
    if shared.lock().away {
        std::future::pending::<()>().await;
    }
    if let Some(redirect) = redirect(&served, false) {
        return redirect;
    }
    let channel = if served.secure { "https" } else { "http" };
    let Some(asked) = serde_json::from_slice::<Value>(&body)
        .ok()
        .as_ref()
        .and_then(asked)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut inner = shared.lock();
    let protected = inner.device.protected() && asked.method != "Shelly.GetDeviceInfo";
    let mut authenticated = false;
    if protected {
        let fields = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(digest::header_fields);
        let verdict = match &fields {
            None => Err(false),
            Some(fields) => {
                let field = |name: &str| fields.get(name).map(String::as_str).unwrap_or("");
                if field("username") != digest::USER
                    || field("realm") != inner.device.id
                    || field("qop") != "auth"
                {
                    Err(false)
                } else {
                    let (nonce, nc, cnonce, response, uri) = (
                        field("nonce").to_owned(),
                        field("nc").to_owned(),
                        field("cnonce").to_owned(),
                        field("response").to_owned(),
                        field("uri").to_owned(),
                    );
                    check(&mut inner, &nonce, &nc, &cnonce, &response, "POST", &uri)
                }
            }
        };
        match verdict {
            Ok(()) => authenticated = true,
            Err(stale) => {
                inner.calls.push(Call {
                    channel,
                    method: asked.method.clone(),
                    params: asked.params.clone(),
                    authenticated: false,
                });
                let nonce = challenge_nonce(&mut inner, &shared);
                let mut challenge = format!(
                    "Digest qop=\"auth\", realm=\"{}\", nonce=\"{nonce}\", algorithm=SHA-256",
                    inner.device.id
                );
                if stale {
                    challenge.push_str(", stale=true");
                }
                return (
                    StatusCode::UNAUTHORIZED,
                    [(header::WWW_AUTHENTICATE, challenge)],
                )
                    .into_response();
            }
        }
    }
    inner.calls.push(Call {
        channel,
        method: asked.method.clone(),
        params: asked.params.clone(),
        authenticated,
    });
    let result = run(&mut inner, &shared, &asked.method, &asked.params);
    let frame = answer(&inner, &asked, result);
    drop(inner);
    (
        [(header::CONTENT_TYPE, "application/json")],
        frame.to_string(),
    )
        .into_response()
}

async fn websocket(State(served): State<Served>, upgrade: WebSocketUpgrade) -> Response {
    let shared = Arc::clone(&served.shared);
    if let Some(redirect) = redirect(&served, true) {
        return redirect;
    }
    let (away, push) = {
        let inner = shared.lock();
        (inner.away, inner.push)
    };
    if away {
        std::future::pending::<()>().await;
    }
    if !push {
        return StatusCode::NOT_FOUND.into_response();
    }
    let secure = served.secure;
    upgrade.on_upgrade(move |socket| channel(socket, shared, secure))
}

/// Checks the `auth` object of a WebSocket frame.
fn ws_verdict(inner: &mut Inner, frame: &Value) -> Result<(), bool> {
    let Some(auth) = frame.get("auth") else {
        return Err(false);
    };
    let text = |name: &str| match auth.get(name) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    };
    if text("username") != digest::USER
        || text("realm") != inner.device.id
        || text("algorithm") != "SHA-256"
    {
        return Err(false);
    }
    check(
        inner,
        &text("nonce"),
        &text("nc"),
        &text("cnonce"),
        &text("response"),
        "dummy_method",
        "dummy_uri",
    )
}

async fn channel(socket: WebSocket, shared: Arc<Shared>, secure: bool) {
    let name = if secure { "wss" } else { "ws" };
    let _open = Open::new(&shared.open_channels);
    let (mut tx, mut rx) = socket.split();
    let mut notifications = shared.notify.subscribe();
    let mut events = shared.events.subscribe();
    let mut generation = shared.generation.subscribe();
    // Notifications go to the `src` of the first request.
    let mut listener: Option<String> = None;
    loop {
        tokio::select! {
            message = rx.next() => {
                let text = match message {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                    Some(Ok(_)) => continue,
                };
                let Ok(frame) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                let Some(asked) = asked(&frame) else { continue };
                let reply = {
                    let mut inner = shared.lock();
                    let protected =
                        inner.device.protected() && asked.method != "Shelly.GetDeviceInfo";
                    let verdict = if protected { ws_verdict(&mut inner, &frame) } else { Ok(()) };
                    inner.calls.push(Call {
                        channel: name,
                        method: asked.method.clone(),
                        params: asked.params.clone(),
                        authenticated: protected && verdict.is_ok(),
                    });
                    match verdict {
                        Ok(()) => {
                            if listener.is_none() {
                                listener.clone_from(&asked.src);
                            }
                            let result = run(&mut inner, &shared, &asked.method, &asked.params);
                            answer(&inner, &asked, result)
                        }
                        Err(_) => {
                            let message = ws_challenge(&mut inner, &shared);
                            answer(&inner, &asked, Err((401, message)))
                        }
                    }
                };
                if tx.send(Message::Text(reply.to_string().into())).await.is_err() {
                    return;
                }
            }
            patch = notifications.recv() => {
                let Ok(mut patch) = patch else { continue };
                let Some(dst) = listener.clone() else { continue };
                patch.insert("ts".to_owned(), 1_631_186_545.04.into());
                let src = shared.lock().device.id.clone();
                let frame = json!({ "src": src, "dst": dst, "method": "NotifyStatus", "params": patch });
                if tx.send(Message::Text(frame.to_string().into())).await.is_err() {
                    return;
                }
            }
            event = events.recv() => {
                let Ok(event) = event else { continue };
                let Some(dst) = listener.clone() else { continue };
                let src = shared.lock().device.id.clone();
                let frame = json!({ "src": src, "dst": dst, "method": "NotifyEvent",
                                    "params": { "ts": unix_now(), "events": [event] } });
                if tx.send(Message::Text(frame.to_string().into())).await.is_err() {
                    return;
                }
            }
            changed = generation.changed() => {
                if changed.is_err() { return; }
                let _ = tx.close().await;
                return;
            }
        }
    }
}
