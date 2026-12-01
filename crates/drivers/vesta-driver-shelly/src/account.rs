//! Adding Shelly devices from the panel, through the "connect an app" seam
//! (`docs/architecture/accounts.md`), though there is nothing to sign in
//! to: VESTA looks for the devices on the home network.
//!
//! 1. **Looking** (`working`): listens for devices announcing themselves
//!    (multicast DNS, [`crate::discovery`]) and asks each one who it is
//!    and what it has (`Shelly.GetDeviceInfo`, `Shelly.GetStatus`,
//!    `Shelly.GetConfig` for the names given in the Shelly app). A device
//!    that answers plain HTTP with a redirect to HTTPS (factory firmware
//!    2.0.0 and later) is met over HTTPS: the key it shows now is the one
//!    its entry pins ([`crate::tls`], trust on first use), and everything
//!    after that first handshake goes to that key only.
//! 2. **A password, only if needed** (`ask`): when a device not yet in the
//!    home has a password, the panel asks for it once. It is tried on every
//!    such device; it is accepted when it opens at least one. Devices with
//!    another password are left out this time (the help says so); doing
//!    this again adds them.
//! 3. **Review**: every device found, as `ready`, `already_added` (its id is
//!    in the home) or `unsupported` (none of its parts is one this driver
//!    shows: sensors on batteries, colour lights, inputs only, …). Next to
//!    them, every **Bluetooth sensor** (Shelly BLU) the devices found hear,
//!    once even when two of them hear it ([`crate::blu`]); a sensor that
//!    only has a battery to report (a button) is `unsupported`.
//! 4. The chosen ones become ordinary `config.json` entries for the `shelly`
//!    driver, with the parts the device reported, the names it has, if set
//!    its password, and for a device that asked for HTTPS its key
//!    (`https`). A sensor's entry holds its address and what it
//!    reports, never a key. A sensor is heard through a Shelly device of
//!    the home: when none that hears it is in the home yet, the first one
//!    that can be added comes along with it.
//!
//! Nothing here uses the internet. What is typed (the password) goes only
//! to the devices found and into their entries; the flow forgets it when
//! it ends.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::task::{JoinHandle, JoinSet};
use vesta_core::account::{AddWay, FlowStep};
use vesta_core::{
    AccountFailure, AccountFlow, AccountInput, AccountInputKind, AccountProvider,
    AccountProviderInfo, DeviceConfig, DeviceId, EndpointType, FoundStatus, FoundThing,
    LocalizedText, MAX_DEVICE_NAME_CHARS, RoomId, async_trait, clean_name,
};

use crate::blu::{self, BluAddr, BluConfig, BluEntry, GatewayMap, Part};
use crate::config::{Address, Component, Https, MAX_PASSWORD_CHARS, Password, Route, ShellyConfig};
use crate::discovery::{self, DeviceInfo, Finder, Heard, Mdns};
use crate::http::Http;
use crate::rpc::{Failure, Request};
use crate::{model, tls};

/// Opaque to the frontend; not the driver key.
pub const PROVIDER_ID: &str = "shelly_devices";

fn text(en: &str, es: &str) -> LocalizedText {
    LocalizedText::new(en, es)
}

/// How a search paces itself. Tests shorten it.
#[derive(Debug, Clone, Copy)]
struct Timing {
    /// Listening for announcements.
    listen: Duration,
    /// Each request to a device found.
    request: Duration,
}

impl Timing {
    const DEFAULT: Self = Self {
        listen: Duration::from_secs(5),
        request: Duration::from_secs(3),
    };
}

/// Finding Shelly devices on the home network, to add them.
pub struct ShellyDevices {
    finder: Arc<dyn Finder>,
    timing: Timing,
}

impl std::fmt::Debug for ShellyDevices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellyDevices").finish_non_exhaustive()
    }
}

impl ShellyDevices {
    /// Looking with multicast DNS, as a hub does.
    pub fn on_the_home_network() -> Self {
        Self::with_finder(Arc::new(Mdns::new()))
    }

    /// Looking with `finder` (tests, tools).
    pub fn with_finder(finder: Arc<dyn Finder>) -> Self {
        Self {
            finder,
            timing: Timing::DEFAULT,
        }
    }

    /// The same with other waits: listening `listen`, each request to a
    /// device at most `request`.
    #[must_use]
    pub fn with_waits(mut self, listen: Duration, request: Duration) -> Self {
        self.timing = Timing { listen, request };
        self
    }
}

#[async_trait]
impl AccountProvider for ShellyDevices {
    fn info(&self) -> AccountProviderInfo {
        AccountProviderInfo {
            id: PROVIDER_ID.to_owned(),
            name: "Shelly".to_owned(),
            summary: text(
                "Shelly switches, plugs, dimmers, blinds, energy meters and door, motion and temperature sensors in your home",
                "Interruptores, enchufes, reguladores, persianas, medidores de energía y sensores de puerta, movimiento y temperatura Shelly de tu casa",
            ),
            way: Some(AddWay::OnNetwork),
        }
    }

    async fn begin(
        &self,
        existing: Vec<DeviceConfig>,
    ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
        let home = Home::from_devices(&existing);
        let search = Search(tokio::spawn(search(
            Arc::clone(&self.finder),
            self.timing,
            home.clone(),
        )));
        Ok(Box::new(Flow {
            timing: self.timing,
            home,
            stage: Stage::Looking(search),
        }))
    }
}

/// What the home already has: its device ids, and its Shelly devices by
/// their own id (or address, for hand-written entries without one).
#[derive(Debug, Clone, Default)]
struct Home {
    ids: BTreeSet<String>,
    /// Shelly device id → what the home calls it and its parts.
    shelly: HashMap<String, Known>,
    hosts: HashMap<String, Known>,
    /// Bluetooth sensors already in the home, by address → their name.
    blu: HashMap<BluAddr, String>,
}

/// A Shelly device already in the home.
#[derive(Debug, Clone)]
struct Known {
    name: String,
    components: Vec<Component>,
    /// Where the home reaches it: its password is only ever used there.
    host: String,
    /// Its password, to ask it which Bluetooth sensors it hears.
    password: Option<Password>,
    /// Its pinned HTTPS key: the password goes to that key only.
    https: Option<Https>,
}

impl Home {
    fn from_devices(devices: &[DeviceConfig]) -> Self {
        let mut home = Self::default();
        for device in devices {
            home.ids.insert(device.id.to_string());
            if device.driver != crate::DRIVER {
                continue;
            }
            if blu::is_entry(&device.config) {
                if let Ok(entry) = BluEntry::from_value(&device.config) {
                    home.blu.insert(entry.blu.addr, device.name.clone());
                }
                continue;
            }
            let Ok(config) = ShellyConfig::from_value(&device.config) else {
                continue;
            };
            let known = Known {
                name: device.name.clone(),
                components: config.components,
                host: config.host.clone(),
                password: config.password,
                https: config.https,
            };
            match config.device_id {
                Some(id) => {
                    home.shelly.insert(id, known);
                }
                None => {
                    home.hosts.insert(config.host, known);
                }
            }
        }
        home
    }

    /// The HTTPS of a device the home reaches at `address` with a pinned
    /// key: the search asks it over HTTPS to that key, never plain HTTP.
    fn pinned_at(&self, address: &Address) -> Option<Https> {
        self.shelly
            .values()
            .chain(self.hosts.values())
            .filter(|known| Address::parse(&known.host).ok().as_ref() == Some(address))
            .find_map(|known| known.https)
    }

    /// The device as the home knows it, if it is already here.
    fn has(&self, info: &DeviceInfo, address: &Address) -> Option<&Known> {
        self.shelly
            .get(&info.id)
            .or_else(|| self.hosts.get(&address.to_string()))
    }
}

/// A Bluetooth sensor a device hears.
#[derive(Debug, Clone)]
pub(crate) struct BluFound {
    addr: BluAddr,
    /// Its name in the Shelly app.
    name: Option<String>,
    model: Option<u16>,
    model_name: Option<String>,
    parts: Vec<Part>,
}

impl BluFound {
    /// The sensors in a device's `map`, with what they report.
    fn all(map: &GatewayMap, status: &Map<String, Value>) -> Vec<Self> {
        let parts = map.parts(status);
        let mut found: Vec<Self> = Vec::new();
        for device in map.devices.values() {
            if found.iter().any(|known| known.addr == device.addr) {
                continue;
            }
            found.push(Self {
                addr: device.addr.clone(),
                name: device.name.clone(),
                model: device.model,
                model_name: device.model_name.clone(),
                parts: parts.get(&device.addr).cloned().unwrap_or_default(),
            });
        }
        found
    }

    /// The same sensor heard by another device: what either knows.
    fn merge(&mut self, other: &Self) {
        if self.name.is_none() {
            self.name.clone_from(&other.name);
        }
        if self.model.is_none() {
            self.model = other.model;
        }
        if self.model_name.is_none() {
            self.model_name.clone_from(&other.model_name);
        }
        for part in &other.parts {
            if !self.parts.contains(part) {
                self.parts.push(*part);
            }
        }
        self.parts.sort();
    }
}

/// A device found, and what it said.
#[derive(Debug, Clone)]
enum Probed {
    /// Read: its status and its settings (for names).
    Open {
        route: Route,
        info: DeviceInfo,
        status: Map<String, Value>,
        settings: Map<String, Value>,
        password: Option<Password>,
        blu: Vec<BluFound>,
    },
    /// It has a password.
    Locked { route: Route, info: DeviceInfo },
    /// Already in the home.
    Here {
        info: DeviceInfo,
        known: Known,
        blu: Vec<BluFound>,
    },
}

impl Probed {
    fn id(&self) -> &str {
        match self {
            Self::Open { info, .. } | Self::Locked { info, .. } | Self::Here { info, .. } => {
                &info.id
            }
        }
    }
}

/// The searching task, stopped when the flow goes.
struct Search(JoinHandle<Vec<Probed>>);

impl Drop for Search {
    fn drop(&mut self) {
        self.0.abort();
    }
}

enum Stage {
    Looking(Search),
    Password {
        found: Vec<Probed>,
        error: Option<AccountFailure>,
    },
    Review(Vec<Found>),
    Failed(AccountFailure),
}

/// A device in the list, and its entry when it can be added.
struct Found {
    thing: FoundThing,
    config: Option<DeviceConfig>,
    /// A sensor's: the device it is heard through, added with it (none
    /// when one that hears it is already in the home).
    needs: Option<String>,
}

struct Flow {
    timing: Timing,
    home: Home,
    stage: Stage,
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// What a device's read gives: its status, its settings, the Bluetooth
/// sensors it hears.
pub(crate) type Read = (Map<String, Value>, Map<String, Value>, Vec<BluFound>);

/// The Bluetooth sensors the device `id` with this `status` hears (none
/// when it does not say).
async fn sensors(
    http: &Http,
    route: &Route,
    id: &str,
    status: &Map<String, Value>,
    request: Duration,
) -> Vec<BluFound> {
    if !blu::has_blu(status) {
        return Vec::new();
    }
    match blu::read_map(http, route, Some(id), request.saturating_mul(2)).await {
        Ok(map) => BluFound::all(&map, status),
        Err(failure) => {
            tracing::debug!(%failure, "a Shelly device did not say which Bluetooth sensors it hears");
            Vec::new()
        }
    }
}

/// Reads the device `id`'s status and settings, with `password` if given.
pub(crate) async fn read(
    route: &Route,
    id: &str,
    password: Option<Password>,
    request: Duration,
) -> Result<Read, Failure> {
    let http = Http::new(request, password, crate::source_name())
        .map_err(|e| Failure::Protocol(e.to_string()))?;
    let status = object(http.call(route, Request::GetStatus).await?.result);
    // Only for names: a device that does not give them still works.
    let settings = match http.call(route, Request::GetConfig).await {
        Ok(answer) => object(answer.result),
        Err(failure) => {
            tracing::debug!(%failure, "a Shelly device did not give its names");
            Map::new()
        }
    };
    let blu = sensors(&http, route, id, &status, request).await;
    Ok((status, settings, blu))
}

/// The Bluetooth sensors a device already in the home hears. Its saved
/// password is only used at the address the home has for it, the way the
/// home reaches it (to its pinned key when it has one), and only for the
/// device that answers with its own id: something else claiming its id
/// elsewhere on the network, or showing another key, is never sent a proof
/// of it.
async fn heard_by(address: &Address, id: &str, known: &Known, request: Duration) -> Vec<BluFound> {
    if Address::parse(&known.host).ok().as_ref() != Some(address) {
        return Vec::new();
    }
    let route = Route {
        address: address.clone(),
        https: known.https,
    };
    let Ok(http) = Http::new(request, known.password.clone(), crate::source_name()) else {
        return Vec::new();
    };
    match http.call(&route, Request::GetStatus).await {
        Ok(answer) if answer.src.as_deref().is_none_or(|src| src == id) => {
            sensors(&http, &route, id, &object(answer.result), request).await
        }
        Ok(_) => Vec::new(),
        Err(failure) => {
            tracing::debug!(%failure, "a Shelly device of the home did not answer");
            Vec::new()
        }
    }
}

/// Who answers at `address`, and how it is reached. Where the home already
/// reaches a device with a pinned key, over HTTPS to that key only;
/// elsewhere plain HTTP, or, when it asks for HTTPS, HTTPS to the key it
/// shows at this first contact.
pub(crate) async fn meet(
    http: &Http,
    address: Address,
    pinned: Option<Https>,
    limit: Duration,
) -> Option<(Route, DeviceInfo)> {
    if let Some(https) = pinned {
        let route = Route {
            address,
            https: Some(https),
        };
        return match discovery::identify(http, &route).await {
            Ok(info) => Some((route, info)),
            Err(failure) => {
                // A changed key, or not there: never met plain, never
                // pinned again here (the driver says what to do).
                tracing::info!(%failure, "a Shelly device of the home did not answer to its key");
                None
            }
        };
    }
    let mut route = Route::plain(address);
    let failure = match discovery::identify(http, &route).await {
        Ok(info) => return Some((route, info)),
        Err(Failure::AsksForHttps { port }) => {
            match tls::first_contact(&route.address.host, port, limit).await {
                Ok(pin) => {
                    route.https = Some(Https::new(pin, port));
                    match discovery::identify(http, &route).await {
                        Ok(info) => return Some((route, info)),
                        Err(failure) => failure,
                    }
                }
                Err(failure) => {
                    tracing::info!(%failure, "a Shelly device asks for HTTPS and could not be met there");
                    return None;
                }
            }
        }
        Err(failure) => failure,
    };
    tracing::debug!(%failure, "something announced as a Shelly device did not say who it is");
    None
}

/// Asks one device who it is and, if it lets VESTA, what it has.
async fn probe(heard: Heard, timing: Timing, home: Home) -> Option<Probed> {
    let http = Http::new(timing.request, None, crate::source_name()).ok()?;
    let address = heard.address();
    let pinned = home.pinned_at(&address);
    let (route, info) = meet(&http, address, pinned, timing.request).await?;
    if info.generation.is_some_and(|generation| generation < 2) {
        return None;
    }
    if let Some(known) = home.has(&info, &route.address) {
        let blu = heard_by(&route.address, &info.id, known, timing.request).await;
        return Some(Probed::Here {
            known: known.clone(),
            info,
            blu,
        });
    }
    match read(&route, &info.id, None, timing.request).await {
        Ok((status, settings, blu)) => Some(Probed::Open {
            route,
            info,
            status,
            settings,
            password: None,
            blu,
        }),
        Err(Failure::NeedsPassword) => Some(Probed::Locked { route, info }),
        Err(failure) => {
            tracing::info!(%failure, "a Shelly device found did not answer");
            None
        }
    }
}

/// Listens, then asks every device heard (a few at a time).
async fn search(finder: Arc<dyn Finder>, timing: Timing, home: Home) -> Vec<Probed> {
    let heard = finder.find(timing.listen).await;
    tracing::info!(
        heard = heard.len(),
        "looked for Shelly devices on the home network"
    );
    let mut answered: Vec<Probed> = Vec::new();
    for chunk in heard
        .into_iter()
        .take(discovery::MAX_DEVICES)
        .collect::<Vec<_>>()
        .chunks(8)
    {
        let mut probes = JoinSet::new();
        for heard in chunk {
            probes.spawn(probe(*heard, timing, home.clone()));
        }
        while let Some(done) = probes.join_next().await {
            if let Ok(Some(probed)) = done {
                answered.push(probed);
            }
        }
    }
    // Every device answers at one address. Two answers with the same id are
    // two things claiming to be one device (one of them pretending, or
    // something between the Hub and it): neither is offered, rather than
    // whichever answered first (a device that asks for HTTPS always answers
    // after a plain one).
    let mut found: Vec<Probed> = Vec::new();
    let mut doubled: BTreeSet<String> = BTreeSet::new();
    for probed in answered {
        if found.iter().any(|known| known.id() == probed.id()) {
            doubled.insert(probed.id().to_owned());
        } else {
            found.push(probed);
        }
    }
    if !doubled.is_empty() {
        tracing::warn!(
            devices = doubled.len(),
            "more than one thing on the home network answers as the same Shelly device; it is not offered"
        );
        found.retain(|probed| !doubled.contains(probed.id()));
    }
    // The same order every time.
    found.sort_by(|a, b| a.id().cmp(b.id()));
    found
}

/// The name a device has in the Shelly app, else its model's.
pub(crate) fn device_name(info: &DeviceInfo, settings: &Map<String, Value>) -> String {
    settings
        .get("sys")
        .and_then(|sys| sys.get("device"))
        .and_then(|device| device.get("name"))
        .and_then(Value::as_str)
        .and_then(|name| clean_name(name, MAX_DEVICE_NAME_CHARS))
        .unwrap_or_else(|| match &info.app {
            Some(app) => clean_name(&format!("Shelly {app}"), MAX_DEVICE_NAME_CHARS)
                .unwrap_or_else(|| "Shelly".to_owned()),
            None => "Shelly".to_owned(),
        })
}

/// A plug's relays power whatever is plugged in.
pub(crate) fn is_plug(info: &DeviceInfo) -> bool {
    info.app
        .as_deref()
        .is_some_and(|app| app.to_ascii_lowercase().contains("plug"))
}

/// What the device mostly is, for the icon in the list.
pub(crate) fn kind_of(components: &[Component], info: &DeviceInfo) -> EndpointType {
    let has = |kind: &str| components.iter().any(|c| c.kind() == kind);
    if has("cover") {
        EndpointType::WindowCovering
    } else if has("light") {
        EndpointType::Light
    } else if has("switch") {
        if is_plug(info) {
            EndpointType::Outlet
        } else {
            EndpointType::Switch
        }
    } else {
        EndpointType::Meter
    }
}

/// The `config.json` entry for a device that can be added.
pub(crate) fn entry(
    id: &DeviceId,
    name: &str,
    route: &Route,
    info: &DeviceInfo,
    components: Vec<Component>,
    settings: &Map<String, Value>,
    password: Option<Password>,
) -> Option<DeviceConfig> {
    let mut endpoints = Map::new();
    for component in &components {
        let endpoint = model::endpoint_id(*component, &components);
        let mut presentation = Map::new();
        if matches!(component, Component::Switch { .. }) && is_plug(info) {
            presentation.insert("type".to_owned(), "outlet".into());
        }
        // A part's own name, when the device has several (a single part
        // takes the device's name).
        if components.len() > 1
            && let Some(part_name) = settings
                .get(&component.key())
                .and_then(|part| part.get("name"))
                .and_then(Value::as_str)
                .and_then(|name| clean_name(name, MAX_DEVICE_NAME_CHARS))
        {
            presentation.insert("name".to_owned(), part_name.into());
        }
        if !presentation.is_empty() {
            endpoints.insert(endpoint.to_string(), Value::Object(presentation));
        }
    }
    let mut config = ShellyConfig::new(route.address.to_string(), components);
    config.device_id = Some(info.id.clone());
    config.password = password;
    config.https = route.https;
    let config = serde_json::to_value(&config).ok()?;
    let mut device = json!({
        "id": id.as_str(),
        "name": name,
        "driver": crate::DRIVER,
        "config": config,
    });
    if !endpoints.is_empty() {
        device["endpoints"] = Value::Object(endpoints);
    }
    serde_json::from_value(device).ok()
}

/// A sensor's name: the one given in the Shelly app, else its model's.
fn sensor_name(found: &BluFound) -> String {
    found
        .name
        .as_deref()
        .and_then(|name| clean_name(name, MAX_DEVICE_NAME_CHARS))
        .or_else(|| {
            found
                .model
                .and_then(blu::model)
                .map(|model| model.name.to_owned())
        })
        .or_else(|| {
            found
                .model_name
                .as_deref()
                .and_then(|name| clean_name(&format!("Shelly BLU {name}"), MAX_DEVICE_NAME_CHARS))
        })
        .unwrap_or_else(|| "Shelly BLU".to_owned())
}

/// The `config.json` entry of a Bluetooth sensor: its address and what it
/// reports (never a key: the device that hears it keeps that).
fn sensor_entry(id: &DeviceId, name: &str, found: &BluFound) -> Option<DeviceConfig> {
    let entry = BluEntry {
        blu: BluConfig {
            addr: found.addr.clone(),
            model: found.model,
            parts: found.parts.clone(),
            max_silence_s: None,
        },
    };
    entry.blu.validate().ok()?;
    let config = serde_json::to_value(&entry).ok()?;
    serde_json::from_value(json!({
        "id": id.as_str(),
        "name": name,
        "driver": crate::DRIVER,
        "config": config,
    }))
    .ok()
}

/// A free device id from `name` (`living_room_plug`, then `_2`, …).
pub(crate) fn free_id(name: &str, taken: &BTreeSet<String>) -> Option<DeviceId> {
    let room = vesta_core::room::id_for_name(name, |id: &RoomId| taken.contains(id.as_str()))?;
    DeviceId::new(room.as_str()).ok()
}

impl Flow {
    /// The list, sorted by name, with an entry for each device and sensor
    /// that can be added.
    #[allow(clippy::too_many_lines)]
    fn review(&self, probed: Vec<Probed>) -> Vec<Found> {
        /// What a device's entry is written from.
        struct Addable {
            route: Route,
            info: DeviceInfo,
            components: Vec<Component>,
            settings: Map<String, Value>,
            password: Option<Password>,
        }
        enum Entry {
            Device(Addable),
            Sensor(BluFound),
        }
        /// A thing of the list before it has its ids.
        struct Listed {
            name: String,
            kind: EndpointType,
            status: FoundStatus,
            entry: Option<Entry>,
            /// A sensor's device to add with it (its place in `listed`).
            needs: Option<usize>,
        }
        /// A sensor, and the devices of the list that hear it (their place,
        /// and whether they are in the home already).
        struct Heard {
            sensor: BluFound,
            by: Vec<(usize, bool)>,
        }
        let mut listed: Vec<Listed> = Vec::with_capacity(probed.len());
        let mut heard: BTreeMap<BluAddr, Heard> = BTreeMap::new();
        let mut hear = |sensors: Vec<BluFound>, at: usize, here: bool| {
            for sensor in sensors {
                match heard.get_mut(&sensor.addr) {
                    Some(known) => {
                        known.sensor.merge(&sensor);
                        known.by.push((at, here));
                    }
                    None => {
                        heard.insert(
                            sensor.addr.clone(),
                            Heard {
                                sensor,
                                by: vec![(at, here)],
                            },
                        );
                    }
                }
            }
        };
        for probed in probed {
            match probed {
                Probed::Here { info, known, blu } => {
                    hear(blu, listed.len(), true);
                    listed.push(Listed {
                        kind: kind_of(&known.components, &info),
                        name: known.name,
                        status: FoundStatus::AlreadyAdded,
                        entry: None,
                        needs: None,
                    });
                }
                // Not opened by the password typed: left out this time.
                Probed::Locked { .. } => {}
                Probed::Open {
                    route,
                    info,
                    status,
                    settings,
                    password,
                    blu,
                } => {
                    let name = device_name(&info, &settings);
                    let components = model::components_of(&status);
                    if components.is_empty() {
                        listed.push(Listed {
                            name,
                            kind: model::other_kind(&status),
                            status: FoundStatus::Unsupported,
                            entry: None,
                            needs: None,
                        });
                    } else {
                        hear(blu, listed.len(), false);
                        listed.push(Listed {
                            name,
                            kind: kind_of(&components, &info),
                            status: FoundStatus::Ready,
                            entry: Some(Entry::Device(Addable {
                                route,
                                info,
                                components,
                                settings,
                                password,
                            })),
                            needs: None,
                        });
                    }
                }
            }
        }
        for (addr, Heard { sensor, by }) in heard {
            let name = sensor_name(&sensor);
            let thing = if let Some(known) = self.home.blu.get(&addr) {
                Listed {
                    name: known.clone(),
                    kind: EndpointType::Sensor,
                    status: FoundStatus::AlreadyAdded,
                    entry: None,
                    needs: None,
                }
            } else if !sensor.parts.iter().any(|part| part.senses()) {
                // A button, or nothing VESTA shows: not offered.
                Listed {
                    name,
                    kind: EndpointType::Sensor,
                    status: FoundStatus::Unsupported,
                    entry: None,
                    needs: None,
                }
            } else {
                let here = by.iter().any(|(_, here)| *here);
                Listed {
                    name,
                    kind: EndpointType::Sensor,
                    status: FoundStatus::Ready,
                    entry: Some(Entry::Sensor(sensor)),
                    needs: if here {
                        None
                    } else {
                        by.first().map(|(at, _)| *at)
                    },
                }
            };
            listed.push(thing);
        }
        let mut order: Vec<usize> = (0..listed.len()).collect();
        order.sort_by_key(|at| listed[*at].name.to_lowercase());
        // Each thing's id, by its place in `listed`.
        let mut ids: Vec<String> = vec![String::new(); listed.len()];
        for (index, at) in order.iter().enumerate() {
            ids[*at] = format!("thing_{}", index + 1);
        }
        let mut taken = self.home.ids.clone();
        let mut slots: Vec<Option<Listed>> = listed.into_iter().map(Some).collect();
        let mut found = Vec::with_capacity(slots.len());
        for at in order {
            let Some(listed) = slots[at].take() else {
                continue;
            };
            let config = listed.entry.and_then(|entry| {
                let id = free_id(&listed.name, &taken)?;
                match entry {
                    Entry::Device(addable) => self::entry(
                        &id,
                        &listed.name,
                        &addable.route,
                        &addable.info,
                        addable.components,
                        &addable.settings,
                        addable.password,
                    ),
                    Entry::Sensor(sensor) => sensor_entry(&id, &listed.name, &sensor),
                }
            });
            if let Some(config) = &config {
                taken.insert(config.id.to_string());
            }
            let status = match (&config, listed.status) {
                // Could not be written down: not offered.
                (None, FoundStatus::Ready) => FoundStatus::Unsupported,
                (_, status) => status,
            };
            found.push(Found {
                thing: FoundThing {
                    id: ids[at].clone(),
                    name: listed.name,
                    kind: listed.kind,
                    status,
                    note: None,
                },
                needs: listed.needs.map(|needed| ids[needed].clone()),
                config,
            });
        }
        found
    }

    /// Moves on once the search is done.
    async fn advance(&mut self) {
        let Stage::Looking(search) = &mut self.stage else {
            return;
        };
        if !search.0.is_finished() {
            return;
        }
        let probed = match (&mut search.0).await {
            Ok(probed) => probed,
            Err(_) => {
                self.stage = Stage::Failed(AccountFailure::Other);
                return;
            }
        };
        let locked = probed.iter().any(|p| matches!(p, Probed::Locked { .. }));
        self.stage = if probed.is_empty() {
            Stage::Failed(AccountFailure::NothingFound)
        } else if locked {
            Stage::Password {
                found: probed,
                error: None,
            }
        } else {
            Stage::Review(self.review(probed))
        };
    }
}

fn password_step(error: Option<AccountFailure>) -> FlowStep {
    FlowStep::Ask {
        title: text("Some of them have a password", "Algunos tienen contraseña"),
        help: vec![
            text(
                "One or more of your Shelly devices are protected with a password, set in the Shelly app.",
                "Uno o más de tus dispositivos Shelly están protegidos con una contraseña, puesta en la app Shelly.",
            ),
            text("Type that password here.", "Escribe aquí esa contraseña."),
            text(
                "If they have different passwords, the ones with this password are added now. Do this again for the others.",
                "Si tienen contraseñas distintas, ahora se añaden los que tienen esta. Repite esto para los demás.",
            ),
        ],
        input: AccountInput {
            kind: AccountInputKind::Secret,
            label: text("Password", "Contraseña"),
            max_chars: u16::try_from(MAX_PASSWORD_CHARS).unwrap_or(u16::MAX),
            skip: None,
        },
        error,
    }
}

#[async_trait]
impl AccountFlow for Flow {
    async fn step(&mut self) -> FlowStep {
        self.advance().await;
        match &self.stage {
            Stage::Looking(_) => FlowStep::Working {
                title: text(
                    "Looking for Shelly devices in your home…",
                    "Buscando dispositivos Shelly en tu casa…",
                ),
            },
            Stage::Password { error, .. } => password_step(*error),
            Stage::Review(found) => FlowStep::Review {
                found: found.iter().map(|found| found.thing.clone()).collect(),
            },
            Stage::Failed(reason) => FlowStep::Failed { reason: *reason },
        }
    }

    async fn answer(&mut self, value: &str) -> Result<(), AccountFailure> {
        let Stage::Password { found, error } = &mut self.stage else {
            return Err(AccountFailure::Other);
        };
        // A password is taken as typed (spaces too), within what a device
        // accepts.
        if value.is_empty()
            || value.chars().count() > MAX_PASSWORD_CHARS
            || value.chars().any(char::is_control)
        {
            *error = Some(AccountFailure::WrongAnswer);
            return Err(AccountFailure::WrongAnswer);
        }
        let password = Password::new(value);
        let mut tries = JoinSet::new();
        for (index, probed) in found.iter().enumerate() {
            if let Probed::Locked { route, info } = probed {
                let route = route.clone();
                let id = info.id.clone();
                let password = password.clone();
                let request = self.timing.request;
                tries.spawn(
                    async move { (index, read(&route, &id, Some(password), request).await) },
                );
            }
        }
        let mut opened = 0;
        while let Some(done) = tries.join_next().await {
            let Ok((index, result)) = done else {
                continue;
            };
            match result {
                Ok((status, settings, blu)) => {
                    if let Some(Probed::Locked { route, info }) = found.get(index).cloned() {
                        found[index] = Probed::Open {
                            route,
                            info,
                            status,
                            settings,
                            password: Some(password.clone()),
                            blu,
                        };
                        opened += 1;
                    }
                }
                Err(Failure::WrongPassword) => {}
                Err(failure) => {
                    tracing::info!(%failure, "a Shelly device with a password did not answer")
                }
            }
        }
        if opened == 0 {
            *error = Some(AccountFailure::WrongAnswer);
            return Err(AccountFailure::WrongAnswer);
        }
        let probed = std::mem::take(found);
        self.stage = Stage::Review(self.review(probed));
        Ok(())
    }

    async fn finish(&mut self, chosen: &[String]) -> Result<Vec<DeviceConfig>, AccountFailure> {
        let Stage::Review(found) = &mut self.stage else {
            return Err(AccountFailure::Gone);
        };
        // A sensor brings the device it is heard through, when none that
        // hears it is in the home yet.
        let mut wanted: BTreeSet<&str> = chosen.iter().map(String::as_str).collect();
        let needed: Vec<String> = found
            .iter()
            .filter(|found| wanted.contains(found.thing.id.as_str()) && found.config.is_some())
            .filter_map(|found| found.needs.clone())
            .collect();
        wanted.extend(needed.iter().map(String::as_str));
        let configs = found
            .iter_mut()
            .filter(|found| wanted.contains(found.thing.id.as_str()))
            .filter_map(|found| found.config.take())
            .collect();
        // Handed over once; the passwords of what was not chosen go now.
        self.stage = Stage::Failed(AccountFailure::Gone);
        Ok(configs)
    }
}
