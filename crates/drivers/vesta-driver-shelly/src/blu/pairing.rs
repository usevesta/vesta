//! Pairing a new Shelly BLU sensor with a Shelly device of the home, from
//! the panel ("Connect an app" → "Shelly BLU"), without Shelly's app:
//!
//! 1. **Looking** (`working`): every Shelly device of the home that can
//!    listen (Pro, Gen3, Gen4: [`can_listen`]) looks for sensors nearby for
//!    30 s (`BTHome.StartDeviceDiscovery`, on a push channel of its own:
//!    its `device_discovered` events only come that way). The person
//!    presses the sensor's button meanwhile.
//! 2. **The list**: each sensor heard, once, through the device that hears
//!    it best (`rssi`): **ready**, **already here**, or **not supported
//!    yet** with a sentence saying why and what to do (a sensor locked with
//!    a code, a button, a kind VESTA does not know).
//! 3. **Pairing what was chosen**: `BTHome.AddDevice` on that device, then
//!    which values the sensor sends (`BTHomeDevice.GetKnownObjects`, asked
//!    again for a few seconds while it has said nothing yet; else the values
//!    its model is documented to send), then `BTHome.AddSensor` for each one
//!    VESTA shows. Its entry is the same as when it is found with "Shelly"
//!    (`{ "blu": … }`): the device's own driver hears it from then on.
//!
//! **Never a sensor nobody can see.** A pairing that stops halfway is
//! undone when nothing of it reports yet (`BTHome.DeleteDevice`, only for
//! a sensor this pairing added); otherwise it is carried on the next time:
//! a sensor already paired with a device of the home is listed as ready
//! and pairing it again adds only what is missing.
//!
//! **Sensors locked with a code** (encrypted: `"encrypted": true` in the
//! event) are never paired here: the device needs the sensor's key, which
//! only Shelly's app can read from the sensor. VESTA never asks for it.
//!
//! These are the only requests VESTA sends that change a device's own
//! settings ([`crate::rpc::Request::pairs`]), and only from here.
//!
//! Sources: "Dynamic Components → BTHome" (`StartDeviceDiscovery`,
//! `device_discovered`, `discovery_done`, `AddDevice`, `AddSensor`,
//! `DeleteDevice`), its `BTHomeDevice` page (`GetKnownObjects`), General →
//! Notifications (`NotifyEvent`), and each BLU device's page (the values it
//! sends).

use std::collections::{BTreeMap, BTreeSet};

use std::time::Duration;

use serde_json::{Value, json};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, sleep, timeout_at};
use vesta_core::account::{AddWay, FlowStep};
use vesta_core::{
    AccountFailure, AccountFlow, AccountProvider, AccountProviderInfo, DeviceConfig, DeviceId,
    EndpointType, FoundStatus, FoundThing, LocalizedText, async_trait,
};

use super::{BluAddr, BluConfig, BluEntry, GatewayMap, Part, model, read_map};
use crate::config::{Password, Route, ShellyConfig};
use crate::discovery;
use crate::http::Http;
use crate::push::{Incoming, Push};
use crate::rpc::{Failure, Request};

/// Opaque to the frontend; not the driver key.
pub const PROVIDER_ID: &str = "shelly_blu_sensors";

/// Proof that a request which pairs was built here: only this module can
/// make one, so the compiler keeps every other part of the crate from
/// sending them ([`crate::rpc::Request::pairs`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pairs(());

impl Pairs {
    /// For the closed list's own tests.
    #[cfg(test)]
    pub(crate) const TEST: Self = Self(());
}

/// The whole add stops starting new pairings after this (the Hub waits
/// 90 s for it); a pairing already started always ends, undo included.
const ADD_BUDGET: Duration = Duration::from_secs(60);

fn text(en: &str, es: &str) -> LocalizedText {
    LocalizedText::new(en, es)
}

/// How a pairing paces itself. Tests shorten it.
#[derive(Debug, Clone, Copy)]
struct Timing {
    /// Each request to a device.
    request: Duration,
    /// How long the devices look for sensors (`duration`).
    look_s: u8,
    /// Waiting for the end of the look, beyond `look_s`.
    grace: Duration,
    /// Waiting for a new sensor to say what it sends.
    objects_within: Duration,
    objects_every: Duration,
}

impl Timing {
    const DEFAULT: Self = Self {
        request: Duration::from_secs(3),
        look_s: 30,
        grace: Duration::from_secs(5),
        objects_within: Duration::from_secs(10),
        objects_every: Duration::from_secs(1),
    };
}

/// Pairing new Shelly BLU sensors with the Shelly devices of the home.
#[derive(Debug, Clone, Copy)]
pub struct BluPairing {
    timing: Timing,
}

impl Default for BluPairing {
    fn default() -> Self {
        Self::new()
    }
}

impl BluPairing {
    pub fn new() -> Self {
        Self {
            timing: Timing::DEFAULT,
        }
    }

    /// The same with other waits: each request at most `request`, looking
    /// for `look_s` seconds, a new sensor given `objects_within` to say what
    /// it sends (tests, tools).
    #[must_use]
    pub fn with_waits(mut self, request: Duration, look_s: u8, objects_within: Duration) -> Self {
        self.timing = Timing {
            request,
            look_s,
            grace: request,
            objects_within,
            objects_every: (objects_within / 10).max(Duration::from_millis(20)),
        };
        self
    }
}

/// A Shelly device of the home, as its entry says.
#[derive(Clone)]
struct Gateway {
    /// Its address, over HTTPS to its pinned key when it asked for HTTPS
    /// when it was added.
    route: Route,
    /// Its own id, as saved when it was added: only that device is ever
    /// asked to look or pair.
    id: String,
    password: Option<Password>,
}

impl std::fmt::Debug for Gateway {
    /// Without the password.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// What the home already has.
#[derive(Debug, Default)]
struct Home {
    ids: BTreeSet<String>,
    gateways: Vec<Gateway>,
    /// Sensors already in the home → their name.
    sensors: BTreeMap<BluAddr, String>,
}

impl Home {
    fn from_devices(devices: &[DeviceConfig]) -> Self {
        let mut home = Self::default();
        for device in devices {
            home.ids.insert(device.id.to_string());
            if device.driver != crate::DRIVER {
                continue;
            }
            if super::is_entry(&device.config) {
                if let Ok(entry) = BluEntry::from_value(&device.config) {
                    home.sensors.insert(entry.blu.addr, device.name.clone());
                }
                continue;
            }
            let Ok(config) = ShellyConfig::from_value(&device.config) else {
                continue;
            };
            // Set up to be watched only, or read now and then: never sent
            // anything, never asked to look (a channel of its own). A
            // hand-written entry without its id is not written to either.
            if config.read_only || !config.push {
                continue;
            }
            let (Ok(route), Some(id)) = (config.route(), config.device_id) else {
                continue;
            };
            home.gateways.push(Gateway {
                route,
                id,
                password: config.password,
            });
        }
        home
    }
}

/// Whether a device can listen for Bluetooth sensors: "Available only for
/// Gen 2 Pro*, Gen 3, Gen 4" (Pro devices' ids start `shellypro`).
fn can_listen(info: &discovery::DeviceInfo) -> bool {
    match info.generation {
        Some(generation) if generation >= 3 => true,
        Some(2) => info.id.starts_with("shellypro"),
        _ => false,
    }
}

/// A sensor a device heard while looking (`device_discovered`).
#[derive(Debug, Clone, PartialEq)]
struct Heard {
    addr: BluAddr,
    local_name: Option<String>,
    model: Option<u16>,
    rssi: i64,
    encrypted: bool,
}

/// Reads a `device_discovered` event (the documentation's example:
/// `{ "component": "bthome", "event": "device_discovered", "device": { "addr",
/// "local_name", "rssi", "encrypted", "shelly_mfdata": { "model_id" } } }`).
fn discovered(event: &Value) -> Option<Heard> {
    if event.get("component").and_then(Value::as_str) != Some("bthome")
        || event.get("event").and_then(Value::as_str) != Some("device_discovered")
    {
        return None;
    }
    let device = event.get("device")?;
    Some(Heard {
        addr: BluAddr::parse(device.get("addr")?.as_str()?)?,
        local_name: device
            .get("local_name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty() && name.len() <= 32)
            .map(str::to_owned),
        model: device
            .get("shelly_mfdata")
            .and_then(|data| data.get("model_id"))
            .and_then(Value::as_u64)
            .and_then(|id| u16::try_from(id).ok())
            .filter(|id| *id > 0),
        rssi: device.get("rssi").and_then(Value::as_i64).unwrap_or(-127),
        // Locked unless it says it is not.
        encrypted: device.get("encrypted").and_then(Value::as_bool) != Some(false),
    })
}

fn is_done(event: &Value) -> bool {
    event.get("component").and_then(Value::as_str) == Some("bthome")
        && event.get("event").and_then(Value::as_str) == Some("discovery_done")
}

/// What one device of the home said.
struct Looked {
    gateway: Gateway,
    /// Its id, as it answered.
    id: String,
    /// The sensors already paired with it.
    map: GatewayMap,
    heard: Vec<Heard>,
}

/// Asks the device at `gateway`'s address who it is, without its password
/// (a device answers that without one): nothing that merely claims its id
/// elsewhere is sent a proof of the password.
async fn identify(gateway: &Gateway, timing: Timing) -> Result<discovery::DeviceInfo, Failure> {
    let http = Http::new(timing.request, None, crate::source_name())
        .map_err(|e| Failure::Protocol(e.to_string()))?;
    discovery::identify(&http, &gateway.route).await
}

/// One device looks for sensors nearby. `None` when it cannot listen or
/// does not answer (logged).
async fn look(gateway: Gateway, timing: Timing) -> Option<Looked> {
    // Who it is, asked without the password (answered without it).
    let info = match identify(&gateway, timing).await {
        Ok(info) => info,
        Err(failure) => {
            tracing::info!(%failure, "a Shelly device of the home did not answer");
            return None;
        }
    };
    if info.id != gateway.id {
        tracing::warn!("another device answers at a Shelly device's address: not asked to look");
        return None;
    }
    let http = Http::new(
        timing.request,
        gateway.password.clone(),
        crate::source_name(),
    )
    .ok()?;
    if !can_listen(&info) {
        return None;
    }
    let map = match read_map(&http, &gateway.route, Some(&info.id), timing.request * 2).await {
        Ok(map) => map,
        Err(failure) => {
            tracing::info!(%failure, "a Shelly device did not say which sensors it has");
            return None;
        }
    };
    let (mut push, src, _) = match Push::open(
        &gateway.route,
        crate::source_name(),
        gateway.password.clone(),
        timing.request,
    )
    .await
    {
        Ok(opened) => opened,
        Err(failure) => {
            tracing::info!(%failure, "a Shelly device could not be asked to look for sensors");
            return None;
        }
    };
    if src.as_deref() != Some(info.id.as_str()) {
        push.close().await;
        return None;
    }
    let deadline = Instant::now() + Duration::from_secs(u64::from(timing.look_s)) + timing.grace;
    let mut heard: Vec<Heard> = Vec::new();
    match push
        .ask(Request::BluDiscover {
            duration_s: timing.look_s,
            by: Pairs(()),
        })
        .await
    {
        Ok(_) => loop {
            match timeout_at(deadline, push.next()).await {
                Err(_) => break,
                Ok(Err(failure)) => {
                    tracing::info!(%failure, "a Shelly device stopped looking for sensors");
                    break;
                }
                Ok(Ok(Incoming::Events { src, events })) => {
                    if src.as_deref() != Some(info.id.as_str()) {
                        continue;
                    }
                    let mut done = false;
                    for event in &events {
                        done |= is_done(event);
                        if let Some(found) = discovered(event)
                            && heard.len() < 64
                            && !heard.iter().any(|known| known.addr == found.addr)
                        {
                            heard.push(found);
                        }
                    }
                    if done {
                        break;
                    }
                }
                Ok(Ok(_)) => {}
            }
        },
        Err(failure) => {
            tracing::info!(%failure, "a Shelly device could not be asked to look for sensors");
        }
    }
    push.close().await;
    tracing::info!(
        heard = heard.len(),
        "a Shelly device looked for sensors nearby"
    );
    Some(Looked {
        gateway,
        id: info.id,
        map,
        heard,
    })
}

/// The searching task, stopped when the flow goes.
struct Looking(JoinHandle<Vec<Looked>>);

impl Drop for Looking {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A sensor to pair (or to carry on pairing).
#[derive(Debug, Clone)]
struct Plan {
    addr: BluAddr,
    model: Option<u16>,
    via: Gateway,
    /// The id the device answers with.
    via_id: String,
    /// Its `bthomedevice` id there, when it is already paired with it.
    paired: Option<u16>,
    /// The `bthomedevice` ids the device had when it looked: a new
    /// pairing's id is never one of them.
    known_ids: BTreeSet<u16>,
    /// The device id and name it gets in the home.
    device_id: DeviceId,
    name: String,
}

/// A plan before it has its device id in the home.
struct Draft {
    addr: BluAddr,
    model: Option<u16>,
    via: Gateway,
    via_id: String,
    paired: Option<u16>,
    known_ids: BTreeSet<u16>,
}

/// The `bthomedevice` ids in a device's map.
fn device_ids(map: &GatewayMap) -> BTreeSet<u16> {
    map.devices
        .keys()
        .filter_map(|key| key.split_once(':')?.1.parse().ok())
        .collect()
}

/// The `bthomedevice` id of sensor `addr` in a device's map.
fn paired_id(map: &GatewayMap, addr: &BluAddr) -> Option<u16> {
    map.devices
        .iter()
        .find(|(_, device)| &device.addr == addr)
        .and_then(|(key, _)| key.split_once(':')?.1.parse().ok())
}

struct Candidate {
    thing: FoundThing,
    plan: Option<Plan>,
}

enum Stage {
    Looking(Looking),
    Review(Vec<Candidate>),
    Failed(AccountFailure),
}

struct Flow {
    timing: Timing,
    home: Home,
    stage: Stage,
}

#[async_trait]
impl AccountProvider for BluPairing {
    fn info(&self) -> AccountProviderInfo {
        AccountProviderInfo {
            id: PROVIDER_ID.to_owned(),
            name: "Shelly BLU".to_owned(),
            summary: text(
                "A new Shelly BLU door, motion or temperature sensor, paired with a Shelly device of your home",
                "Un sensor Shelly BLU nuevo de puerta, movimiento o temperatura, emparejado con un dispositivo Shelly de tu casa",
            ),
            // Through a Shelly already on the home network, from the panel:
            // no phone's radio and no Wi-Fi password, so none of the rules
            // of something new apply. Where it sits among the redesign's
            // three choices is the redesign's to say.
            way: Some(AddWay::OnNetwork),
        }
    }

    async fn begin(
        &self,
        existing: Vec<DeviceConfig>,
    ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
        let home = Home::from_devices(&existing);
        if home.gateways.is_empty() {
            return Ok(Box::new(Flow {
                timing: self.timing,
                home,
                stage: Stage::Failed(AccountFailure::NothingFound),
            }));
        }
        let timing = self.timing;
        let gateways = home.gateways.clone();
        let task = tokio::spawn(async move {
            let mut looks = JoinSet::new();
            for gateway in gateways.into_iter().take(16) {
                looks.spawn(look(gateway, timing));
            }
            let mut looked = Vec::new();
            while let Some(done) = looks.join_next().await {
                if let Ok(Some(one)) = done {
                    looked.push(one);
                }
            }
            looked
        });
        Ok(Box::new(Flow {
            timing: self.timing,
            home,
            stage: Stage::Looking(Looking(task)),
        }))
    }
}

/// Why a sensor is not offered, in words the person can act on.
fn locked() -> LocalizedText {
    text(
        "It is locked with a code. Pair it once with the Shelly app, then find it here with “Shelly”.",
        "Está protegido con un código. Emparéjalo una vez con la app Shelly y después búscalo aquí con «Shelly».",
    )
}

fn a_button() -> LocalizedText {
    text(
        "A button: VESTA cannot show its presses yet.",
        "Un botón: VESTA aún no puede mostrar sus pulsaciones.",
    )
}

fn unknown_kind() -> LocalizedText {
    text(
        "VESTA does not know this kind of sensor yet.",
        "VESTA aún no conoce este tipo de sensor.",
    )
}

/// A sensor's name: its model's, else the name it gives itself.
fn sensor_name(model_id: Option<u16>, local_name: Option<&str>) -> String {
    model_id
        .and_then(model)
        .map(|model| model.name.to_owned())
        .or_else(|| {
            local_name.and_then(|name| {
                vesta_core::clean_name(
                    &format!("Shelly BLU {name}"),
                    vesta_core::MAX_DEVICE_NAME_CHARS,
                )
            })
        })
        .unwrap_or_else(|| "Shelly BLU".to_owned())
}

impl Flow {
    fn review(&self, looked: &[Looked]) -> Vec<Candidate> {
        /// One sensor, heard by one or more devices.
        struct Seen<'a> {
            heard: Heard,
            /// The device that hears it best.
            best: &'a Looked,
            /// A device it is already paired with, and its id there.
            paired: Option<(&'a Looked, u16)>,
        }
        let mut seen: BTreeMap<BluAddr, Seen<'_>> = BTreeMap::new();
        for one in looked {
            for heard in &one.heard {
                // Paired with any device of the home that looked: carried
                // on there, never paired a second time elsewhere.
                let paired = looked
                    .iter()
                    .find_map(|other| paired_id(&other.map, &heard.addr).map(|id| (other, id)));
                match seen.get_mut(&heard.addr) {
                    Some(known) => {
                        known.heard.encrypted |= heard.encrypted;
                        if known.heard.model.is_none() {
                            known.heard.model = heard.model;
                        }
                        if heard.rssi > known.heard.rssi {
                            known.heard.rssi = heard.rssi;
                            known.best = one;
                        }
                        if known.paired.is_none() {
                            known.paired = paired;
                        }
                    }
                    None => {
                        seen.insert(
                            heard.addr.clone(),
                            Seen {
                                heard: heard.clone(),
                                best: one,
                                paired,
                            },
                        );
                    }
                }
            }
        }
        struct Listed {
            name: String,
            status: FoundStatus,
            note: Option<LocalizedText>,
            plan: Option<Draft>,
            rssi: i64,
        }
        let mut listed: Vec<Listed> = Vec::new();
        for (addr, one) in seen {
            let name = sensor_name(one.heard.model, one.heard.local_name.as_deref());
            let documented = one.heard.model.and_then(model);
            let item = if let Some(known) = self.home.sensors.get(&addr) {
                Listed {
                    name: known.clone(),
                    status: FoundStatus::AlreadyAdded,
                    note: None,
                    plan: None,
                    rssi: one.heard.rssi,
                }
            } else if one.heard.encrypted && one.paired.is_none() {
                Listed {
                    name,
                    status: FoundStatus::Unsupported,
                    note: Some(locked()),
                    plan: None,
                    rssi: one.heard.rssi,
                }
            } else if documented.is_some_and(|model| model.objects.is_empty()) {
                Listed {
                    name,
                    status: FoundStatus::Unsupported,
                    note: Some(a_button()),
                    plan: None,
                    rssi: one.heard.rssi,
                }
            } else if documented.is_none() && one.paired.is_none() {
                Listed {
                    name,
                    status: FoundStatus::Unsupported,
                    note: Some(unknown_kind()),
                    plan: None,
                    rssi: one.heard.rssi,
                }
            } else {
                let (via, paired) = match one.paired {
                    Some((paired_by, id)) => (paired_by, Some(id)),
                    None => (one.best, None),
                };
                Listed {
                    name,
                    status: FoundStatus::Ready,
                    note: None,
                    plan: Some(Draft {
                        addr,
                        model: one.heard.model,
                        via: via.gateway.clone(),
                        via_id: via.id.clone(),
                        paired,
                        known_ids: device_ids(&via.map),
                    }),
                    rssi: one.heard.rssi,
                }
            };
            listed.push(item);
        }
        // The strongest first: the one being pressed is usually nearest;
        // a neighbour's is usually last.
        listed.sort_by(|a, b| {
            b.rssi
                .cmp(&a.rssi)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        let mut taken = self.home.ids.clone();
        let mut candidates = Vec::with_capacity(listed.len());
        for (index, item) in listed.into_iter().enumerate() {
            let plan = item.plan.and_then(|draft| {
                let device_id = crate::account::free_id(&item.name, &taken)?;
                taken.insert(device_id.to_string());
                Some(Plan {
                    addr: draft.addr,
                    model: draft.model,
                    via: draft.via,
                    via_id: draft.via_id,
                    paired: draft.paired,
                    known_ids: draft.known_ids,
                    device_id,
                    name: item.name.clone(),
                })
            });
            let status = match (&plan, item.status) {
                (None, FoundStatus::Ready) => FoundStatus::Unsupported,
                (_, status) => status,
            };
            candidates.push(Candidate {
                thing: FoundThing {
                    id: format!("thing_{}", index + 1),
                    name: item.name,
                    kind: EndpointType::Sensor,
                    status,
                    note: item.note,
                },
                plan,
            });
        }
        candidates
    }

    async fn advance(&mut self) {
        let Stage::Looking(looking) = &mut self.stage else {
            return;
        };
        if !looking.0.is_finished() {
            return;
        }
        let looked = match (&mut looking.0).await {
            Ok(looked) => looked,
            Err(_) => {
                self.stage = Stage::Failed(AccountFailure::Other);
                return;
            }
        };
        let candidates = self.review(&looked);
        self.stage = if candidates.is_empty() {
            Stage::Failed(AccountFailure::NothingFound)
        } else {
            Stage::Review(candidates)
        };
    }
}

/// The new component's id in an `added` answer (`"bthomedevice:201"`).
fn added(result: &Value, kind: &str) -> Option<u16> {
    let key = result.get("added")?.as_str()?;
    let (found, id) = key.split_once(':')?;
    (found == kind).then(|| id.parse().ok()).flatten()
}

/// A value of a paired sensor: object, index, and whether the device
/// already reports it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Known {
    obj_id: u8,
    idx: u8,
    reported: bool,
}

fn known_objects(result: &Value) -> Vec<Known> {
    result
        .get("objects")
        .and_then(Value::as_array)
        .map(|objects| {
            objects
                .iter()
                .filter_map(|object| {
                    Some(Known {
                        obj_id: u8::try_from(object.get("obj_id")?.as_u64()?).ok()?,
                        idx: u8::try_from(object.get("idx").and_then(Value::as_u64).unwrap_or(0))
                            .ok()?,
                        reported: object.get("component").is_some_and(|c| !c.is_null()),
                    })
                })
                .take(32)
                .collect()
        })
        .unwrap_or_default()
}

fn senses(obj_id: u8) -> Option<Part> {
    Part::of_object(u64::from(obj_id)).filter(|part| part.senses())
}

/// Why a pairing did not end, and whether anything of it reports.
struct Stopped {
    failure: Failure,
    reporting: bool,
}

impl From<Failure> for Stopped {
    fn from(failure: Failure) -> Self {
        Self {
            failure,
            reporting: false,
        }
    }
}

/// Sends `request` to the device of `plan`, and takes its answer only from
/// that device (every answer during a pairing must say who it is).
async fn call(http: &Http, plan: &Plan, request: Request) -> Result<Value, Failure> {
    let answer = http.call(&plan.via.route, request).await?;
    if answer.src.as_deref() != Some(plan.via_id.as_str()) {
        return Err(Failure::Protocol(
            "a different device answers at this address".to_owned(),
        ));
    }
    Ok(answer.result)
}

/// Adds the values VESTA shows of the sensor paired as `bthomedevice:<id>`;
/// returns the parts it reports.
async fn add_values(
    http: &Http,
    plan: &Plan,
    id: u16,
    timing: Timing,
) -> Result<Vec<Part>, Stopped> {
    // What it has sent so far: a sensor just paired may need a moment (or
    // another press of its button).
    let deadline = Instant::now() + timing.objects_within;
    let known = loop {
        let result = call(http, plan, Request::BluKnownObjects { id }).await?;
        let known = known_objects(&result);
        if known.iter().any(|o| senses(o.obj_id).is_some()) || Instant::now() >= deadline {
            break known;
        }
        sleep(timing.objects_every).await;
    };
    let mut parts: BTreeSet<Part> = BTreeSet::new();
    let mut wanted: Vec<(u8, u8)> = Vec::new();
    for object in &known {
        if let Some(part) = senses(object.obj_id) {
            if object.reported {
                parts.insert(part);
            } else if !wanted.iter().any(|(obj, _)| senses(*obj) == Some(part)) {
                wanted.push((object.obj_id, object.idx));
            }
        }
    }
    if parts.is_empty() && wanted.is_empty() {
        // Nothing heard yet: the values its model is documented to send.
        for obj_id in plan
            .model
            .and_then(model)
            .map_or(&[][..], |model| model.objects)
        {
            wanted.push((*obj_id, 0));
        }
    }
    if parts.is_empty() && wanted.is_empty() {
        return Err(
            Failure::Protocol("the sensor has not said what it measures".to_owned()).into(),
        );
    }
    for (obj_id, idx) in wanted {
        if let Err(failure) = call(
            http,
            plan,
            Request::BluAddSensor {
                addr: plan.addr.bytes(),
                obj_id,
                idx,
                by: Pairs(()),
            },
        )
        .await
        {
            return Err(Stopped {
                failure,
                reporting: !parts.is_empty(),
            });
        }
        if let Some(part) = senses(obj_id) {
            parts.insert(part);
        }
    }
    parts.insert(Part::Battery);
    Ok(parts.into_iter().collect())
}

/// Pairs one sensor (or carries on a pairing that stopped halfway), and
/// writes its entry.
async fn pair(plan: Plan, timing: Timing) -> Result<DeviceConfig, Failure> {
    // Minutes may have passed since it looked: the device at the address
    // must still be the one chosen before anything is written to it.
    let gateway = Gateway {
        route: plan.via.route.clone(),
        id: plan.via_id.clone(),
        password: None,
    };
    if identify(&gateway, timing).await?.id != plan.via_id {
        return Err(Failure::Protocol(
            "a different device answers at this address".to_owned(),
        ));
    }
    let http = Http::new(
        timing.request,
        plan.via.password.clone(),
        crate::source_name(),
    )
    .map_err(|e| Failure::Protocol(e.to_string()))?;
    let (id, ours) = match plan.paired {
        Some(id) => (id, false),
        None => {
            let result = call(
                &http,
                &plan,
                Request::BluAddDevice {
                    addr: plan.addr.bytes(),
                    by: Pairs(()),
                },
            )
            .await?;
            // A new component: in the dynamic range, and not one the device
            // already had (else it is not this pairing's, and is never
            // undone).
            let id = added(&result, "bthomedevice")
                .filter(|id| (200..=299).contains(id) && !plan.known_ids.contains(id))
                .ok_or_else(|| {
                    Failure::Protocol("the device did not say what it added".to_owned())
                })?;
            tracing::info!("a Bluetooth sensor was paired with a Shelly device");
            (id, true)
        }
    };
    match add_values(&http, &plan, id, timing).await {
        Ok(parts) => {
            let entry = BluEntry {
                blu: BluConfig {
                    addr: plan.addr.clone(),
                    model: plan.model,
                    parts,
                    max_silence_s: None,
                },
            };
            entry
                .blu
                .validate()
                .map_err(|e| Failure::Protocol(e.to_string()))?;
            let config =
                serde_json::to_value(&entry).map_err(|e| Failure::Protocol(e.to_string()))?;
            serde_json::from_value(json!({
                "id": plan.device_id.as_str(),
                "name": plan.name,
                "driver": crate::DRIVER,
                "config": config,
            }))
            .map_err(|e| Failure::Protocol(e.to_string()))
        }
        Err(stopped) => {
            if ours && !stopped.reporting {
                undo(&http, &plan, id, timing).await;
            }
            Err(stopped.failure)
        }
    }
}

/// Undoes this pairing's `bthomedevice:<id>`, once the device confirms it
/// is the chosen sensor's: no sensor is left that nobody can see, and no
/// other is ever removed.
async fn undo(http: &Http, plan: &Plan, id: u16, timing: Timing) {
    let key = format!("bthomedevice:{id}");
    let ours = read_map(
        http,
        &plan.via.route,
        Some(&plan.via_id),
        timing.request * 2,
    )
    .await
    .is_ok_and(|map| map.devices.get(&key).is_some_and(|d| d.addr == plan.addr));
    if !ours {
        tracing::warn!(
            "a pairing that stopped halfway was left as it was: the device did not confirm it"
        );
        return;
    }
    match call(http, plan, Request::BluDeleteDevice { id, by: Pairs(()) }).await {
        Ok(_) => tracing::info!("a pairing that stopped halfway was undone"),
        Err(failure) => tracing::warn!(
            %failure,
            "a pairing that stopped halfway could not be undone; pairing it again carries it on"
        ),
    }
}

#[async_trait]
impl AccountFlow for Flow {
    async fn step(&mut self) -> FlowStep {
        self.advance().await;
        match &self.stage {
            Stage::Looking(_) => FlowStep::Working {
                title: text(
                    "Press your sensor's button now (a door sensor: open and close the door). Listening near your Shelly devices…",
                    "Pulsa ahora el botón de tu sensor (uno de puerta: abre y cierra la puerta). Escuchando cerca de tus dispositivos Shelly…",
                ),
            },
            Stage::Review(candidates) => FlowStep::Review {
                found: candidates.iter().map(|c| c.thing.clone()).collect(),
            },
            Stage::Failed(reason) => FlowStep::Failed { reason: *reason },
        }
    }

    async fn answer(&mut self, _value: &str) -> Result<(), AccountFailure> {
        Err(AccountFailure::Other)
    }

    async fn finish(&mut self, chosen: &[String]) -> Result<Vec<DeviceConfig>, AccountFailure> {
        let Stage::Review(candidates) = &mut self.stage else {
            return Err(AccountFailure::Gone);
        };
        let plans: Vec<Plan> = candidates
            .iter()
            .filter(|c| chosen.contains(&c.thing.id))
            .filter_map(|c| c.plan.clone())
            .collect();
        self.stage = Stage::Failed(AccountFailure::Gone);
        let started = Instant::now();
        let mut configs = Vec::new();
        for (index, plan) in plans.iter().enumerate() {
            if started.elapsed() >= ADD_BUDGET {
                tracing::warn!(
                    left = plans.len() - index,
                    "no time left to pair the other Bluetooth sensors; pairing them again adds them"
                );
                break;
            }
            // Its own task: a pairing once started always ends (its undo
            // included), even if the Hub stops waiting for this one.
            match tokio::spawn(pair(plan.clone(), self.timing)).await {
                Ok(Ok(config)) => configs.push(config),
                Ok(Err(failure)) => {
                    tracing::warn!(%failure, "a Bluetooth sensor could not be paired");
                }
                Err(_) => tracing::warn!("a Bluetooth sensor's pairing stopped"),
            }
        }
        if configs.is_empty() && !plans.is_empty() {
            return Err(AccountFailure::Other);
        }
        Ok(configs)
    }
}

/// Shared with the tests: the provider with short waits.
#[cfg(test)]
pub(crate) fn quick() -> std::sync::Arc<BluPairing> {
    std::sync::Arc::new(BluPairing::new().with_waits(
        Duration::from_millis(500),
        1,
        Duration::from_millis(300),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The documentation's `device_discovered` example (placeholder
    /// address).
    #[test]
    fn reads_the_documented_discovery_event() {
        let event: Value =
            serde_json::from_str(include_str!("../../fixtures/bthome-device-discovered.json"))
                .unwrap();
        let heard = discovered(&event).unwrap();
        assert_eq!(heard.addr.as_str(), "00:00:5e:00:53:2a");
        assert_eq!(heard.local_name.as_deref(), Some("SBBT-002C"));
        assert_eq!(heard.model, Some(1));
        assert_eq!(heard.rssi, -59);
        assert!(!heard.encrypted);
        assert!(!is_done(&event));
        let done: Value =
            serde_json::from_str(include_str!("../../fixtures/bthome-discovery-done.json"))
                .unwrap();
        assert!(is_done(&done));
        assert_eq!(discovered(&done), None);
        // Not saying is locked.
        let mut unsure = event.clone();
        unsure["device"]
            .as_object_mut()
            .unwrap()
            .remove("encrypted");
        assert!(discovered(&unsure).unwrap().encrypted);
        // Something else: not a sensor.
        assert_eq!(
            discovered(&json!({ "component": "input:0", "event": "single_push" })),
            None
        );
    }

    #[test]
    fn which_devices_can_listen() {
        let info = |id: &str, generation: u8| discovery::DeviceInfo {
            id: id.to_owned(),
            generation: Some(generation),
            app: None,
            auth_en: false,
            provision: None,
            mac: None,
        };
        assert!(can_listen(&info("shelly1pmminig3-000000000001", 3)));
        assert!(can_listen(&info("shelly1pmg4-000000000001", 4)));
        assert!(can_listen(&info("shellypro4pm-000000000001", 2)));
        assert!(!can_listen(&info("shellyplus1pm-000000000001", 2)));
        assert!(!can_listen(&info("shellyplusplugs-000000000001", 2)));
    }

    #[test]
    fn reads_what_was_added_and_what_a_sensor_sends() {
        // `BTHome.AddDevice` and `BTHome.AddSensor` examples.
        assert_eq!(
            added(&json!({ "added": "bthomedevice:201" }), "bthomedevice"),
            Some(201)
        );
        assert_eq!(
            added(&json!({ "added": "bthomesensor:200" }), "bthomedevice"),
            None
        );
        assert_eq!(added(&json!({}), "bthomedevice"), None);
        // `BTHomeDevice.GetKnownObjects` example.
        let known = known_objects(&json!({ "id": 200, "objects": [
            { "obj_id": 5, "idx": 3, "component": "bthomesensor:200" },
            { "obj_id": 45, "idx": 0, "component": null }
        ] }));
        assert_eq!(
            known,
            [
                Known {
                    obj_id: 5,
                    idx: 3,
                    reported: true
                },
                Known {
                    obj_id: 45,
                    idx: 0,
                    reported: false
                }
            ]
        );
        assert_eq!(senses(45), Some(Part::Contact));
        assert_eq!(senses(5), None, "illuminance is not shown");
        assert_eq!(senses(1), None, "the battery comes with the sensor");
    }
}
