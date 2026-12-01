//! Shelly's "something new": a device out of its box set up through the
//! radio a phone lends (`new-devices.md`, section 4, steps 1 to 9).
//!
//! **Step 4a: not offered yet.** It goes as far as the device joining the
//! Wi-Fi and being found on the home network, and hands over the entry the
//! way the search does. Saving it first with a password of the home's,
//! protecting it and replacing an earlier entry of the same device (steps
//! 10 to 14) come with step 4b, and only then is it offered: a household
//! never gets a device set up by VESTA without its password.
//!
//! The words are the design's (section 5, "On the phone, step by step").

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use vesta_core::account::{
    AddProblem, AddWay, Advert, FlowStep, NearbyRadio, RadioError, RadioFilter, WifiCredentials,
    WifiProblem, WifiSecurity,
};
use vesta_core::{
    AccountFailure, AccountFlow, AccountInput, AccountInputKind, AccountProvider,
    AccountProviderInfo, DeviceConfig, EndpointType, FoundStatus, FoundThing, LocalizedText,
    async_trait,
};

use super::air::{ALLTERCO, ShellyAdvert};
use super::gatt::{BleError, BleRpc, RPC_SERVICE};
use super::near::{self, Identity, Watch};
use super::setup::Setup;
use crate::account::{self, free_id};
use crate::config::{Address, Route};
use crate::discovery::{DeviceInfo, Finder, Mdns};
use crate::http::Http;
use crate::model;

pub const PROVIDER_ID: &str = "shelly_new";
/// The thing the last list offers.
const THE_DEVICE: &str = "device";
/// Tries of the physical check, and of the Wi-Fi password (the Hub counts
/// those too).
const MAX_TRIES: u8 = 3;
/// After "Now", the flips are counted for this long.
const CHECK_WINDOW: Duration = Duration::from_secs(15);
/// How often the check reads the device: the same before and after "Now".
const CHECK_POLL: Duration = Duration::from_millis(250);
/// The check ends early this long after the last flip, once enough.
const CHECK_QUIET: Duration = Duration::from_secs(3);
/// The port of a device's own page and RPC on the home network.
const HTTP_PORT: u16 = 80;

fn text(en: &str, es: &str) -> LocalizedText {
    LocalizedText::new(en, es)
}

#[derive(Debug, Clone, Copy)]
struct Timing {
    scan: Duration,
    find: Duration,
    request: Duration,
    join: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            scan: Duration::from_secs(5),
            find: Duration::from_secs(20),
            request: Duration::from_secs(5),
            join: near::JOIN_WAIT,
        }
    }
}

/// The provider: a Shelly out of its box, near the person.
pub struct ShellyNew {
    finder: Arc<dyn Finder>,
    timing: Timing,
    http_port: u16,
    /// Tests only: a device that reports a loopback address.
    loopback_ok: bool,
    /// Tests only: the physical check's count and moment, instead of
    /// random ones.
    check: Option<(u8, Duration)>,
}

impl std::fmt::Debug for ShellyNew {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ShellyNew")
    }
}

impl ShellyNew {
    /// Finds the device on the home network with multicast DNS when the
    /// address it reports does not answer.
    pub fn on_the_home_network() -> Self {
        Self::with_finder(Arc::new(Mdns::new()))
    }

    pub fn with_finder(finder: Arc<dyn Finder>) -> Self {
        Self {
            finder,
            timing: Timing::default(),
            http_port: HTTP_PORT,
            loopback_ok: false,
            check: None,
        }
    }

    /// Tests and the mock: pretend devices on this machine's loopback, on
    /// `http_port`, a fixed physical check, short waits.
    #[cfg(any(test, feature = "mock"))]
    #[must_use]
    pub fn for_pretend_devices(mut self, http_port: u16, count: u8, now_after: Duration) -> Self {
        self.http_port = http_port;
        self.loopback_ok = true;
        self.check = Some((count, now_after));
        self.timing = Timing {
            scan: Duration::from_millis(200),
            find: Duration::from_millis(500),
            request: Duration::from_secs(2),
            join: Duration::from_secs(4),
        };
        self
    }
}

#[async_trait]
impl AccountProvider for ShellyNew {
    fn info(&self) -> AccountProviderInfo {
        AccountProviderInfo {
            id: PROVIDER_ID.to_owned(),
            name: "Shelly".to_owned(),
            summary: text(
                "A new Shelly device, still in its box",
                "Un dispositivo Shelly nuevo, aún en su caja",
            ),
            way: Some(AddWay::NewNearby),
        }
    }

    fn radio_filter(&self) -> Option<RadioFilter> {
        Some(RadioFilter {
            manufacturer_ids: vec![ALLTERCO],
            services: vec![RPC_SERVICE],
        })
    }

    async fn begin(
        &self,
        existing: Vec<DeviceConfig>,
    ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
        Ok(Box::new(NewFlow {
            radio: None,
            stage: Stage::Nearby,
            taken: existing
                .iter()
                .map(|device| device.id.to_string())
                .collect(),
            finder: Arc::clone(&self.finder),
            timing: self.timing,
            http_port: self.http_port,
            loopback_ok: self.loopback_ok,
            check: self.check,
            rpc: None,
            device: None,
            networks: Vec::new(),
            joins: 0,
            checks: 0,
            cloud_off: false,
        }))
    }
}

/// A task of the flow's, stopped when the flow lets it go.
struct Task<T>(JoinHandle<T>);

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl<T: Send + 'static> Task<T> {
    fn spawn(future: impl std::future::Future<Output = T> + Send + 'static) -> Self {
        Self(tokio::spawn(future))
    }

    fn done(&self) -> bool {
        self.0.is_finished()
    }

    /// Its result once [`Task::done`]; `None` if it was stopped or failed.
    async fn result(&mut self) -> Option<T> {
        (&mut self.0).await.ok()
    }
}

/// A device heard that may be it.
struct Candidate {
    advert: Advert,
    shown: String,
    /// Another advertisement nearby claims the same address.
    claimed_twice: bool,
}

/// What the flow knows of the device it is connected to.
struct Device {
    identity: Identity,
    watch: Watch,
}

/// The device found on the home network.
struct Reached {
    route: Route,
    info: DeviceInfo,
    status: Map<String, Value>,
    settings: Map<String, Value>,
}

/// The physical check in progress.
struct Physical {
    count: u8,
    now_at: Instant,
    task: Task<Option<Vec<Instant>>>,
    retried: bool,
}

enum Stage {
    Nearby,
    Looking(Task<Result<Vec<Advert>, RadioError>>),
    Pick(Vec<Candidate>),
    Checking(Task<Result<(BleRpc, Device), AddProblem>>),
    Physical(Physical),
    Label {
        error: bool,
    },
    Scanning(Task<Result<Value, BleError>>),
    Wifi {
        error: Option<WifiProblem>,
    },
    Joining {
        network: String,
        weak: bool,
        task: Task<Result<IpAddr, near::Joined>>,
    },
    Finding(Task<Option<Reached>>),
    Review(Reached),
    Stopped(AddProblem),
}

struct NewFlow {
    radio: Option<Arc<dyn NearbyRadio>>,
    stage: Stage,
    taken: BTreeSet<String>,
    finder: Arc<dyn Finder>,
    timing: Timing,
    http_port: u16,
    loopback_ok: bool,
    check: Option<(u8, Duration)>,
    rpc: Option<Arc<Mutex<BleRpc>>>,
    device: Option<Device>,
    networks: Vec<near::Heard>,
    joins: u8,
    checks: u8,
    cloud_off: bool,
}

/// The count and the moment of a physical check: 2 to 4 flips, "Now" 3 to
/// 6 seconds on, picked at random so nothing on the radio can guess them.
fn random_check() -> (u8, Duration) {
    let mut bytes = [0u8; 2];
    if getrandom::fill(&mut bytes).is_err() {
        bytes = [1, 1];
    }
    (
        2 + bytes[0] % 3,
        Duration::from_secs(3 + u64::from(bytes[1] % 4)),
    )
}

/// Whether an address a device reports is one the home may ask: on the
/// home network (private, link-local), never the internet.
fn on_home_network(ip: IpAddr, loopback_ok: bool) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            ip.is_private() || ip.is_link_local() || (loopback_ok && ip.is_loopback())
        }
        IpAddr::V6(_) => false,
    }
}

impl NewFlow {
    fn start_looking(&mut self) {
        let Some(radio) = self.radio.clone() else {
            self.stage = Stage::Nearby;
            return;
        };
        let listen = self.timing.scan;
        self.stage = Stage::Looking(Task::spawn(async move { radio.scan(listen).await }));
    }

    fn looked(&mut self, adverts: Vec<Advert>) {
        let mut locked = 0;
        let mut candidates: Vec<(Candidate, Option<[u8; 6]>)> = Vec::new();
        for advert in adverts {
            let Some((_, data)) = advert
                .manufacturer_data
                .iter()
                .find(|(id, _)| *id == ALLTERCO)
            else {
                continue;
            };
            let air = ShellyAdvert::read(data);
            if air.locked() {
                locked += 1;
                continue;
            }
            if !air.rpc_on() {
                continue;
            }
            let shown = match air.mac {
                Some(mac) => format!("Shelly {:02X}{:02X}", mac[4], mac[5]),
                None => "Shelly".to_owned(),
            };
            candidates.push((
                Candidate {
                    advert,
                    shown,
                    claimed_twice: false,
                },
                air.mac,
            ));
        }
        // Two that claim the same address: neither is trusted.
        for at in 0..candidates.len() {
            let mac = candidates[at].1;
            if mac.is_some() && candidates.iter().filter(|(_, other)| *other == mac).count() > 1 {
                candidates[at].0.claimed_twice = true;
            }
        }
        let mut candidates: Vec<Candidate> = candidates.into_iter().map(|(c, _)| c).collect();
        // Closest first, none left out: a real one in a metal box may be
        // faint while an impostor is loud.
        candidates.sort_by_key(|c| std::cmp::Reverse(c.advert.rssi));
        self.stage = match candidates.len() {
            0 if locked > 0 => Stage::Stopped(AddProblem::StoppedWaiting),
            0 => Stage::Stopped(AddProblem::NothingNear),
            _ => Stage::Pick(candidates),
        };
        if let Stage::Pick(candidates) = &self.stage
            && candidates.len() == 1
        {
            let id = candidates[0].advert.id.clone();
            self.chosen(&id);
        }
    }

    /// The person chose one (or there was only one): connect, and check
    /// who it is and how it is, before anything is sent to it.
    fn chosen(&mut self, id: &str) -> bool {
        let Stage::Pick(candidates) = &self.stage else {
            return false;
        };
        let Some(candidate) = candidates.iter().find(|c| c.advert.id == id) else {
            return false;
        };
        if candidate.claimed_twice {
            self.stage = Stage::Stopped(AddProblem::TwoClaim);
            return true;
        }
        let Some(radio) = self.radio.clone() else {
            self.stage = Stage::Nearby;
            return true;
        };
        let advert = candidate.advert.id.clone();
        self.stage = Stage::Checking(Task::spawn(async move { check(radio, advert).await }));
        true
    }

    fn start_physical(&mut self, retried: bool) {
        let (Some(rpc), Some(device)) = (self.rpc.clone(), self.device.as_ref()) else {
            self.stage = Stage::Stopped(AddProblem::NoRadio);
            return;
        };
        if device.watch == Watch::Label {
            self.stage = Stage::Label { error: retried };
            return;
        }
        let (count, now_after) = self.check.unwrap_or_else(random_check);
        let watch = device.watch;
        let now_at = Instant::now() + now_after;
        let ends = now_at + CHECK_WINDOW;
        let task = Task::spawn(async move {
            let mut changes = Vec::new();
            let mut last = None;
            loop {
                let reading = {
                    let mut rpc = rpc.lock().await;
                    near::sample(&mut rpc, watch).await.ok()?
                };
                let at = Instant::now();
                if last.is_some() && reading != last {
                    changes.push(at);
                }
                last = reading;
                let after = changes.iter().filter(|change| **change >= now_at).count();
                let quiet = changes
                    .last()
                    .is_some_and(|change| at >= *change + CHECK_QUIET);
                // A change before Now has already failed this try.
                let early = changes.iter().any(|change| *change < now_at);
                if early || at >= ends || (after >= usize::from(count) && quiet) {
                    return Some(changes);
                }
                tokio::time::sleep(CHECK_POLL).await;
            }
        });
        self.stage = Stage::Physical(Physical {
            count,
            now_at,
            task,
            retried,
        });
    }

    /// The check went well: what the device hears.
    fn start_scanning(&mut self) {
        let Some(rpc) = self.rpc.clone() else {
            self.stage = Stage::Stopped(AddProblem::NoRadio);
            return;
        };
        self.stage = Stage::Scanning(Task::spawn(async move {
            let mut rpc = rpc.lock().await;
            near::ask(&mut rpc, &Setup::WifiScan).await
        }));
    }

    /// Another try of the check, or the end of them.
    fn not_it(&mut self) {
        self.checks += 1;
        if self.checks >= MAX_TRIES {
            self.stage = Stage::Stopped(AddProblem::NoMatch);
        } else {
            self.start_physical(true);
        }
    }

    fn start_finding(&mut self, ip: IpAddr) {
        let Some(device) = self.device.as_ref() else {
            self.stage = Stage::Stopped(AddProblem::NotFoundOnNetwork);
            return;
        };
        let id = device.identity.id.clone();
        let (finder, timing, port, loopback_ok) = (
            Arc::clone(&self.finder),
            self.timing,
            self.http_port,
            self.loopback_ok,
        );
        self.stage = Stage::Finding(Task::spawn(async move {
            find(finder, timing, port, loopback_ok, ip, &id).await
        }));
    }

    /// Lets the device go: nothing more goes over the radio.
    async fn let_go(&mut self) {
        if let Some(rpc) = self.rpc.take()
            && let Ok(rpc) = Arc::try_unwrap(rpc)
        {
            rpc.into_inner().close().await;
        }
    }

    fn stop(&mut self, problem: AddProblem) {
        self.stage = Stage::Stopped(problem);
    }
}

/// Connects and checks the device before anything is sent to it: who it
/// is, that it is still waiting, what it is, and that it is as it left the
/// factory (steps 2 to 4).
async fn check(
    radio: Arc<dyn NearbyRadio>,
    advert: String,
) -> Result<(BleRpc, Device), AddProblem> {
    let link = radio.connect(&advert).await.map_err(lost)?;
    let mut rpc = BleRpc::new(link);
    let checked = async {
        let info = near::ask(&mut rpc, &Setup::GetDeviceInfo)
            .await
            .map_err(lost_ble)?;
        let identity = Identity::read(&info).ok_or(AddProblem::NotSupported)?;
        let wifi = if identity.provision.is_none() {
            Some(
                near::ask(&mut rpc, &Setup::WifiGetStatus)
                    .await
                    .map_err(lost_ble)?,
            )
        } else {
            None
        };
        identity.waiting(wifi.as_ref())?;
        let status = near::ask(&mut rpc, &Setup::GetStatus)
            .await
            .map_err(lost_ble)?;
        let status: Map<String, Value> = match status {
            Value::Object(status) => status,
            _ => return Err(AddProblem::NotSupported),
        };
        if model::components_of(&status).is_empty() {
            return Err(AddProblem::NotSupported);
        }
        let config = near::ask(&mut rpc, &Setup::GetConfig)
            .await
            .map_err(lost_ble)?;
        let found = near::read_found(&mut rpc, config).await.map_err(lost_ble)?;
        let changed = near::changed_from_factory(&found);
        if !changed.is_empty() {
            tracing::info!(
                ?changed,
                "a new Shelly device is not as it left the factory"
            );
            return Err(AddProblem::Changed);
        }
        let plug = identity
            .app
            .as_deref()
            .is_some_and(|app| app.to_ascii_lowercase().contains("plug"));
        let watch = Watch::of(&status, plug);
        Ok(Device { identity, watch })
    };
    match checked.await {
        Ok(device) => Ok((rpc, device)),
        Err(problem) => {
            rpc.close().await;
            Err(problem)
        }
    }
}

fn lost(error: RadioError) -> AddProblem {
    match error {
        RadioError::Gone => AddProblem::NoRadio,
        _ => AddProblem::OutOfReach,
    }
}

fn lost_ble(error: BleError) -> AddProblem {
    match error {
        BleError::Radio(error) => lost(error),
        _ => AddProblem::OutOfReach,
    }
}

/// Finds the device on the home network (step 9): at the address it
/// reported, if that is on the home network, else among the devices that
/// announce themselves; it must answer with the id seen over the radio.
async fn find(
    finder: Arc<dyn Finder>,
    timing: Timing,
    port: u16,
    loopback_ok: bool,
    reported: IpAddr,
    id: &str,
) -> Option<Reached> {
    let http = Http::new(timing.request, None, crate::source_name()).ok()?;
    let meet_at = |address: Address| {
        let http = &http;
        async move {
            let (route, info) = account::meet(http, address, None, timing.request).await?;
            (info.id == id).then_some((route, info))
        }
    };
    let mut met = None;
    if on_home_network(reported, loopback_ok)
        && let IpAddr::V4(ip) = reported
    {
        met = meet_at(Address::from_ip(ip, port)).await;
    }
    if met.is_none() {
        for heard in finder.find(timing.find).await {
            if let Some(found) = meet_at(heard.address()).await {
                met = Some(found);
                break;
            }
        }
    }
    let (route, info) = met?;
    let (status, settings, _) = account::read(&route, &info.id, None, timing.request)
        .await
        .ok()?;
    Some(Reached {
        route,
        info,
        status,
        settings,
    })
}

#[async_trait]
impl AccountFlow for NewFlow {
    #[allow(clippy::too_many_lines)]
    async fn step(&mut self) -> FlowStep {
        loop {
            match &mut self.stage {
                Stage::Nearby => {
                    if self.radio.is_some() {
                        self.start_looking();
                        continue;
                    }
                    return FlowStep::Nearby {
                        title: text("Get it ready", "Prepáralo"),
                        help: vec![
                            text(
                                "1. Wire it as its instructions say. 2. Switch the power on. 3. Stand next to it with this phone.",
                                "1. Conéctalo como dicen sus instrucciones. 2. Da la corriente. 3. Ponte a su lado con este móvil.",
                            ),
                            text(
                                "It waits about 15 minutes after the power comes on. If it takes longer, switch the power off and on again.",
                                "Espera unos 15 minutos desde que le llega la corriente. Si tardas más, quita la corriente y vuelve a darla.",
                            ),
                        ],
                    };
                }
                Stage::Looking(task) => {
                    if !task.done() {
                        return FlowStep::Working {
                            title: text("Looking near you…", "Buscando cerca de ti…"),
                        };
                    }
                    match task.result().await {
                        Some(Ok(adverts)) => self.looked(adverts),
                        Some(Err(RadioError::Gone)) => {
                            self.radio = None;
                            self.stage = Stage::Nearby;
                        }
                        _ => self.stop(AddProblem::NothingNear),
                    }
                }
                Stage::Pick(candidates) => {
                    return FlowStep::Pick {
                        title: text("Which one is it?", "¿Cuál es?"),
                        help: vec![text(
                            "The closest one is first.",
                            "El más cercano sale primero.",
                        )],
                        options: candidates
                            .iter()
                            .map(|candidate| FoundThing {
                                id: candidate.advert.id.clone(),
                                name: candidate.shown.clone(),
                                kind: EndpointType::Switch,
                                status: FoundStatus::Ready,
                                note: None,
                            })
                            .collect(),
                    };
                }
                Stage::Checking(task) => {
                    if !task.done() {
                        return FlowStep::Working {
                            title: text("Checking it…", "Comprobándolo…"),
                        };
                    }
                    match task.result().await {
                        Some(Ok((rpc, device))) => {
                            self.rpc = Some(Arc::new(Mutex::new(rpc)));
                            self.device = Some(device);
                            self.start_physical(false);
                        }
                        Some(Err(problem)) => self.stop(problem),
                        None => self.stop(AddProblem::OutOfReach),
                    }
                }
                Stage::Physical(physical) => {
                    if physical.task.done() {
                        let (count, now_at) = (physical.count, physical.now_at);
                        match physical.task.result().await {
                            Some(Some(changes)) => {
                                let before = changes.iter().filter(|c| **c < now_at).count();
                                let after = changes.len() - before;
                                if before == 0 && after == usize::from(count) {
                                    self.start_scanning();
                                } else {
                                    self.not_it();
                                }
                            }
                            _ => self.stop(AddProblem::OutOfReach),
                        }
                        continue;
                    }
                    let instruction = match self.device.as_ref().map(|d| d.watch) {
                        Some(Watch::Output(_)) => text(
                            &format!(
                                "When the screen says Now, press the button on it {} times.",
                                physical.count
                            ),
                            &format!(
                                "Cuando la pantalla diga Ya, pulsa {} veces el botón que tiene.",
                                physical.count
                            ),
                        ),
                        _ => text(
                            &format!(
                                "When the screen says Now, flip the wall switch you wired to it {} times, slowly.",
                                physical.count
                            ),
                            &format!(
                                "Cuando la pantalla diga Ya, acciona {} veces, despacio, el interruptor de pared que le has conectado.",
                                physical.count
                            ),
                        ),
                    };
                    let mut help = Vec::new();
                    if physical.retried {
                        help.push(text(
                            "That didn't match. Try again: wait for Now.",
                            "No ha coincidido. Prueba otra vez: espera a que diga Ya.",
                        ));
                    }
                    help.push(instruction);
                    return FlowStep::Wait {
                        title: text("Is this the one?", "¿Es este?"),
                        help,
                        now_after: physical.now_at.checked_duration_since(Instant::now()),
                        skip: None,
                    };
                }
                Stage::Label { error } => {
                    return FlowStep::Ask {
                        title: text(
                            "Type the last 4 characters of the code on it.",
                            "Escribe los 4 últimos caracteres del código que lleva.",
                        ),
                        help: Vec::new(),
                        input: AccountInput {
                            kind: AccountInputKind::Code,
                            label: text("Code", "Código"),
                            max_chars: 4,
                            skip: None,
                        },
                        error: error.then_some(AccountFailure::WrongAnswer),
                    };
                }
                Stage::Scanning(task) => {
                    if !task.done() {
                        return FlowStep::Working {
                            title: text("That's the one.", "Es este."),
                        };
                    }
                    match task.result().await {
                        Some(Ok(scan)) => {
                            self.networks = near::networks(&scan);
                            self.stage = Stage::Wifi { error: None };
                        }
                        Some(Err(BleError::Radio(RadioError::Gone))) => {
                            self.stop(AddProblem::NoRadio)
                        }
                        _ => self.stop(AddProblem::OutOfReach),
                    }
                }
                Stage::Wifi { error } => {
                    return FlowStep::Wifi {
                        networks: self
                            .networks
                            .iter()
                            .map(|heard| heard.seen.clone())
                            .collect(),
                        error: *error,
                    };
                }
                Stage::Joining {
                    network,
                    weak,
                    task,
                } => {
                    if !task.done() {
                        return FlowStep::Working {
                            title: text(
                                &format!("Connecting it to {network}…"),
                                &format!("Conectándolo a {network}…"),
                            ),
                        };
                    }
                    let weak = *weak;
                    match task.result().await {
                        Some(Ok(ip)) => {
                            self.let_go().await;
                            self.start_finding(ip);
                        }
                        Some(Err(near::Joined::NotJoined)) => {
                            if self.joins >= MAX_TRIES {
                                self.stop(AddProblem::WifiFailed);
                            } else {
                                self.stage = Stage::Wifi {
                                    error: Some(near::Joined::NotJoined.problem(weak)),
                                };
                            }
                        }
                        Some(Err(near::Joined::Radio(BleError::Radio(RadioError::Gone)))) => {
                            self.stop(AddProblem::NoRadio);
                        }
                        _ => self.stop(AddProblem::OutOfReach),
                    }
                }
                Stage::Finding(task) => {
                    if !task.done() {
                        return FlowStep::Working {
                            title: text("Getting it ready…", "Preparándolo…"),
                        };
                    }
                    match task.result().await.flatten() {
                        Some(reached) => self.stage = Stage::Review(reached),
                        None => self.stop(AddProblem::NotFoundOnNetwork),
                    }
                }
                Stage::Review(reached) => {
                    let components = model::components_of(&reached.status);
                    return FlowStep::Review {
                        found: vec![FoundThing {
                            id: THE_DEVICE.to_owned(),
                            name: account::device_name(&reached.info, &reached.settings),
                            kind: account::kind_of(&components, &reached.info),
                            status: FoundStatus::Ready,
                            note: None,
                        }],
                    };
                }
                Stage::Stopped(problem) => {
                    return FlowStep::Stopped {
                        reason: *problem,
                        help: Vec::new(),
                    };
                }
            }
        }
    }

    async fn answer(&mut self, value: &str) -> Result<(), AccountFailure> {
        let Stage::Label { .. } = self.stage else {
            return Err(AccountFailure::Other);
        };
        let expected = self
            .device
            .as_ref()
            .and_then(|device| device.identity.label_tail());
        let typed: String = value.trim().to_ascii_uppercase();
        if expected.is_some_and(|expected| typed == expected) {
            self.start_scanning();
            return Ok(());
        }
        self.checks += 1;
        if self.checks >= MAX_TRIES {
            self.stage = Stage::Stopped(AddProblem::NoMatch);
            return Ok(());
        }
        self.stage = Stage::Label { error: true };
        Err(AccountFailure::WrongAnswer)
    }

    async fn pick(&mut self, id: &str) -> Result<(), AccountFailure> {
        if self.chosen(id) {
            Ok(())
        } else {
            Err(AccountFailure::Other)
        }
    }

    async fn wifi(&mut self, credentials: WifiCredentials) -> Result<(), AccountFailure> {
        if !matches!(self.stage, Stage::Wifi { .. }) {
            return Err(AccountFailure::Other);
        }
        let heard = self
            .networks
            .iter()
            .find(|heard| heard.seen.name.as_deref() == Some(credentials.network.as_str()));
        let security = heard.map_or(WifiSecurity::Unknown, |heard| heard.seen.security);
        let weak =
            heard.is_some_and(|heard| heard.seen.signal == vesta_core::account::Signal::Weak);
        let problem = match security {
            WifiSecurity::NeedsUser | WifiSecurity::Old => Some(WifiProblem::CannotUse),
            WifiSecurity::Protected if credentials.password.is_none() => {
                Some(WifiProblem::PasswordNeeded)
            }
            _ => None,
        };
        if let Some(problem) = problem {
            self.stage = Stage::Wifi {
                error: Some(problem),
            };
            return Ok(());
        }
        let Some(rpc) = self.rpc.clone() else {
            self.stage = Stage::Stopped(AddProblem::NoRadio);
            return Ok(());
        };
        self.joins += 1;
        let cloud_off = !self.cloud_off;
        self.cloud_off = true;
        let network = credentials.network.clone();
        let wait = self.timing.join;
        let task = Task::spawn(async move {
            let mut rpc = rpc.lock().await;
            // Off before it can reach the internet (decision 5).
            if cloud_off {
                near::ask(&mut rpc, &Setup::CloudOff)
                    .await
                    .map_err(near::Joined::Radio)?;
            }
            let WifiCredentials { network, password } = credentials;
            let pass = password.as_ref().map(|password| password.expose());
            near::join(&mut rpc, &network, pass, wait).await
        });
        self.stage = Stage::Joining {
            network,
            weak,
            task,
        };
        Ok(())
    }

    async fn finish(&mut self, chosen: &[String]) -> Result<Vec<DeviceConfig>, AccountFailure> {
        let Stage::Review(reached) = &self.stage else {
            return Err(AccountFailure::Other);
        };
        if chosen != [THE_DEVICE] {
            return Err(AccountFailure::NothingFound);
        }
        let name = account::device_name(&reached.info, &reached.settings);
        let id = free_id(&name, &self.taken).ok_or(AccountFailure::Other)?;
        let components = model::components_of(&reached.status);
        account::entry(
            &id,
            &name,
            &reached.route,
            &reached.info,
            components,
            &reached.settings,
            None,
        )
        .map(|entry| vec![entry])
        .ok_or(AccountFailure::Other)
    }

    fn attach_radio(&mut self, radio: Arc<dyn NearbyRadio>) {
        self.radio = Some(radio);
    }

    fn radio_gone(&mut self) {
        self.radio = None;
        self.stage = match std::mem::replace(&mut self.stage, Stage::Nearby) {
            // Nothing connected yet: wait for a radio again.
            Stage::Nearby | Stage::Looking(_) | Stage::Pick(_) => Stage::Nearby,
            // On the home network now: no radio needed.
            stage @ (Stage::Finding(_) | Stage::Review(_) | Stage::Stopped(_)) => stage,
            _ => Stage::Stopped(AddProblem::NoRadio),
        };
    }

    async fn cancel(&mut self) {
        self.stage = Stage::Stopped(AddProblem::NoRadio);
        self.let_go().await;
    }
}
