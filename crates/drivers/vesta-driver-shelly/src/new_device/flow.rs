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
//! Before the Wi-Fi password is sent, the device must:
//! - say who it is consistently: an id that ends with its address, the
//!   address its advertisement gave, and no other advertisement nearby
//!   claiming that address, both when it is chosen and again just before
//!   the password;
//! - be waiting to be set up, not be in the home already, and be as it
//!   left the factory;
//! - pass the physical check: the flips come after a "Now" picked at
//!   random, the first within [`Timing::first_flip`], exactly the count
//!   picked at random, and the device is read at the same pace until a
//!   fixed end whatever it does, so nothing on the radio tells it when
//!   "Now" was or whether its count was right.
//!
//! The words are the design's (section 5, "On the phone, step by step").

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use vesta_core::account::{
    AddProblem, AddWay, Advert, FlowStep, NearbyRadio, RadioError, RadioFilter, Signal,
    WifiCredentials, WifiProblem, WifiSecurity,
};
use vesta_core::{
    AccountFailure, AccountFlow, AccountInput, AccountInputKind, AccountProvider,
    AccountProviderInfo, DeviceConfig, DeviceId, EndpointType, FoundStatus, FoundThing,
    LocalizedText, async_trait,
};

use super::air::{ALLTERCO, ShellyAdvert};
use super::gatt::{BleError, BleRpc, RPC_SERVICE};
use super::near::{self, Identity, Watch};
use super::protect::{self, Protect};
use super::setup::Setup;
use crate::account::{self, free_id};
use crate::config::{Address, Route, ShellyConfig};
use crate::discovery::{DeviceInfo, Finder, Mdns};
use crate::http::Http;
use crate::model;

pub const PROVIDER_ID: &str = "shelly_new";
/// The thing the last list offers.
const THE_DEVICE: &str = "device";
/// Tries of the physical check, and of the Wi-Fi password (the Hub counts
/// those too).
const MAX_TRIES: u8 = 3;
/// How often the check reads the device: the same from start to end.
const CHECK_POLL: Duration = Duration::from_millis(250);
/// The port of a device's own page and RPC on the home network.
const HTTP_PORT: u16 = 80;
/// Devices announced on the home network asked at most, when the one set
/// up is not at the address it reported.
const MAX_ASKED: usize = 16;

fn text(en: &str, es: &str) -> LocalizedText {
    LocalizedText::new(en, es)
}

#[derive(Debug, Clone, Copy)]
struct Timing {
    scan: Duration,
    /// The scan again just before the password.
    rescan: Duration,
    find: Duration,
    request: Duration,
    join: Duration,
    /// From "Now", how long the flips are counted; the check reads the
    /// device until then whatever happens.
    window: Duration,
    /// From "Now", by when the first flip must come.
    first_flip: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            scan: Duration::from_secs(5),
            rescan: Duration::from_secs(2),
            find: Duration::from_secs(20),
            request: Duration::from_secs(5),
            join: near::JOIN_WAIT,
            window: Duration::from_secs(15),
            first_flip: Duration::from_secs(2),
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
            rescan: Duration::from_millis(200),
            find: Duration::from_millis(500),
            request: Duration::from_secs(2),
            join: Duration::from_secs(4),
            window: Duration::from_secs(4),
            first_flip: Duration::from_secs(2),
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
        let in_home = existing
            .iter()
            .filter(|device| device.driver == crate::DRIVER)
            .filter_map(|device| {
                let config = ShellyConfig::from_value(&device.config).ok()?;
                Some((config.device_id.clone()?, (device.id.clone(), config)))
            })
            .collect();
        Ok(Box::new(NewFlow {
            radio: None,
            stage: Stage::Nearby,
            taken: existing
                .iter()
                .map(|device| device.id.to_string())
                .collect(),
            in_home,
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
            saving: None,
        }))
    }
}

/// A task of the flow's, stopped when the flow lets it go. Its result is
/// taken once; asked again (a request cut off halfway), there is none.
struct Task<T>(Option<JoinHandle<T>>);

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        if let Some(handle) = &self.0 {
            handle.abort();
        }
    }
}

impl<T: Send + 'static> Task<T> {
    fn spawn(future: impl std::future::Future<Output = T> + Send + 'static) -> Self {
        Self(Some(tokio::spawn(future)))
    }

    fn done(&self) -> bool {
        self.0.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Its result once [`Task::done`]; `None` if it was stopped, failed or
    /// already taken.
    async fn result(&mut self) -> Option<T> {
        self.0.take()?.await.ok()
    }
}

/// A device heard that may be it.
struct Candidate {
    advert: Advert,
    mac: Option<[u8; 6]>,
    shown: String,
    /// Another advertisement nearby claims the same address.
    claimed_twice: bool,
}

/// What the flow knows of the device it is connected to.
struct Device {
    identity: Identity,
    /// Its address, as its id, its answer and its advertisement agree.
    mac: [u8; 6],
    /// The advertisement it was chosen by.
    advert: String,
    watch: Watch,
    /// The home's earlier entry for it: reset and set up again.
    replaces: Option<DeviceId>,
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

/// How joining ended.
enum JoinEnd {
    Joined(IpAddr),
    Failed(near::Joined),
    /// Just before the password, something else nearby claimed its address.
    TwoClaim,
    /// Its cloud did not stay off.
    CloudOn,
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
        task: Task<JoinEnd>,
    },
    Finding(Task<Option<Reached>>),
    Review(Reached),
    Stopped(AddProblem),
}

struct NewFlow {
    radio: Option<Arc<dyn NearbyRadio>>,
    stage: Stage,
    /// The home's device ids (for the new one's), and its Shelly devices
    /// by their own id.
    taken: BTreeSet<String>,
    in_home: BTreeMap<String, (DeviceId, ShellyConfig)>,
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
    /// The entry handed over, as it asked to be saved, for the work after.
    saving: Option<(DeviceId, ShellyConfig)>,
}

/// The count and the moment of a physical check: 2 to 5 flips, "Now"
/// anywhere from 3 to 11 seconds on, picked at random so nothing on the
/// radio can guess them. `None` without randomness: no check is made up.
fn random_check() -> Option<(u8, Duration)> {
    let mut bytes = [0u8; 3];
    getrandom::fill(&mut bytes).ok()?;
    let count = 2 + bytes[0] % 4;
    let millis = 3_000 + u64::from(u16::from_le_bytes([bytes[1], bytes[2]])) % 8_001;
    Some((count, Duration::from_millis(millis)))
}

/// A password for a device, made by the home: 32 random bytes, as text.
/// Nobody ever sees it (decision 4). `None` without randomness.
fn new_password() -> Option<crate::config::Password> {
    use base64::Engine;
    let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *bytes).ok()?;
    Some(crate::config::Password::new(
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes.as_slice()),
    ))
}

/// Whether an address is one the home may ask: on the home network
/// (private, link-local), never the internet.
fn on_home_network(ip: IpAddr, loopback_ok: bool) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            ip.is_private() || ip.is_link_local() || (loopback_ok && ip.is_loopback())
        }
        IpAddr::V6(_) => false,
    }
}

/// Whether two addresses end alike: the part the label shows.
fn same_tail(a: [u8; 6], b: [u8; 6]) -> bool {
    a[4..] == b[4..]
}

/// The address an advertisement claims, if it carries Shelly's block.
fn advertised_mac(advert: &Advert) -> Option<[u8; 6]> {
    advert
        .manufacturer_data
        .iter()
        .find(|(id, _)| *id == ALLTERCO)
        .and_then(|(_, data)| ShellyAdvert::read(data).mac)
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
        let mut candidates: Vec<Candidate> = Vec::new();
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
            candidates.push(Candidate {
                advert,
                mac: air.mac,
                shown,
                claimed_twice: false,
            });
        }
        // Two that claim the same address, or only its last two bytes (all
        // the label shows): neither is trusted.
        let macs: Vec<[u8; 6]> = candidates.iter().filter_map(|c| c.mac).collect();
        for candidate in &mut candidates {
            candidate.claimed_twice = candidate.mac.is_some_and(|mine| {
                macs.iter().filter(|other| same_tail(**other, mine)).count() > 1
            });
        }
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
            self.stop(AddProblem::TwoClaim);
            return true;
        }
        let Some(radio) = self.radio.clone() else {
            self.stage = Stage::Nearby;
            return true;
        };
        let others: Vec<[u8; 6]> = candidates
            .iter()
            .filter(|other| other.advert.id != candidate.advert.id)
            .filter_map(|other| other.mac)
            .collect();
        let chosen = Chosen {
            advert: candidate.advert.id.clone(),
            mac: candidate.mac,
            others,
            in_home: self.in_home.clone(),
            request: self.timing.request,
        };
        self.stage = Stage::Checking(Task::spawn(async move { check(radio, chosen).await }));
        true
    }

    fn start_physical(&mut self, retried: bool) {
        let (Some(rpc), Some(device)) = (self.rpc.clone(), self.device.as_ref()) else {
            self.stop(AddProblem::NoRadio);
            return;
        };
        if device.watch == Watch::Label {
            self.stage = Stage::Label { error: retried };
            return;
        }
        let Some((count, now_after)) = self.check.or_else(random_check) else {
            self.stop(AddProblem::NoMatch);
            return;
        };
        let watch = device.watch;
        let now_at = Instant::now() + now_after;
        let ends = now_at + self.timing.window;
        // The same reading at the same pace until the end, whatever it
        // sees: nothing on the radio says when "Now" is or how it went.
        let task = Task::spawn(async move {
            let mut changes = Vec::new();
            let mut last = None;
            loop {
                // When it was asked: the reading's way back through the
                // phone is not the person's delay.
                let at = Instant::now();
                let reading = {
                    let mut rpc = rpc.lock().await;
                    near::sample(&mut rpc, watch).await.ok()?
                };
                if last.is_some() && reading != last {
                    changes.push(at);
                }
                last = reading;
                if at >= ends {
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

    /// Whether the flips seen are the person's: none before "Now", the
    /// first soon after it, and exactly the count.
    fn passed(&self, changes: &[Instant], count: u8, now_at: Instant) -> bool {
        changes.iter().all(|change| *change >= now_at)
            && changes
                .first()
                .is_some_and(|first| *first <= now_at + self.timing.first_flip)
            && changes.len() == usize::from(count)
    }

    /// The check went well: what the device hears.
    fn start_scanning(&mut self) {
        let Some(rpc) = self.rpc.clone() else {
            self.stop(AddProblem::NoRadio);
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
            self.stop(AddProblem::NoMatch);
        } else {
            self.start_physical(true);
        }
    }

    fn start_finding(&mut self, ip: IpAddr) {
        let Some(device) = self.device.as_ref() else {
            self.stop(AddProblem::NotFoundOnNetwork);
            return;
        };
        let wanted = Wanted {
            id: device.identity.id.clone(),
            mac: device.mac,
        };
        let (finder, timing, port, loopback_ok) = (
            Arc::clone(&self.finder),
            self.timing,
            self.http_port,
            self.loopback_ok,
        );
        self.stage = Stage::Finding(Task::spawn(async move {
            find(finder, timing, port, loopback_ok, ip, wanted).await
        }));
    }

    /// Lets the device go: nothing more goes over the radio. Waits, in a
    /// task of its own, for whatever still reads it to stop.
    fn release(&mut self) {
        if let Some(rpc) = self.rpc.take()
            && tokio::runtime::Handle::try_current().is_ok()
        {
            tokio::spawn(async move {
                rpc.lock().await.shut().await;
            });
        }
    }

    fn stop(&mut self, problem: AddProblem) {
        self.stage = Stage::Stopped(problem);
        self.release();
    }
}

/// The advertisement chosen, and what else was heard.
struct Chosen {
    advert: String,
    mac: Option<[u8; 6]>,
    /// The addresses other advertisements claimed.
    others: Vec<[u8; 6]>,
    /// The Shelly devices already in the home.
    in_home: BTreeMap<String, (DeviceId, ShellyConfig)>,
    request: Duration,
}

/// Connects and checks the device before anything is sent to it: who it
/// is, that it is still waiting and not in the home already, what it is,
/// and that it is as it left the factory (steps 2 to 4).
async fn check(
    radio: Arc<dyn NearbyRadio>,
    chosen: Chosen,
) -> Result<(BleRpc, Device), AddProblem> {
    let link = radio.connect(&chosen.advert).await.map_err(lost)?;
    let mut rpc = BleRpc::new(link);
    let checked = async {
        let info = near::ask(&mut rpc, &Setup::GetDeviceInfo)
            .await
            .map_err(lost_ble)?;
        let identity = Identity::read(&info).ok_or(AddProblem::NotSupported)?;
        // Its id, its answer and its advertisement must agree. Whether a
        // real device's advertisement carries the same address it reports
        // is not verified: if not, it stops here, not as "two claim it".
        if !identity.consistent(chosen.mac) {
            return Err(AddProblem::NotSupported);
        }
        let mac = identity.mac_bytes().ok_or(AddProblem::NotSupported)?;
        if chosen.others.iter().any(|other| same_tail(*other, mac)) {
            return Err(AddProblem::TwoClaim);
        }
        // One the home has already: set up again only once reset. If its
        // entry's device still answers to the home's password, this is not
        // it (and is never told the Wi-Fi).
        let replaces = match chosen.in_home.get(&identity.id) {
            Some((entry, config)) => {
                if protect::still_answers(config, chosen.request).await {
                    return Err(AddProblem::AlreadySetUp);
                }
                Some(entry.clone())
            }
            None => None,
        };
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
        let watch =
            Watch::for_model(identity.app.as_deref(), &status).ok_or(AddProblem::NotSupported)?;
        if watch == Watch::Label && chosen.mac.is_none() {
            // The label proves something only against an address heard
            // over the air: without one, a device could claim any.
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
        Ok(Device {
            identity,
            mac,
            advert: chosen.advert.clone(),
            watch,
            replaces,
        })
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

/// The device being looked for on the home network.
struct Wanted {
    id: String,
    mac: [u8; 6],
}

/// Finds the device on the home network (step 9): at the address it
/// reported if that is on the home network, else among the devices that
/// announce themselves there. It must answer with the id and address seen
/// over the radio, no password, and a set-up just done (`confirmed`; no
/// state at all on older firmware): never a device already set up.
async fn find(
    finder: Arc<dyn Finder>,
    timing: Timing,
    port: u16,
    loopback_ok: bool,
    reported: IpAddr,
    wanted: Wanted,
) -> Option<Reached> {
    let http = Http::new(timing.request, None, crate::source_name()).ok()?;
    let mac: String = wanted.mac.iter().map(|b| format!("{b:02X}")).collect();
    let fits = |info: &DeviceInfo| {
        info.id == wanted.id
            && info
                .mac
                .as_deref()
                .is_some_and(|reported| reported.eq_ignore_ascii_case(&mac))
            && !info.auth_en
            && matches!(info.provision.as_deref(), None | Some("confirmed"))
    };
    let reach = |address: Address| {
        let (http, fits) = (&http, &fits);
        async move {
            let (route, info) = account::meet(http, address, None, timing.request).await?;
            if !fits(&info) {
                return None;
            }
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
    };
    // Where it says it is, first: no need to listen when it is there.
    if on_home_network(reported, loopback_ok)
        && let IpAddr::V4(ip) = reported
        && let Some(reached) = reach(Address::from_ip(ip, port)).await
    {
        return Some(reached);
    }
    let announced = finder.find(timing.find).await;
    for heard in announced
        .into_iter()
        .filter(|heard| on_home_network(IpAddr::V4(heard.ip), loopback_ok))
        .take(MAX_ASKED)
    {
        if let Some(reached) = reach(heard.address()).await {
            return Some(reached);
        }
    }
    None
}

/// Gives the device the home's Wi-Fi: first, nothing else nearby may claim
/// its address now; its cloud off (and read back) the first time; then the
/// network and its password.
async fn join(
    radio: Option<Arc<dyn NearbyRadio>>,
    rescan: Duration,
    rpc: Arc<Mutex<BleRpc>>,
    device: (String, [u8; 6]),
    cloud_off: bool,
    credentials: WifiCredentials,
    wait: Duration,
) -> JoinEnd {
    let (advert, mac) = device;
    let Some(radio) = radio else {
        return JoinEnd::Failed(near::Joined::Radio(BleError::Radio(RadioError::Gone)));
    };
    match radio.scan(rescan).await {
        Ok(adverts) => {
            let claimed = adverts.iter().any(|other| {
                other.id != advert
                    && advertised_mac(other).is_some_and(|theirs| same_tail(theirs, mac))
            });
            if claimed {
                return JoinEnd::TwoClaim;
            }
        }
        Err(error) => return JoinEnd::Failed(near::Joined::Radio(BleError::Radio(error))),
    }
    let mut rpc = rpc.lock().await;
    if cloud_off {
        // Off before it can reach the internet (decision 5), and read back.
        if let Err(error) = near::ask(&mut rpc, &Setup::CloudOff).await {
            return JoinEnd::Failed(near::Joined::Radio(error));
        }
        match near::ask(&mut rpc, &Setup::GetConfig).await {
            Ok(config)
                if config.pointer("/cloud/enable").and_then(Value::as_bool) == Some(false) => {}
            Ok(_) => return JoinEnd::CloudOn,
            Err(error) => return JoinEnd::Failed(near::Joined::Radio(error)),
        }
    }
    let WifiCredentials { network, password } = credentials;
    let pass = password.as_ref().map(|password| password.expose());
    match near::join(&mut rpc, &network, pass, wait).await {
        Ok(ip) => JoinEnd::Joined(ip),
        Err(failed) => JoinEnd::Failed(failed),
    }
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
                                if self.passed(&changes, count, now_at) {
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
                        Some(JoinEnd::Joined(ip)) => {
                            self.release();
                            self.start_finding(ip);
                        }
                        Some(JoinEnd::Failed(near::Joined::NotJoined)) => {
                            if self.joins >= MAX_TRIES {
                                self.stop(AddProblem::WifiFailed);
                            } else {
                                self.stage = Stage::Wifi {
                                    error: Some(near::Joined::NotJoined.problem(weak)),
                                };
                            }
                        }
                        Some(JoinEnd::TwoClaim) => self.stop(AddProblem::TwoClaim),
                        Some(JoinEnd::CloudOn) => self.stop(AddProblem::Changed),
                        Some(JoinEnd::Failed(near::Joined::Radio(BleError::Radio(
                            RadioError::Gone,
                        )))) => {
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
            self.stop(AddProblem::NoMatch);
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
        let weak = heard.is_some_and(|heard| heard.seen.signal == Signal::Weak);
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
        let (Some(rpc), Some(device)) = (self.rpc.clone(), self.device.as_ref()) else {
            self.stop(AddProblem::NoRadio);
            return Ok(());
        };
        self.joins += 1;
        let cloud_off = !self.cloud_off;
        self.cloud_off = true;
        let network = credentials.network.clone();
        let task = Task::spawn(join(
            self.radio.clone(),
            self.timing.rescan,
            rpc,
            (device.advert.clone(), device.mac),
            cloud_off,
            credentials,
            self.timing.join,
        ));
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
        // Saved first, with a password the home makes and nobody sees,
        // marked until the device has it (step 11).
        let password = new_password().ok_or(AccountFailure::Other)?;
        let mut entry = account::entry(
            &id,
            &name,
            &reached.route,
            &reached.info,
            components,
            &reached.settings,
            Some(password),
        )
        .ok_or(AccountFailure::Other)?;
        let mut config =
            ShellyConfig::from_value(&entry.config).map_err(|_| AccountFailure::Other)?;
        config.protection_pending = true;
        entry.config = serde_json::to_value(&config).map_err(|_| AccountFailure::Other)?;
        self.saving = Some((id, config));
        Ok(vec![entry])
    }

    async fn saved(
        &mut self,
        added: &[vesta_core::account::AddedDevice],
    ) -> Option<Box<dyn vesta_core::account::AfterSaving>> {
        let (asked, config) = self.saving.take()?;
        let device = self.device.as_ref()?;
        let entry = added.iter().find(|added| added.asked == asked)?.id.clone();
        Some(Box::new(Protect {
            entry,
            config,
            shelly_id: device.identity.id.clone(),
            replaces: device.replaces.clone(),
            request: self.timing.request,
        }))
    }

    fn attach_radio(&mut self, radio: Arc<dyn NearbyRadio>) {
        self.radio = Some(radio);
    }

    fn radio_gone(&mut self) {
        self.radio = None;
        match std::mem::replace(&mut self.stage, Stage::Nearby) {
            // Nothing connected yet: wait for a radio again.
            Stage::Nearby | Stage::Looking(_) | Stage::Pick(_) => {}
            // On the home network now: no radio needed.
            stage @ (Stage::Finding(_) | Stage::Review(_) | Stage::Stopped(_)) => {
                self.stage = stage
            }
            _ => self.stop(AddProblem::NoRadio),
        }
    }

    async fn cancel(&mut self) {
        self.stop(AddProblem::NoRadio);
    }
}
