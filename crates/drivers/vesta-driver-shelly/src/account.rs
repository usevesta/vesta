//! Adding Shelly devices from the panel, through the "connect an app" seam
//! (`docs/architecture/accounts.md`), though there is nothing to sign in
//! to: VESTA looks for the devices on the home network.
//!
//! 1. **Looking** (`working`): listens for devices announcing themselves
//!    (multicast DNS, [`crate::discovery`]) and asks each one who it is
//!    and what it has (`Shelly.GetDeviceInfo`, `Shelly.GetStatus`,
//!    `Shelly.GetConfig` for the names given in the Shelly app).
//! 2. **A password, only if needed** (`ask`): when a device not yet in the
//!    home has a password, the panel asks for it once. It is tried on every
//!    such device; it is accepted when it opens at least one. Devices with
//!    another password are left out this time (the help says so); doing
//!    this again adds them.
//! 3. **Review**: every device found, as `ready`, `already_added` (its id is
//!    in the home) or `unsupported` (none of its parts is one this driver
//!    shows: sensors on batteries, colour lights, inputs only, …).
//! 4. The chosen ones become ordinary `config.json` entries for the `shelly`
//!    driver, with the parts the device reported, the names it has and, if
//!    set, its password.
//!
//! Nothing here uses the internet. What is typed (the password) goes only
//! to the devices found and into their entries; the flow forgets it when
//! it ends.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::task::{JoinHandle, JoinSet};
use vesta_core::account::FlowStep;
use vesta_core::{
    AccountFailure, AccountFlow, AccountInput, AccountInputKind, AccountProvider,
    AccountProviderInfo, DeviceConfig, DeviceId, EndpointType, FoundStatus, FoundThing,
    LocalizedText, MAX_DEVICE_NAME_CHARS, RoomId, async_trait, clean_name,
};

use crate::config::{Address, Component, MAX_PASSWORD_CHARS, Password, ShellyConfig};
use crate::discovery::{self, DeviceInfo, Finder, Heard, Mdns};
use crate::http::Http;
use crate::model;
use crate::rpc::{Failure, Request};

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
                "Shelly switches, plugs, dimmers, blinds and energy meters in your home",
                "Interruptores, enchufes, reguladores, persianas y medidores de energía Shelly de tu casa",
            ),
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
}

/// A Shelly device already in the home.
#[derive(Debug, Clone)]
struct Known {
    name: String,
    components: Vec<Component>,
}

impl Home {
    fn from_devices(devices: &[DeviceConfig]) -> Self {
        let mut home = Self::default();
        for device in devices {
            home.ids.insert(device.id.to_string());
            if device.driver != crate::DRIVER {
                continue;
            }
            let Ok(config) = ShellyConfig::from_value(&device.config) else {
                continue;
            };
            let known = Known {
                name: device.name.clone(),
                components: config.components,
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

    /// The device as the home knows it, if it is already here.
    fn has(&self, info: &DeviceInfo, address: &Address) -> Option<&Known> {
        self.shelly
            .get(&info.id)
            .or_else(|| self.hosts.get(&address.to_string()))
    }
}

/// A device found, and what it said.
#[derive(Debug, Clone)]
enum Probed {
    /// Read: its status and its settings (for names).
    Open {
        address: Address,
        info: DeviceInfo,
        status: Map<String, Value>,
        settings: Map<String, Value>,
        password: Option<Password>,
    },
    /// It has a password.
    Locked { address: Address, info: DeviceInfo },
    /// Already in the home.
    Here { info: DeviceInfo, known: Known },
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

/// Reads a device's status and settings, with `password` if given.
async fn read(
    address: &Address,
    password: Option<Password>,
    request: Duration,
) -> Result<(Map<String, Value>, Map<String, Value>), Failure> {
    let http = Http::new(request, password, crate::source_name())
        .map_err(|e| Failure::Protocol(e.to_string()))?;
    let status = object(http.call(address, Request::GetStatus).await?.result);
    // Only for names: a device that does not give them still works.
    let settings = match http.call(address, Request::GetConfig).await {
        Ok(answer) => object(answer.result),
        Err(failure) => {
            tracing::debug!(%failure, "a Shelly device did not give its names");
            Map::new()
        }
    };
    Ok((status, settings))
}

/// Asks one device who it is and, if it lets VESTA, what it has.
async fn probe(heard: Heard, timing: Timing, home: Home) -> Option<Probed> {
    let address = heard.address();
    let http = Http::new(timing.request, None, crate::source_name()).ok()?;
    let info = match discovery::identify(&http, &address).await {
        Ok(info) => info,
        Err(failure) => {
            tracing::debug!(%failure, "something announced as a Shelly device did not say who it is");
            return None;
        }
    };
    if info.generation.is_some_and(|generation| generation < 2) {
        return None;
    }
    if let Some(known) = home.has(&info, &address) {
        return Some(Probed::Here {
            known: known.clone(),
            info,
        });
    }
    match read(&address, None, timing.request).await {
        Ok((status, settings)) => Some(Probed::Open {
            address,
            info,
            status,
            settings,
            password: None,
        }),
        Err(Failure::NeedsPassword) => Some(Probed::Locked { address, info }),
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
    let mut found: Vec<Probed> = Vec::new();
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
            if let Ok(Some(probed)) = done
                && !found.iter().any(|known| known.id() == probed.id())
            {
                found.push(probed);
            }
        }
    }
    // The same order every time.
    found.sort_by(|a, b| a.id().cmp(b.id()));
    found
}

/// The name a device has in the Shelly app, else its model's.
fn device_name(info: &DeviceInfo, settings: &Map<String, Value>) -> String {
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
fn is_plug(info: &DeviceInfo) -> bool {
    info.app
        .as_deref()
        .is_some_and(|app| app.to_ascii_lowercase().contains("plug"))
}

/// What the device mostly is, for the icon in the list.
fn kind_of(components: &[Component], info: &DeviceInfo) -> EndpointType {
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
fn entry(
    id: &DeviceId,
    name: &str,
    address: &Address,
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
    let mut config = ShellyConfig::new(address.to_string(), components);
    config.device_id = Some(info.id.clone());
    config.password = password;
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

/// A free device id from `name` (`living_room_plug`, then `_2`, …).
fn free_id(name: &str, taken: &BTreeSet<String>) -> Option<DeviceId> {
    let room = vesta_core::room::id_for_name(name, |id: &RoomId| taken.contains(id.as_str()))?;
    DeviceId::new(room.as_str()).ok()
}

impl Flow {
    /// The list, sorted by name, with an entry for each device that can be
    /// added.
    fn review(&self, probed: Vec<Probed>) -> Vec<Found> {
        /// What an entry is written from.
        struct Addable {
            address: Address,
            info: DeviceInfo,
            components: Vec<Component>,
            settings: Map<String, Value>,
            password: Option<Password>,
        }
        /// A device of the list before it has its ids.
        struct Listed {
            name: String,
            kind: EndpointType,
            status: FoundStatus,
            addable: Option<Addable>,
        }
        let mut listed: Vec<Listed> = Vec::with_capacity(probed.len());
        for probed in probed {
            match probed {
                Probed::Here { info, known } => listed.push(Listed {
                    kind: kind_of(&known.components, &info),
                    name: known.name,
                    status: FoundStatus::AlreadyAdded,
                    addable: None,
                }),
                // Not opened by the password typed: left out this time.
                Probed::Locked { .. } => {}
                Probed::Open {
                    address,
                    info,
                    status,
                    settings,
                    password,
                } => {
                    let name = device_name(&info, &settings);
                    let components = model::components_of(&status);
                    listed.push(if components.is_empty() {
                        Listed {
                            name,
                            kind: model::other_kind(&status),
                            status: FoundStatus::Unsupported,
                            addable: None,
                        }
                    } else {
                        Listed {
                            name,
                            kind: kind_of(&components, &info),
                            status: FoundStatus::Ready,
                            addable: Some(Addable {
                                address,
                                info,
                                components,
                                settings,
                                password,
                            }),
                        }
                    });
                }
            }
        }
        listed.sort_by_key(|listed| listed.name.to_lowercase());
        let mut taken = self.home.ids.clone();
        let mut found = Vec::with_capacity(listed.len());
        for (index, listed) in listed.into_iter().enumerate() {
            let config = listed.addable.and_then(|addable| {
                let id = free_id(&listed.name, &taken)?;
                entry(
                    &id,
                    &listed.name,
                    &addable.address,
                    &addable.info,
                    addable.components,
                    &addable.settings,
                    addable.password,
                )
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
                    id: format!("thing_{}", index + 1),
                    name: listed.name,
                    kind: listed.kind,
                    status,
                },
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
            if let Probed::Locked { address, .. } = probed {
                let address = address.clone();
                let password = password.clone();
                let request = self.timing.request;
                tries.spawn(async move { (index, read(&address, Some(password), request).await) });
            }
        }
        let mut opened = 0;
        while let Some(done) = tries.join_next().await {
            let Ok((index, result)) = done else {
                continue;
            };
            match result {
                Ok((status, settings)) => {
                    if let Some(Probed::Locked { address, info }) = found.get(index).cloned() {
                        found[index] = Probed::Open {
                            address,
                            info,
                            status,
                            settings,
                            password: Some(password.clone()),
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
        let configs = found
            .iter_mut()
            .filter(|found| chosen.contains(&found.thing.id))
            .filter_map(|found| found.config.take())
            .collect();
        // Handed over once; the passwords of what was not chosen go now.
        self.stage = Stage::Failed(AccountFailure::Gone);
        Ok(configs)
    }
}
