//! What the Shelly devices of the home hear from BLU sensors, and how it
//! reaches each sensor's driver.
//!
//! - A device's own driver (the "gateway") reads its `bthomedevice` and
//!   `bthomesensor` components from the status it already reads
//!   (`Shelly.GetStatus`, `NotifyStatus`), learns which sensor each one is
//!   from `Shelly.GetComponents` (their `addr`, `obj_id`, `idx`, read again
//!   only when the device's settings change), and turns the time stamps
//!   into the hub's clock ([`Ears`]).
//! - It tells a [`Hearing`] what it hears; each sensor's driver asks the
//!   [`Hearing`] for its own address and gets the newest reading of each
//!   part from every gateway that is answering ([`View`]).
//!
//! Time: a gateway stamps each packet with its own clock
//! (`last_updated_ts`, Unix seconds). The difference between its clock and
//! the hub's comes with every full status (`sys.unixtime`), so "when was
//! it heard" is right even when the two clocks disagree. A gateway that
//! does not know the time (`sys.unixtime` is `null`, as without internet)
//! gives stamps nobody can date: a reading then counts only from the moment
//! VESTA sees its stamp change, never from before.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::sync::watch;
use tokio::time::Instant;
use vesta_core::CapabilityState;

use super::{BluAddr, Part};
use crate::config::Address;
use crate::http::Http;
use crate::rpc::{Failure, Request};

/// Most pages of `Shelly.GetComponents` read (a device holds at most 100
/// dynamic components, ids 200–299).
const MAX_PAGES: usize = 20;
/// An unknown component appears: its settings are read again, at most this
/// often.
const REREAD_EVERY: Duration = Duration::from_secs(60);
/// After a failed read of the settings, wait this long.
const RETRY_AFTER: Duration = Duration::from_secs(10);
/// After a good one, the settings change again (a sensor just paired): read
/// them again, but never more often than this.
const REREAD_AFTER: Duration = Duration::from_secs(2);
/// A stamp at most this far ahead of the hub's clock is taken as now (the
/// two clocks are a second apart at best); further ahead, it cannot be
/// dated.
const FUTURE_SLACK: f64 = 120.0;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the device's status holds BLU sensors.
pub(crate) fn has_blu(status: &Map<String, Value>) -> bool {
    status.keys().any(|key| is_blu_key(key))
}

fn is_blu_key(key: &str) -> bool {
    key.starts_with("bthomedevice:") || key.starts_with("bthomesensor:")
}

/// Whether a `NotifyStatus` is about BLU sensors (or the device's settings,
/// which may have added one).
pub(crate) fn touches(patch: &Map<String, Value>) -> bool {
    patch.keys().any(|key| is_blu_key(key))
        || patch
            .get("sys")
            .is_some_and(|sys| sys.get("cfg_rev").is_some())
}

/// One sensor a device knows (a `bthomedevice` component's settings).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BluDevice {
    pub addr: BluAddr,
    /// Its name in the Shelly app, if it was given one.
    pub name: Option<String>,
    /// `attrs.model_id` (`0` is "not known").
    pub model: Option<u16>,
    /// `attrs.model_idname` (since firmware 2.2.0), such as `SBDW-002C`.
    pub model_name: Option<String>,
}

/// Which sensor each of a device's BTHome components is, from
/// `Shelly.GetComponents`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct GatewayMap {
    /// `bthomedevice:<id>` → the sensor.
    pub devices: BTreeMap<String, BluDevice>,
    /// `bthomesensor:<id>` → its sensor, object id and index.
    pub sensors: BTreeMap<String, (BluAddr, u64, u64)>,
    /// Every component the read listed, kept or not (so one that cannot be
    /// read is not asked about again and again).
    pub keys: BTreeSet<String>,
    /// The device's settings revision it was read at.
    pub rev: Option<u64>,
}

impl GatewayMap {
    /// Reads one page of `Shelly.GetComponents` (`components`, with
    /// `config` and `attrs`). Returns how many components it held. Only
    /// the address, object, index, name and model are kept: whatever else
    /// a component's settings hold (an encryption key, should a device ever
    /// show it) is never copied.
    fn read_page(&mut self, page: &Value) -> usize {
        if let Some(rev) = page.get("cfg_rev").and_then(Value::as_u64) {
            self.rev = Some(rev);
        }
        let Some(components) = page.get("components").and_then(Value::as_array) else {
            return 0;
        };
        for component in components {
            let Some(key) = component.get("key").and_then(Value::as_str) else {
                continue;
            };
            if self.keys.len() < 256 {
                self.keys.insert(key.to_owned());
            }
            let config = component.get("config").unwrap_or(&Value::Null);
            let Some(addr) = config
                .get("addr")
                .and_then(Value::as_str)
                .and_then(BluAddr::parse)
            else {
                continue;
            };
            if key.starts_with("bthomedevice:") {
                let attrs = component.get("attrs").unwrap_or(&Value::Null);
                self.devices.insert(
                    key.to_owned(),
                    BluDevice {
                        addr,
                        name: config
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        model: attrs
                            .get("model_id")
                            .and_then(Value::as_u64)
                            .and_then(|id| u16::try_from(id).ok())
                            .filter(|id| *id > 0),
                        model_name: attrs
                            .get("model_idname")
                            .and_then(Value::as_str)
                            .filter(|name| !name.is_empty())
                            .map(str::to_owned),
                    },
                );
            } else if key.starts_with("bthomesensor:")
                && let Some(obj_id) = config.get("obj_id").and_then(Value::as_u64)
            {
                let idx = config.get("idx").and_then(Value::as_u64).unwrap_or(0);
                self.sensors.insert(key.to_owned(), (addr, obj_id, idx));
            }
        }
        components.len()
    }

    /// The parts each sensor reports through this device: its values with
    /// a capability, and its battery when the device reports one.
    pub(crate) fn parts(&self, status: &Map<String, Value>) -> BTreeMap<BluAddr, Vec<Part>> {
        let mut parts: BTreeMap<BluAddr, Vec<Part>> = BTreeMap::new();
        for (key, device) in &self.devices {
            let entry = parts.entry(device.addr.clone()).or_default();
            if status
                .get(key)
                .and_then(|status| status.get("battery"))
                .is_some_and(|battery| !battery.is_null())
            {
                entry.push(Part::Battery);
            }
        }
        for (addr, obj_id, _) in self.sensors.values() {
            if let (Some(part), Some(entry)) = (Part::of_object(*obj_id), parts.get_mut(addr))
                && !entry.contains(&part)
            {
                entry.push(part);
            }
        }
        for entry in parts.values_mut() {
            entry.sort();
        }
        parts
    }
}

/// Reads which sensor each BTHome component of the device at `address` is
/// (`Shelly.GetComponents`, dynamic components only, every page), within
/// `limit` in all. Every page must come from the device `expect` when it
/// is known.
pub(crate) async fn read_map(
    http: &Http,
    address: &Address,
    expect: Option<&str>,
    limit: Duration,
) -> Result<GatewayMap, Failure> {
    tokio::time::timeout(limit, read_pages(http, address, expect))
        .await
        .map_err(|_| Failure::Timeout)?
}

async fn read_pages(
    http: &Http,
    address: &Address,
    expect: Option<&str>,
) -> Result<GatewayMap, Failure> {
    let mut map = GatewayMap::default();
    let mut offset: u16 = 0;
    for _ in 0..MAX_PAGES {
        let answer = http
            .call(address, Request::GetComponents { offset })
            .await?;
        if let (Some(expected), Some(src)) = (expect, answer.src.as_deref())
            && expected != src
        {
            return Err(Failure::Protocol(
                "a different device answers at this address".to_owned(),
            ));
        }
        let read = map.read_page(&answer.result);
        let total = answer
            .result
            .get("total")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        offset = offset.saturating_add(u16::try_from(read).unwrap_or(u16::MAX));
        if read == 0 || u64::from(offset) >= total {
            return Ok(map);
        }
    }
    Ok(map)
}

/// What one device heard from one sensor, in the hub's clock (Unix
/// seconds).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Heard {
    /// When it last heard anything from it; `None` when that cannot be
    /// told (a device without a clock, before the stamp changed).
    pub at: Option<f64>,
    /// The device hears it but cannot read it (`key_missing_or_bad`,
    /// `decrypt_failed`, `parse_failed`, `unencrypted_data`).
    pub trouble: bool,
    /// Each part's newest value, with when it was heard.
    pub readings: BTreeMap<Part, (CapabilityState, f64)>,
}

/// A gateway driver's side: the map of its components, its clock, and the
/// stamps seen so far.
#[derive(Debug, Default)]
pub(crate) struct Ears {
    map: Option<GatewayMap>,
    tried: Option<Instant>,
    /// The last read failed.
    failed: bool,
    /// The device's clock minus the hub's, in seconds, from its last full
    /// status; `None` while it does not know the time.
    offset: Option<f64>,
    /// Each component's last stamp and when (hub clock) it was heard.
    seen: HashMap<String, (f64, Option<f64>)>,
    /// Something was told to the [`Hearing`] (so it is told when it goes).
    pub(crate) told: bool,
}

/// The device's settings revision in its status (`sys.cfg_rev`).
fn rev(status: &Map<String, Value>) -> Option<u64> {
    status
        .get("sys")
        .and_then(|sys| sys.get("cfg_rev"))
        .and_then(Value::as_u64)
}

/// A component's last stamp: the documentation's table says
/// `last_update_ts`, its examples `last_updated_ts`; both are read.
fn stamp(status: &Value) -> Option<f64> {
    status
        .get("last_updated_ts")
        .or_else(|| status.get("last_update_ts"))
        .and_then(Value::as_f64)
        .filter(|ts| ts.is_finite() && *ts > 0.0)
}

impl Ears {
    /// A full status came: the device's clock against the hub's.
    pub(crate) fn clock(&mut self, status: &Map<String, Value>, now: f64) {
        self.offset = status
            .get("sys")
            .and_then(|sys| sys.get("unixtime"))
            .and_then(Value::as_f64)
            .filter(|t| t.is_finite() && *t > 0.0)
            // Whole seconds (`unixtime` is): the same packet keeps the same
            // date from one reading to the next, and wakes nobody.
            .map(|unixtime| (unixtime - now).round());
    }

    /// Whether the components' settings must be read (again): never read,
    /// the device's settings changed, or a component nobody knows appeared;
    /// never more often than a failure allows.
    pub(crate) fn needs_map(&self, status: &Map<String, Value>, now: Instant) -> bool {
        let since = |every: Duration| self.tried.is_none_or(|at| now.duration_since(at) >= every);
        let pause = if self.failed {
            RETRY_AFTER
        } else {
            REREAD_AFTER
        };
        let Some(map) = &self.map else {
            return since(pause);
        };
        if !self.current(status) {
            return since(pause);
        }
        let unknown = status
            .keys()
            .any(|key| is_blu_key(key) && !map.keys.contains(key));
        unknown && since(REREAD_EVERY)
    }

    /// Whether the map read matches the device's settings now: a map read
    /// before a sensor was swapped for another would put one sensor's
    /// values on the other.
    pub(crate) fn current(&self, status: &Map<String, Value>) -> bool {
        self.map
            .as_ref()
            .is_some_and(|map| map.rev.is_none() || rev(status).is_none() || map.rev == rev(status))
    }

    pub(crate) fn tried(&mut self, now: Instant) {
        self.tried = Some(now);
    }

    /// The read just tried failed: wait longer before the next.
    pub(crate) fn failed(&mut self) {
        self.failed = true;
    }

    /// A map read after `status`: it holds at least the settings of that
    /// status (its revision is the status's, so a revision the device
    /// counts differently never makes it read again and again).
    pub(crate) fn set_map(&mut self, mut map: GatewayMap, status: &Map<String, Value>) {
        if let Some(rev) = rev(status) {
            map.rev = Some(rev);
        }
        self.seen.retain(|key, _| map.keys.contains(key));
        self.map = Some(map);
        self.failed = false;
    }

    /// When (hub clock) the component `key` stamped `ts` was heard.
    fn heard_at(&mut self, key: &str, ts: Option<f64>, now: f64) -> Option<f64> {
        let ts = ts?;
        // On the device's clock; a stamp far ahead of now cannot be dated
        // (it would look heard "now" on every reading, forever).
        let dated = self
            .offset
            .map(|offset| ts - offset)
            .filter(|at| *at <= now + FUTURE_SLACK);
        let at = match dated {
            Some(at) => Some(at.min(now)),
            None => match self.seen.get(key) {
                Some((before, at)) if (*before - ts).abs() < f64::EPSILON => *at,
                // It changed while VESTA watched: heard just now.
                Some(_) => Some(now),
                // Seen for the first time, from a device without a clock:
                // it could be from any time.
                None => None,
            },
        };
        self.seen.insert(key.to_owned(), (ts, at));
        at
    }

    /// What the device hears, by sensor, from its `status`.
    pub(crate) fn hear(
        &mut self,
        status: &Map<String, Value>,
        now: f64,
    ) -> BTreeMap<BluAddr, Heard> {
        let mut heard: BTreeMap<BluAddr, Heard> = BTreeMap::new();
        let Some(map) = self.map.take() else {
            return heard;
        };
        self.hear_with(&map, status, now, &mut heard);
        self.map = Some(map);
        heard
    }

    fn hear_with(
        &mut self,
        map: &GatewayMap,
        status: &Map<String, Value>,
        now: f64,
        heard: &mut BTreeMap<BluAddr, Heard>,
    ) {
        for (key, device) in &map.devices {
            let Some(part) = status.get(key) else {
                continue;
            };
            let at = self.heard_at(key, stamp(part), now);
            let trouble = part
                .get("errors")
                .and_then(Value::as_array)
                .is_some_and(|errors| !errors.is_empty());
            let mut readings = BTreeMap::new();
            if let (Some(at), Some(battery)) = (at, part.get("battery").and_then(super::battery)) {
                readings.insert(Part::Battery, (battery.into(), at));
            }
            heard.insert(
                device.addr.clone(),
                Heard {
                    at,
                    trouble,
                    readings,
                },
            );
        }
        // Lowest index first: a sensor with two of the same kind shows the
        // first.
        let mut sensors: Vec<(&String, &(BluAddr, u64, u64))> = map.sensors.iter().collect();
        sensors.sort_by_key(|(_, (_, obj_id, idx))| (*idx, *obj_id));
        for (key, (addr, obj_id, _)) in sensors {
            let Some(part_status) = status.get(key) else {
                continue;
            };
            let at = self.heard_at(key, stamp(part_status), now);
            let (Some(part), Some(at), Some(sensor)) =
                (Part::of_object(*obj_id), at, heard.get_mut(addr))
            else {
                continue;
            };
            let Some(reading) = part_status.get("value").and_then(|v| part.reading(v)) else {
                continue;
            };
            sensor.at = Some(sensor.at.map_or(at, |known| known.max(at)));
            sensor.readings.entry(part).or_insert((reading, at));
        }
    }
}

/// What one gateway told.
#[derive(Debug, Clone, PartialEq)]
struct Told {
    sensors: BTreeMap<BluAddr, Heard>,
}

/// Where the Shelly devices of a home tell what they hear from BLU sensors,
/// and where the sensors' drivers listen. One per hub, shared by every
/// Shelly entry (see [`crate::factory`]).
#[derive(Debug)]
pub struct Hearing {
    /// By gateway driver (a number each driver gets), only while it
    /// answers.
    gateways: Mutex<HashMap<u64, Told>>,
    changed: watch::Sender<u64>,
    tokens: AtomicU64,
}

/// What every answering gateway hears from one sensor, together.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct View {
    /// Answering gateways that can read the sensor and heard it recently
    /// enough: only they count.
    pub gateways: usize,
    /// Answering gateways that know it but cannot read it.
    pub troubled: usize,
    /// When it was last heard (hub clock), by any that counts.
    pub at: Option<f64>,
    /// The newest reading of each part, by any that counts.
    pub readings: BTreeMap<Part, (CapabilityState, f64)>,
}

impl Hearing {
    pub fn new() -> Arc<Self> {
        let (changed, _) = watch::channel(0);
        Arc::new(Self {
            gateways: Mutex::new(HashMap::new()),
            changed,
            tokens: AtomicU64::new(1),
        })
    }

    /// A number for a new gateway driver.
    pub(crate) fn token(&self) -> u64 {
        self.tokens.fetch_add(1, Ordering::Relaxed)
    }

    fn bump(&self) {
        self.changed.send_modify(|version| *version += 1);
    }

    /// Gateway `token` answers and hears these sensors.
    pub(crate) fn tell(&self, token: u64, sensors: BTreeMap<BluAddr, Heard>) {
        let told = Told { sensors };
        let mut gateways = lock(&self.gateways);
        if gateways.get(&token) == Some(&told) {
            return;
        }
        gateways.insert(token, told);
        drop(gateways);
        self.bump();
    }

    /// Gateway `token` stopped answering, or is gone: nothing it heard
    /// counts any more.
    pub(crate) fn forget(&self, token: u64) {
        if lock(&self.gateways).remove(&token).is_some() {
            self.bump();
        }
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Everything heard from `addr`, newest first, by the gateways that
    /// heard it within `max_silence` of `now` (one that stopped hearing it
    /// cannot vouch for an old value while another hears it).
    pub(crate) fn view(&self, addr: &BluAddr, now: f64, max_silence: Duration) -> View {
        let since = now - max_silence.as_secs_f64();
        let gateways = lock(&self.gateways);
        let mut view = View::default();
        for told in gateways.values() {
            let Some(heard) = told.sensors.get(addr) else {
                continue;
            };
            if heard.trouble {
                view.troubled += 1;
                continue;
            }
            if heard.at.is_none_or(|at| at <= since) {
                continue;
            }
            view.gateways += 1;
            if let Some(at) = heard.at {
                view.at = Some(view.at.map_or(at, |known: f64| known.max(at)));
            }
            for (part, (reading, at)) in &heard.readings {
                let newer = view
                    .readings
                    .get(part)
                    .is_none_or(|(_, known)| *at > *known);
                if newer {
                    view.readings.insert(*part, (reading.clone(), *at));
                }
            }
        }
        view
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vesta_core::{ContactState, Percent};

    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    fn addr(last: u8) -> BluAddr {
        BluAddr::parse(&format!("00:00:5e:00:53:{last:02x}")).unwrap()
    }

    /// The documentation's `Shelly.GetComponents` example, its
    /// `BTHomeDevice.GetConfig` and `BTHomeSensor.GetConfig` examples, with
    /// placeholder addresses.
    fn documented_map() -> GatewayMap {
        let mut map = GatewayMap::default();
        let example: Value =
            serde_json::from_str(include_str!("../../fixtures/getcomponents-bthome.json")).unwrap();
        assert_eq!(map.read_page(&example), 3, "ble, a sensor, a boolean");
        assert_eq!(map.rev, Some(10));
        assert_eq!(
            map.sensors.get("bthomesensor:200"),
            Some(&(addr(0x46), 1, 0)),
            "obj_id 1 (battery), idx 0"
        );
        let device: Value =
            serde_json::from_str(include_str!("../../fixtures/bthomedevice-config.json")).unwrap();
        let sensor: Value =
            serde_json::from_str(include_str!("../../fixtures/bthomesensor-config.json")).unwrap();
        let page = json!({ "components": [
            { "key": "bthomedevice:200", "config": device, "attrs": { "model_id": 2, "model_idname": "SBDW-002C" } },
            { "key": "bthomesensor:201", "config": sensor },
        ] });
        assert_eq!(map.read_page(&page), 2);
        assert!(
            map.keys.contains("boolean:201"),
            "every key listed is known"
        );
        map
    }

    #[test]
    fn reads_which_sensor_each_component_is() {
        let map = documented_map();
        let door = &map.devices["bthomedevice:200"];
        assert_eq!(door.addr, addr(0x01));
        assert_eq!(door.name.as_deref(), Some("Bathroom temperature"));
        assert_eq!(door.model, Some(2));
        assert_eq!(door.model_name.as_deref(), Some("SBDW-002C"));
        // "Door status": window (45), idx 3 as in the example.
        assert_eq!(map.sensors["bthomesensor:201"], (addr(0x01), 45, 3));

        let status = object(json!({
            "bthomedevice:200": { "id": 200, "battery": 100 },
            "bthomesensor:201": { "id": 201, "value": false }
        }));
        assert_eq!(
            map.parts(&status).get(&addr(0x01)),
            Some(&vec![Part::Contact, Part::Battery])
        );
    }

    #[test]
    fn hears_with_the_devices_clock() {
        let mut ears = Ears::default();
        ears.set_map(documented_map(), &Map::new());
        let device: Value =
            serde_json::from_str(include_str!("../../fixtures/bthomedevice-status.json")).unwrap();
        let sensor: Value =
            serde_json::from_str(include_str!("../../fixtures/bthomesensor-status.json")).unwrap();
        // The device's clock is 100 s ahead of the hub's.
        let hub_now = 1_776_352_000.0;
        let mut status = object(json!({ "sys": { "unixtime": hub_now + 100.0, "cfg_rev": 10 } }));
        status.insert("bthomedevice:200".to_owned(), device);
        status.insert("bthomesensor:201".to_owned(), sensor);
        ears.clock(&status, hub_now);
        let heard = ears.hear(&status, hub_now);
        let door = &heard[&addr(0x01)];
        assert!(!door.trouble);
        // `last_updated_ts: 1776351991` on the device's clock.
        let device_at = 1_776_351_991.0 - 100.0;
        assert_eq!(
            door.readings[&Part::Battery],
            (
                vesta_core::BatteryState {
                    percent: Percent::MAX,
                    low: false
                }
                .into(),
                device_at
            )
        );
        // The sensor's stamp (1706593991.91) is older: the newest counts.
        assert_eq!(door.at, Some(device_at));
        assert_eq!(
            door.readings[&Part::Contact].0,
            ContactState { open: false }.into()
        );
        assert!(!ears.needs_map(&status, Instant::now()));
    }

    #[test]
    fn a_device_without_a_clock_counts_only_what_changes() {
        let mut ears = Ears::default();
        ears.set_map(documented_map(), &Map::new());
        let mut status = object(json!({
            "sys": { "unixtime": null },
            "bthomedevice:200": { "id": 200, "battery": 90, "last_updated_ts": 5000 },
            "bthomesensor:201": { "id": 201, "value": true, "last_updated_ts": 5000 }
        }));
        ears.clock(&status, 1000.0);
        let first = ears.hear(&status, 1000.0);
        assert_eq!(first[&addr(0x01)].at, None, "could be from any time");
        assert!(first[&addr(0x01)].readings.is_empty());
        // Nothing new: still unknown.
        assert_eq!(ears.hear(&status, 1010.0)[&addr(0x01)].at, None);
        // A new packet: heard now.
        status["bthomesensor:201"]["last_updated_ts"] = json!(5030);
        let after = ears.hear(&status, 1030.0);
        assert_eq!(after[&addr(0x01)].at, Some(1030.0));
        assert_eq!(
            after[&addr(0x01)].readings[&Part::Contact],
            (ContactState { open: true }.into(), 1030.0)
        );
        assert!(!after[&addr(0x01)].readings.contains_key(&Part::Battery));
    }

    #[test]
    fn a_stamp_from_the_future_cannot_be_dated() {
        let mut ears = Ears::default();
        ears.set_map(documented_map(), &Map::new());
        // A packet stamped an hour ahead of the device's own clock.
        let mut status = object(json!({
            "sys": { "unixtime": 2000 },
            "bthomedevice:200": { "id": 200, "battery": 90, "last_updated_ts": 5600 }
        }));
        ears.clock(&status, 2000.0);
        assert_eq!(ears.hear(&status, 2000.0)[&addr(0x01)].at, None);
        // Read again later: still undated, never "just now".
        status["sys"]["unixtime"] = json!(2030);
        ears.clock(&status, 2030.0);
        assert_eq!(ears.hear(&status, 2030.0)[&addr(0x01)].at, None);
        // A new packet with a sane stamp is dated.
        status["bthomedevice:200"]["last_updated_ts"] = json!(2025);
        assert_eq!(ears.hear(&status, 2030.0)[&addr(0x01)].at, Some(2025.0));
    }

    #[test]
    fn a_map_from_before_a_settings_change_tells_nothing() {
        let mut ears = Ears::default();
        let status = object(json!({ "sys": { "cfg_rev": 10 } }));
        ears.set_map(documented_map(), &status);
        assert!(ears.current(&status));
        let mut changed = status.clone();
        changed["sys"]["cfg_rev"] = json!(11);
        assert!(!ears.current(&changed));
        // A read whose own count differs takes the status's.
        let mut map = documented_map();
        map.rev = Some(99);
        ears.set_map(map, &changed);
        assert!(ears.current(&changed));
    }

    #[test]
    fn a_sensor_it_cannot_read_is_trouble() {
        let mut ears = Ears::default();
        ears.set_map(documented_map(), &Map::new());
        let status = object(json!({
            "sys": { "unixtime": 2000 },
            "bthomedevice:200": { "id": 200, "battery": null, "last_updated_ts": 1990,
                                  "errors": ["decrypt_failed"] }
        }));
        ears.clock(&status, 2000.0);
        assert!(ears.hear(&status, 2000.0)[&addr(0x01)].trouble);
    }

    #[test]
    fn reads_the_settings_again_only_when_needed() {
        let mut ears = Ears::default();
        let status = object(json!({
            "sys": { "cfg_rev": 10 },
            "bthomedevice:200": { "id": 200 }
        }));
        let start = Instant::now();
        assert!(ears.needs_map(&status, start), "never read");
        ears.tried(start);
        ears.failed();
        assert!(
            !ears.needs_map(&status, start + REREAD_AFTER),
            "just failed"
        );
        assert!(ears.needs_map(&status, start + RETRY_AFTER));
        ears.set_map(documented_map(), &status);
        assert!(!ears.needs_map(&status, start + RETRY_AFTER));
        let mut changed = status.clone();
        changed["sys"]["cfg_rev"] = json!(11);
        assert!(!ears.needs_map(&changed, start), "not at once");
        assert!(
            ears.needs_map(&changed, start + REREAD_AFTER),
            "settings changed"
        );
        // A component the read listed but could not use is not unknown.
        let mut listed = status.clone();
        listed.insert("boolean:201".to_owned(), json!({ "value": true }));
        assert!(!ears.needs_map(&listed, start + REREAD_EVERY));
        let mut new_sensor = status;
        new_sensor.insert("bthomesensor:205".to_owned(), json!({ "id": 205 }));
        assert!(!ears.needs_map(&new_sensor, start + RETRY_AFTER));
        assert!(
            ears.needs_map(&new_sensor, start + REREAD_EVERY),
            "a new one"
        );
        assert!(touches(&object(json!({ "sys": { "cfg_rev": 12 } }))));
        assert!(touches(&object(
            json!({ "bthomesensor:200": { "value": true } })
        )));
        assert!(!touches(&object(json!({ "switch:0": { "output": true } }))));
    }

    const LONG: Duration = Duration::from_secs(3600);

    fn heard(at: f64, open: bool) -> Heard {
        Heard {
            at: Some(at),
            trouble: false,
            readings: BTreeMap::from([(Part::Contact, (ContactState { open }.into(), at))]),
        }
    }

    #[test]
    fn two_gateways_one_sensor_newest_wins() {
        let hearing = Hearing::new();
        let (a, b) = (hearing.token(), hearing.token());
        let mut changes = hearing.subscribe();
        hearing.tell(a, BTreeMap::from([(addr(1), heard(100.0, false))]));
        hearing.tell(b, BTreeMap::from([(addr(1), heard(160.0, true))]));
        assert!(changes.has_changed().unwrap());
        changes.mark_unchanged();
        let view = hearing.view(&addr(1), 200.0, LONG);
        assert_eq!(view.gateways, 2);
        assert_eq!(view.at, Some(160.0));
        assert_eq!(
            view.readings[&Part::Contact],
            (ContactState { open: true }.into(), 160.0)
        );
        // The same again wakes nobody.
        hearing.tell(a, BTreeMap::from([(addr(1), heard(100.0, false))]));
        assert!(!changes.has_changed().unwrap());
        // One stops answering: the other still hears it.
        hearing.forget(b);
        let view = hearing.view(&addr(1), 200.0, LONG);
        assert_eq!(view.gateways, 1);
        assert_eq!(view.readings[&Part::Contact].1, 100.0);
        // A gateway that cannot read it does not count.
        let mut troubled = heard(200.0, true);
        troubled.trouble = true;
        hearing.tell(b, BTreeMap::from([(addr(1), troubled)]));
        let view = hearing.view(&addr(1), 200.0, LONG);
        assert_eq!((view.gateways, view.troubled), (1, 1));
        assert_eq!(view.at, Some(100.0));
        hearing.forget(a);
        hearing.forget(b);
        assert_eq!(hearing.view(&addr(1), 200.0, LONG), View::default());

        // A device that stopped hearing it long ago cannot vouch for its
        // old value while another hears it (without that value).
        let fresh = Heard {
            at: Some(5_000.0),
            trouble: false,
            readings: BTreeMap::new(),
        };
        hearing.tell(a, BTreeMap::from([(addr(1), fresh)]));
        hearing.tell(b, BTreeMap::from([(addr(1), heard(100.0, true))]));
        let view = hearing.view(&addr(1), 5_000.0, LONG);
        assert_eq!(view.gateways, 1);
        assert!(!view.readings.contains_key(&Part::Contact));
    }
}
