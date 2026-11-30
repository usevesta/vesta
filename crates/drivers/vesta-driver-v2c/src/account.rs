//! Adding a V2C charger from the panel, through the "connect an app" seam
//! (`docs/architecture/accounts.md`), with nothing to sign in to: VESTA
//! looks for chargers on the home network, as it does for Shelly devices.
//!
//! The charger does not announce itself. Neither V2C's documents nor any
//! integration (Home Assistant's `v2c`, `pytrydan`, evcc) mention multicast
//! DNS or any other announcement: they all ask for the charger's address.
//! So VESTA asks the home network, gently (README, "Adding it from the
//! panel"):
//!
//! 1. **Looking** (`working`), once per attempt: the addresses of the
//!    chargers already in the home, then every other address of this hub's
//!    own network (its `/24`, only when it is a private one), each asked
//!    for its readings: `GET /RealTimeData`, the one request the driver
//!    makes every few seconds anyway. [`PARALLEL`] at a time, 1 s to
//!    connect, 3 s to answer, the whole search cut off after
//!    [`MAX_SEARCH`]. Only an answer with a charger's `ID` and
//!    `ChargeState` counts.
//! 2. **Review**: each charger that answered, `ready` or `already_added`
//!    (its ID is the one of a charger in the home), and each charger of the
//!    home that did not answer, `not_found`.
//! 3. The chosen ones become ordinary entries for the `v2c` driver: the
//!    address it answered at, its ID from the reading, the default readings
//!    (the grid and the house). Whether the home has solar panels or a
//!    battery the charger cannot say; the household says it later, in the
//!    charger's settings.
//!
//! Nothing here uses the internet, nothing is written to any charger, and
//! nothing a person types is asked for.

use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use serde_json::json;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, timeout_at};
use vesta_core::account::FlowStep;
use vesta_core::{
    AccountFailure, AccountFlow, AccountProvider, AccountProviderInfo, DeviceConfig, EndpointType,
    FoundStatus, FoundThing, LocalizedText, async_trait,
};

use crate::api::Reading;
use crate::config::{Address, V2cConfig};
use crate::discovery;
use crate::http::Http;

/// Opaque to the frontend; not the driver key.
pub const PROVIDER_ID: &str = "v2c_chargers";

/// Addresses asked at the same time (as when the driver looks for a
/// charger that moved).
pub const PARALLEL: usize = discovery::PARALLEL;

/// The longest one search runs, whatever the network does.
pub const MAX_SEARCH: Duration = Duration::from_secs(45);

/// The most addresses one search asks: this hub's `/24` (253) and the
/// chargers already in the home.
pub const MAX_ADDRESSES: usize = 300;

/// The name a new charger gets (the household can rename it), and the id
/// it is saved under.
const NAME: &str = "Car charger";
const ID: &str = "car_charger";

fn text(en: &str, es: &str) -> LocalizedText {
    LocalizedText::new(en, es)
}

/// How long each address has.
#[derive(Debug, Clone, Copy)]
struct Waits {
    /// To open a connection: on a home network a charger accepts at once,
    /// so an address where nobody answers is given up quickly.
    connect: Duration,
    /// For the whole request: the charger answers slowly (up to ~2 s).
    answer: Duration,
}

impl Waits {
    const DEFAULT: Self = Self {
        connect: Duration::from_secs(1),
        answer: Duration::from_secs(3),
    };
}

/// Where a search looks.
#[derive(Debug, Clone)]
enum Place {
    /// The chargers already in the home, and this hub's own network.
    HomeNetwork,
    /// Exactly these addresses, nothing else (tests and tools).
    Only(Vec<Address>),
}

impl Place {
    /// Whether every address it would ask is this machine itself.
    #[cfg(test)]
    fn loopback_only(&self) -> bool {
        match self {
            Self::HomeNetwork => false,
            Self::Only(addresses) => addresses.iter().all(Address::is_loopback),
        }
    }

    /// The addresses to ask, each once, the home's chargers first.
    fn addresses(&self, home: &Home) -> Vec<Address> {
        let mut addresses: Vec<Address> = Vec::new();
        let mut add = |address: Address| {
            if !addresses.contains(&address) {
                addresses.push(address);
            }
        };
        match self {
            Self::Only(only) => only.iter().cloned().for_each(&mut add),
            Self::HomeNetwork => {
                home.chargers
                    .iter()
                    .filter_map(|charger| charger.address.clone())
                    .for_each(&mut add);
                discovery::home_network(discovery::local_ipv4(None))
                    .into_iter()
                    .for_each(&mut add);
            }
        }
        addresses.truncate(MAX_ADDRESSES);
        addresses
    }
}

/// Finding V2C chargers on the home network, to add them.
pub struct V2cChargers {
    place: Place,
    waits: Waits,
}

impl std::fmt::Debug for V2cChargers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("V2cChargers").finish_non_exhaustive()
    }
}

impl V2cChargers {
    /// Looking on this hub's own network, as a hub does.
    pub fn on_the_home_network() -> Self {
        Self {
            place: Place::HomeNetwork,
            waits: Waits::DEFAULT,
        }
    }

    /// Asking exactly these addresses (IPv4) and nothing else: not the
    /// home network, not the chargers already in the home (tests, tools).
    pub fn only(addresses: impl IntoIterator<Item = SocketAddr>) -> Self {
        let addresses = addresses
            .into_iter()
            .filter_map(|address| match address.ip() {
                IpAddr::V4(ip) => Some(Address {
                    host: ip.to_string(),
                    port: address.port(),
                }),
                IpAddr::V6(_) => None,
            })
            .collect();
        Self {
            place: Place::Only(addresses),
            waits: Waits::DEFAULT,
        }
    }

    /// The same with other waits: `connect` to open a connection, `answer`
    /// for the whole request.
    #[must_use]
    pub fn with_waits(mut self, connect: Duration, answer: Duration) -> Self {
        self.waits = Waits { connect, answer };
        self
    }
}

#[async_trait]
impl AccountProvider for V2cChargers {
    fn info(&self) -> AccountProviderInfo {
        AccountProviderInfo {
            id: PROVIDER_ID.to_owned(),
            name: "V2C".to_owned(),
            summary: text(
                "Your V2C car charger, and the power your home uses that it measures",
                "Tu cargador de coche V2C, y el consumo de tu casa que mide",
            ),
        }
    }

    async fn begin(
        &self,
        existing: Vec<DeviceConfig>,
    ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
        // There is a real charger on the network this is developed on: a
        // test only ever asks pretend chargers on this machine.
        #[cfg(test)]
        assert!(
            self.place.loopback_only(),
            "a test never asks the home network, only 127.0.0.1"
        );
        let home = Home::from_devices(&existing);
        let addresses = self.place.addresses(&home);
        let search = Search(tokio::spawn(search(addresses, self.waits)));
        Ok(Box::new(Flow {
            home,
            stage: Stage::Looking(search),
        }))
    }
}

/// A charger already in the home.
#[derive(Debug, Clone)]
struct HomeCharger {
    name: String,
    /// Where it is set to be (unknown when its entry cannot be read).
    address: Option<Address>,
    /// Its ID, when its entry has one.
    id: Option<String>,
}

/// What the home already has: every device id and name (so a new charger
/// gets free ones), and its V2C chargers.
#[derive(Debug, Clone, Default)]
struct Home {
    ids: BTreeSet<String>,
    names: BTreeSet<String>,
    chargers: Vec<HomeCharger>,
}

impl Home {
    fn from_devices(devices: &[DeviceConfig]) -> Self {
        let mut home = Self::default();
        for device in devices {
            home.ids.insert(device.id.to_string());
            home.names.insert(device.name.to_lowercase());
            if device.driver != crate::DRIVER {
                continue;
            }
            let config = V2cConfig::from_value(&device.config).ok();
            home.chargers.push(HomeCharger {
                name: device.name.clone(),
                address: config.as_ref().and_then(|config| config.address().ok()),
                id: config.and_then(|config| config.charger_id),
            });
        }
        home
    }

    /// A free name and id for one more charger: "Car charger"
    /// (`car_charger`), then "Car charger 2" (`car_charger_2`), …
    fn free_name(&mut self) -> Option<(String, String)> {
        (1..=999).find_map(|n| {
            let (name, id) = if n == 1 {
                (NAME.to_owned(), ID.to_owned())
            } else {
                (format!("{NAME} {n}"), format!("{ID}_{n}"))
            };
            (!self.names.contains(&name.to_lowercase()) && !self.ids.contains(&id)).then(|| {
                self.names.insert(name.to_lowercase());
                self.ids.insert(id.clone());
                (name, id)
            })
        })
    }
}

/// An answer that is a charger's: its ID and its state.
fn is_charger(reading: &Reading) -> bool {
    reading.id.is_some() && reading.charge_state.is_some()
}

/// Asks every address for its readings, [`PARALLEL`] at a time, and
/// returns the chargers that answered, in the order they were asked.
async fn search(addresses: Vec<Address>, waits: Waits) -> Vec<(Address, Reading)> {
    let Ok(http) = Http::with_waits(waits.connect, waits.answer) else {
        return Vec::new();
    };
    let asked = addresses.len();
    let deadline = Instant::now() + MAX_SEARCH;
    let mut waiting = addresses.into_iter().enumerate();
    let mut asking = JoinSet::new();
    let mut answered: Vec<(usize, Address, Reading)> = Vec::new();
    loop {
        while asking.len() < PARALLEL {
            let Some((index, address)) = waiting.next() else {
                break;
            };
            let http = http.clone();
            asking.spawn(async move {
                let reading = http.read(&address).await.ok().filter(is_charger);
                (index, address, reading)
            });
        }
        match timeout_at(deadline, asking.join_next()).await {
            Ok(Some(Ok((index, address, Some(reading))))) => {
                answered.push((index, address, reading));
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => {
                tracing::info!("stopped looking for V2C chargers: it took too long");
                asking.abort_all();
                break;
            }
        }
    }
    answered.sort_by_key(|(index, ..)| *index);
    tracing::info!(
        asked,
        chargers = answered.len(),
        "looked for V2C chargers on the home network"
    );
    answered
        .into_iter()
        .map(|(_, address, reading)| (address, reading))
        .collect()
}

/// The searching task, stopped when the flow goes.
struct Search(JoinHandle<Vec<(Address, Reading)>>);

impl Drop for Search {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A charger in the list, and its entry when it can be added.
struct Found {
    thing: FoundThing,
    config: Option<DeviceConfig>,
}

enum Stage {
    Looking(Search),
    Review(Vec<Found>),
    Failed(AccountFailure),
}

struct Flow {
    home: Home,
    stage: Stage,
}

/// While the search runs.
fn looking() -> LocalizedText {
    text(
        "Looking for your V2C car charger at home…",
        "Buscando tu cargador de coche V2C en casa…",
    )
}

/// The `config.json` entry for a charger found at `address`.
fn entry(id: &str, name: &str, address: &Address, charger_id: &str) -> Option<DeviceConfig> {
    let config = json!({ "host": address.to_string(), "charger_id": charger_id });
    V2cConfig::from_value(&config).ok()?;
    serde_json::from_value(json!({
        "id": id,
        "name": name,
        "driver": crate::DRIVER,
        "config": config,
    }))
    .ok()
}

/// The list: new chargers first (in the order they were asked), then the
/// home's own, those that answered and those that did not.
fn review(mut home: Home, answered: Vec<(Address, Reading)>) -> Stage {
    // Each home charger's ID: as saved, else as it answered at its address.
    let home_ids: Vec<Option<String>> = home
        .chargers
        .iter()
        .map(|charger| {
            charger.id.clone().or_else(|| {
                let address = charger.address.as_ref()?;
                answered
                    .iter()
                    .find(|(at, _)| at == address)
                    .and_then(|(_, reading)| reading.id.clone())
            })
        })
        .collect();
    let mut answered_home = vec![false; home.chargers.len()];
    let mut seen = BTreeSet::new();
    let mut new: Vec<(String, FoundStatus, Option<DeviceConfig>)> = Vec::new();
    for (address, reading) in answered {
        let Some(id) = reading.id else { continue };
        // The same charger at two addresses is listed once.
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(here) = home_ids
            .iter()
            .position(|known| known.as_ref() == Some(&id))
        {
            answered_home[here] = true;
            continue;
        }
        let Some((device_id, name)) = home.free_name().map(|(name, id)| (id, name)) else {
            continue;
        };
        let config = entry(&device_id, &name, &address, &id);
        let status = if config.is_some() {
            FoundStatus::Ready
        } else {
            // An ID the driver cannot keep: not offered.
            FoundStatus::Unsupported
        };
        new.push((name, status, config));
    }
    let mut home_list: Vec<(String, FoundStatus)> = home
        .chargers
        .iter()
        .zip(answered_home)
        .map(|(charger, answered)| {
            let status = if answered {
                FoundStatus::AlreadyAdded
            } else {
                FoundStatus::NotFound
            };
            (charger.name.clone(), status)
        })
        .collect();
    home_list
        .sort_by_key(|(name, status)| (*status != FoundStatus::AlreadyAdded, name.to_lowercase()));
    let listed: Vec<(String, FoundStatus, Option<DeviceConfig>)> = new
        .into_iter()
        .chain(
            home_list
                .into_iter()
                .map(|(name, status)| (name, status, None)),
        )
        .collect();
    if listed.is_empty() {
        return Stage::Failed(AccountFailure::NothingFound);
    }
    Stage::Review(
        listed
            .into_iter()
            .enumerate()
            .map(|(index, (name, status, config))| Found {
                thing: FoundThing {
                    id: format!("charger_{}", index + 1),
                    name,
                    kind: EndpointType::EvCharger,
                    status,
                },
                config,
            })
            .collect(),
    )
}

impl Flow {
    /// Moves on once the search is done.
    async fn advance(&mut self) {
        let Stage::Looking(search) = &mut self.stage else {
            return;
        };
        if !search.0.is_finished() {
            return;
        }
        self.stage = match (&mut search.0).await {
            Ok(answered) => review(self.home.clone(), answered),
            Err(_) => Stage::Failed(AccountFailure::Other),
        };
    }
}

#[async_trait]
impl AccountFlow for Flow {
    async fn step(&mut self) -> FlowStep {
        self.advance().await;
        match &self.stage {
            Stage::Looking(_) => FlowStep::Working { title: looking() },
            Stage::Review(found) => FlowStep::Review {
                found: found.iter().map(|found| found.thing.clone()).collect(),
            },
            Stage::Failed(reason) => FlowStep::Failed { reason: *reason },
        }
    }

    /// Nothing is ever asked.
    async fn answer(&mut self, _value: &str) -> Result<(), AccountFailure> {
        Err(AccountFailure::Other)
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
        // Handed over once.
        self.stage = Stage::Failed(AccountFailure::Gone);
        Ok(configs)
    }
}

#[cfg(test)]
mod tests;
