//! The home's Matter controller (`matter.md`, sections 2, 3 and 9): one per
//! home, shared by every Matter device's driver, on a thread of its own.
//!
//! rs-matter runs on its own executor (`async-io` sockets, `embassy-time`
//! timers), not on tokio: the controller's thread runs it with
//! `futures_lite::block_on`, and the Hub's side talks to it through a
//! channel ([`MatterController`]'s methods are ordinary async functions any
//! runtime can await).
//!
//! On that thread:
//! - the Hub's own node, initialised with the home's fabric. It opens no
//!   commissioning window, has no passcode a person could use (a random one,
//!   never shown, for a window it never opens) and no attestation
//!   credentials, announces nothing (no mDNS responder runs), and serves
//!   nothing: its fabric's access list is empty, so no node, the Hub's own
//!   included, can read or change anything on it. Devices reach it only to
//!   send the reports of subscriptions it made;
//! - one UDP socket ([`ControllerOptions`]), every message on it encrypted
//!   and authenticated by PASE or CASE. It listens on every interface, and
//!   takes datagrams only from addresses of the home network (loopback,
//!   link-local, IPv6 unique local, private IPv4) or from a device's known
//!   address: nothing from the internet reaches the stack's parsers;
//! - the requests: read, invoke, subscribe, describe, remove, run
//!   concurrently;
//! - finding a device: the stack asks where a node is, and the controller
//!   answers with the address the driver knows (its config, or where it was
//!   added). Looking it up on the home network (mDNS) is step 3 of the plan.
//!
//! The thread is supervised: if the stack stops by itself (a socket error,
//! a panic), it is started again with a growing delay, from the same
//! fabric.
//!
//! Nothing here is shown to a person: errors reach the screens as the Hub's
//! own codes (`offline`, `timeout`, `rejected`, `device`). rs-matter logs
//! through the `log` crate, which nothing in VESTA forwards (no bridge to
//! `tracing` is installed): if one is ever added, it must keep `rs_matter*`
//! at `info`, since the stack logs packets at `trace`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::num::NonZeroU8;
use std::path::Path;
use std::pin::pin;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use futures_util::stream::{FuturesUnordered, StreamExt};
use rs_matter::basic_info::BasicInfoConfig;
use rs_matter::crypto::{CanonPkcPublicKeyRef, CanonPkcSecretKeyRef, Crypto, default_crypto};
use rs_matter::dm::clusters::decl::color_control::{
    ColorControlClient as _, OptionsBitmap as CtOptions,
};
use rs_matter::dm::clusters::decl::descriptor::DescriptorClient as _;
use rs_matter::dm::clusters::decl::level_control::{
    LevelControlClient as _, OptionsBitmap as LevelOptions,
};
use rs_matter::dm::clusters::decl::on_off::OnOffClient as _;
use rs_matter::dm::clusters::decl::operational_credentials::OperationalCredentialsClient as _;
use rs_matter::dm::{DataModel, Node, endpoints};
use rs_matter::error::Error as MatterError;
use rs_matter::im::ImClient as _;
use rs_matter::im::subscriptions::DEFAULT_MAX_SUBSCRIPTIONS;
use rs_matter::im::{
    IMStatusCode, InteractionModel, InteractionModelState, ReportContext, ReportDataHandler,
};
use rs_matter::pairing::{Spake2pVerifierPassword, Spake2pVerifierPasswordRef};
use rs_matter::persist::DummyKvBlobStore;
use rs_matter::respond::DefaultResponder;
use rs_matter::sc::ExchangeInitiator as _;
use rs_matter::tlv::Nullable;
use rs_matter::transport::MatterBuffers;
use rs_matter::transport::exchange::Exchange;
use rs_matter::transport::network::mdns::{DottedName, MdnsRemoteService};
use rs_matter::transport::network::{MatterRemoteService, NoNetwork};
use rs_matter::utils::futures::{Coalesce, Either, select, select4};
use rs_matter::utils::init::InPlaceInit;
use rs_matter::utils::storage::String as MatterString;
use rs_matter::utils::timers::{Duration as MatterDuration, Timer};
use rs_matter::{BasicCommData, DevCommData, Matter, root_endpoint};
use tokio::sync::oneshot;

use crate::attest::{Policy, Roots};
use crate::commission::{Added, NotAdded, Unverified};
use crate::fabric::{Fabric, FabricError, FabricStore};
use crate::mapping::{COLOR_FEATURE_COLOR_TEMPERATURE, attr, cluster};
use crate::seal::SecretSealer;

/// How long one request to a device may take.
const REQUEST_TIMEOUT_SECS: u64 = 15;
/// Subscriptions: the device reports a change at most this often, and at
/// least every [`MAX_REPORT_INTERVAL_SECS`] (it may choose longer).
const MIN_REPORT_INTERVAL_SECS: u16 = 1;
pub const MAX_REPORT_INTERVAL_SECS: u16 = 60;
/// A device may report less often than VESTA asks; beyond this it counts as
/// gone anyway.
const LONGEST_REPORT_INTERVAL_SECS: u16 = 3600;
/// Restarts of a stack that stopped by itself.
const RESTART_DELAYS_SECS: [u64; 4] = [1, 5, 30, 120];
/// The controller thread's stack: rs-matter's futures are large.
const THREAD_STACK: usize = 16 * 1024 * 1024;

/// Where the controller listens.
#[derive(Debug, Clone, Copy)]
pub struct ControllerOptions {
    pub bind: SocketAddr,
    /// Look devices up on the home network (mDNS) when the address they
    /// were added on does not answer.
    pub mdns: bool,
}

impl ControllerOptions {
    /// Every interface, any free port, IPv6 and IPv4, devices looked up on
    /// the home network: a home's Hub.
    pub fn home_network() -> Self {
        Self {
            bind: SocketAddr::new(std::net::Ipv6Addr::UNSPECIFIED.into(), 0),
            mdns: true,
        }
    }

    /// Loopback only, nothing looked up: tests, with virtual devices.
    pub fn loopback() -> Self {
        Self {
            bind: SocketAddr::new(std::net::Ipv6Addr::LOCALHOST.into(), 0),
            mdns: false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ControllerError {
    #[error(transparent)]
    Fabric(#[from] FabricError),
    #[error("the Matter controller is not running")]
    Stopped,
    /// The request was dropped while the stack started again: try again.
    #[error("the Matter controller was starting again")]
    Interrupted,
    /// Another controller runs from the same home folder.
    #[error("another Matter controller uses this home's folder")]
    Busy,
    #[error("the device did not answer in time")]
    Timeout,
    #[error("the device refused ({0})")]
    Refused(String),
    #[error("Matter: {0}")]
    Matter(String),
    #[error("could not open the controller's socket: {0}")]
    Socket(String),
}

impl From<MatterError> for ControllerError {
    fn from(error: MatterError) -> Self {
        Self::Matter(format!("{:?}", error.code()))
    }
}

/// A command for a light or a plug.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LightCommand {
    On,
    Off,
    Toggle,
    /// Level Control's `MoveToLevelWithOnOff`: setting a level lights the lamp.
    Level {
        level: u8,
        transition_tenths: u16,
    },
    /// Color Control's `MoveToColorTemperature`.
    ColorTemperature {
        mireds: u16,
        transition_tenths: u16,
    },
}

/// One attribute a device reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reported {
    OnOff(bool),
    /// `CurrentLevel`; `None` when the device reports null.
    Level(Option<u8>),
    Mireds(u16),
}

/// An attribute report: the Matter endpoint and what it reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub endpoint: u16,
    pub value: Reported,
}

/// What a light endpoint has, to subscribe to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LightClusters {
    pub endpoint: u16,
    pub on_off: bool,
    pub level: bool,
    pub color_temperature: bool,
}

/// Where one subscription's reports wait for its driver: the latest value of
/// each attribute it subscribed to, newer ones replacing older ones. Bounded
/// by what was subscribed to, however fast a device reports.
#[derive(Debug, Default)]
pub struct Reports {
    latest: Mutex<std::collections::BTreeMap<(u16, u8), Reported>>,
    changed: tokio::sync::Notify,
}

impl Reports {
    fn put(&self, reports: &[Report]) {
        {
            let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
            for report in reports {
                latest.insert((report.endpoint, report.value.kind()), report.value);
            }
        }
        self.changed.notify_one();
    }

    /// The values reported since the last call, waiting for one.
    pub async fn next(&self) -> Vec<Report> {
        loop {
            let taken =
                std::mem::take(&mut *self.latest.lock().unwrap_or_else(PoisonError::into_inner));
            if !taken.is_empty() {
                return taken
                    .into_iter()
                    .map(|((endpoint, _), value)| Report { endpoint, value })
                    .collect();
            }
            self.changed.notified().await;
        }
    }
}

impl Reported {
    fn kind(&self) -> u8 {
        match self {
            Self::OnOff(_) => 0,
            Self::Level(_) => 1,
            Self::Mireds(_) => 2,
        }
    }
}

/// A subscription the device accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscribed {
    /// Its first full report.
    pub priming: Vec<Report>,
    /// The device reports at least this often (seconds): a longer silence
    /// means it is gone.
    pub max_interval_secs: u16,
}

/// An endpoint of a device, as its descriptor says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Described {
    pub endpoint: u16,
    pub device_types: Vec<u32>,
    pub clusters: Vec<u32>,
    /// Color Control with the colour-temperature feature: the physical range
    /// in mireds (min, max).
    pub mireds_range: Option<(u16, u16)>,
}

type Reply<T> = oneshot::Sender<Result<T, ControllerError>>;

enum Request {
    KnowAddress {
        node_id: u64,
        address: SocketAddr,
    },
    Command {
        node_id: u64,
        endpoint: u16,
        command: LightCommand,
        reply: Reply<()>,
    },
    Subscribe {
        node_id: u64,
        clusters: Vec<LightClusters>,
        reports: Arc<Reports>,
        reply: Reply<Subscribed>,
    },
    Describe {
        node_id: u64,
        reply: Reply<Vec<Described>>,
    },
    Remove {
        node_id: u64,
        reply: Reply<()>,
    },
    Commission {
        address: SocketAddr,
        passcode: u32,
        roots: Arc<Roots>,
        policy: Policy,
        unverified: Unverified,
        reply: oneshot::Sender<Result<Added, NotAdded>>,
    },
    Stop,
}

/// The home's controller. Cheap to share; stops when told to or when the
/// last handle is dropped.
pub struct MatterController {
    requests: async_channel::Sender<Request>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    controller_node_id: u64,
}

impl std::fmt::Debug for MatterController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatterController").finish_non_exhaustive()
    }
}

impl MatterController {
    /// Starts the controller of the home kept in `home` (its fabric in
    /// `home/matter/`, made now if it never was). Returns once it runs, or
    /// why it cannot (a fabric whose keys cannot be opened is never
    /// replaced).
    pub fn start(
        home: &Path,
        sealer: Arc<dyn SecretSealer>,
        options: ControllerOptions,
    ) -> Result<Arc<Self>, ControllerError> {
        let (requests, inbox) = async_channel::unbounded();
        let (ready, started) = std::sync::mpsc::channel();
        let store = FabricStore::new(home, sealer);
        // One controller per home folder: two would hand out the same node
        // ids. Held until the controller's thread ends.
        let lock = lock_folder(store.dir())?;
        let thread = std::thread::Builder::new()
            .name("vesta-matter".to_owned())
            .stack_size(THREAD_STACK)
            .spawn(move || {
                let _lock = lock;
                run_thread(store, options, inbox, ready);
            })
            .map_err(|error| ControllerError::Matter(error.to_string()))?;
        let controller_node_id = match started.recv() {
            Ok(Ok(node_id)) => node_id,
            Ok(Err(error)) => {
                let _ = thread.join();
                return Err(error);
            }
            Err(_) => {
                let _ = thread.join();
                return Err(ControllerError::Stopped);
            }
        };
        Ok(Arc::new(Self {
            requests,
            thread: Mutex::new(Some(thread)),
            controller_node_id,
        }))
    }

    /// The Hub's own node id on the home's fabric.
    pub fn controller_node_id(&self) -> u64 {
        self.controller_node_id
    }

    async fn ask<T>(&self, make: impl FnOnce(Reply<T>) -> Request) -> Result<T, ControllerError> {
        let (reply, answer) = oneshot::channel();
        self.requests
            .send(make(reply))
            .await
            .map_err(|_| ControllerError::Stopped)?;
        // An unanswered request: dropped by a restart, or by the thread
        // ending; the next request tells which.
        answer.await.map_err(|_| ControllerError::Interrupted)?
    }

    /// Where `node_id` answers: tried when the stack looks it up.
    pub async fn know_address(&self, node_id: u64, address: SocketAddr) {
        let _ = self
            .requests
            .send(Request::KnowAddress { node_id, address })
            .await;
    }

    pub async fn command(
        &self,
        node_id: u64,
        endpoint: u16,
        command: LightCommand,
    ) -> Result<(), ControllerError> {
        self.ask(|reply| Request::Command {
            node_id,
            endpoint,
            command,
            reply,
        })
        .await
    }

    /// Subscribes to what `clusters` report; later reports wait in
    /// `reports` until it is dropped (the device is then told the
    /// subscription is gone).
    pub async fn subscribe(
        &self,
        node_id: u64,
        clusters: Vec<LightClusters>,
        reports: Arc<Reports>,
    ) -> Result<Subscribed, ControllerError> {
        self.ask(|reply| Request::Subscribe {
            node_id,
            clusters,
            reports,
            reply,
        })
        .await
    }

    /// What the device's endpoints are (its descriptor).
    pub async fn describe(&self, node_id: u64) -> Result<Vec<Described>, ControllerError> {
        self.ask(|reply| Request::Describe { node_id, reply }).await
    }

    /// Takes the home's fabric off the device: `RemoveFabric` with the index
    /// the device itself reports for the home's fabric (`CurrentFabricIndex`,
    /// read over the same CASE session), never a stored one, so no other
    /// app's fabric can be removed by mistake.
    pub async fn remove(&self, node_id: u64) -> Result<(), ControllerError> {
        self.ask(|reply| Request::Remove { node_id, reply }).await
    }

    /// Adds the device at `address` to the home's fabric with its
    /// `passcode`, checked against the roots shipped with this version
    /// ([`crate::commission`]). `unverified` says what to do with a device
    /// that is not verified (D3).
    pub async fn commission(
        &self,
        address: SocketAddr,
        passcode: u32,
        unverified: Unverified,
    ) -> Result<Added, NotAdded> {
        self.commission_against(
            address,
            passcode,
            production_roots(),
            Policy::Production,
            unverified,
        )
        .await
    }

    /// [`Self::commission`] against other roots and policy: tests with
    /// virtual devices (the CHIP SDK's test root, [`Policy::TestDevices`]).
    #[cfg(feature = "test-support")]
    pub async fn commission_with(
        &self,
        address: SocketAddr,
        passcode: u32,
        roots: Roots,
        policy: Policy,
        unverified: Unverified,
    ) -> Result<Added, NotAdded> {
        self.commission_against(address, passcode, Arc::new(roots), policy, unverified)
            .await
    }

    async fn commission_against(
        &self,
        address: SocketAddr,
        passcode: u32,
        roots: Arc<Roots>,
        policy: Policy,
        unverified: Unverified,
    ) -> Result<Added, NotAdded> {
        let (reply, answer) = oneshot::channel();
        self.requests
            .send(Request::Commission {
                address,
                passcode,
                roots,
                policy,
                unverified,
                reply,
            })
            .await
            .map_err(|_| NotAdded::Controller(ControllerError::Stopped))?;
        answer
            .await
            .map_err(|_| NotAdded::Controller(ControllerError::Interrupted))?
    }

    /// Stops the controller and waits for its thread.
    pub fn stop(&self) {
        let _ = self.requests.send_blocking(Request::Stop);
        let thread = self
            .thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

impl Drop for MatterController {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---- The Hub's own node ----

/// What the Hub's node says it is, to a device that asks (Basic
/// Information). The CSA's test vendor until the project has its own.
static HUB_DETAILS: BasicInfoConfig = BasicInfoConfig {
    vid: crate::fabric::VENDOR_ID,
    pid: 0x8000,
    hw_ver: 1,
    hw_ver_str: "1",
    sw_ver: 1,
    sw_ver_str: "1",
    serial_no: "",
    manufacturing_date: "20261201",
    product_name: "VESTA",
    vendor_name: "VESTA",
    device_name: "VESTA",
    ..BasicInfoConfig::new()
};

/// The Hub's node has no attestation credentials: it is never commissioned.
struct NoAttestation {
    key: &'static [u8; 32],
}

impl rs_matter::attest::DeviceAttestation for NoAttestation {
    fn cert_declaration(&self) -> &[u8] {
        &[]
    }
    fn pai(&self) -> &[u8] {
        &[]
    }
    fn dac(&self) -> &[u8] {
        &[]
    }
    fn dac_pub_key(&self) -> CanonPkcPublicKeyRef<'_> {
        CanonPkcPublicKeyRef::new(&[0; 65])
    }
    fn dac_priv_key(&self) -> CanonPkcSecretKeyRef<'_> {
        CanonPkcSecretKeyRef::new(self.key)
    }
}

/// Locks the home's `matter/` folder for this controller, or says another
/// one holds it (`Busy`: try again once it has stopped).
fn lock_folder(dir: &Path) -> Result<std::fs::File, ControllerError> {
    crate::fabric::create_private_dir(dir)
        .map_err(|error| ControllerError::Matter(error.to_string()))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".lock"))
        .map_err(|error| ControllerError::Matter(error.to_string()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(ControllerError::Busy),
        Err(std::fs::TryLockError::Error(error)) => Err(ControllerError::Matter(error.to_string())),
    }
}

/// The roots shipped with this version, read once.
fn production_roots() -> Arc<Roots> {
    static ROOTS: OnceLock<Arc<Roots>> = OnceLock::new();
    ROOTS
        .get_or_init(|| {
            let roots = Roots::production();
            tracing::info!(roots = roots.len(), "the makers' roots VESTA trusts");
            Arc::new(roots)
        })
        .clone()
}

/// A random key for the stack's "singleton" slot (the attestation key of a
/// device), never used: made once per process. No random source, no start.
fn node_secret() -> Result<&'static [u8; 32], ControllerError> {
    static SECRET: OnceLock<[u8; 32]> = OnceLock::new();
    if let Some(secret) = SECRET.get() {
        return Ok(secret);
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| no_random())?;
    Ok(SECRET.get_or_init(|| bytes))
}

fn no_random() -> ControllerError {
    ControllerError::Matter("the operating system gave no random bytes".to_owned())
}

/// The stack's crypto (RustCrypto), with the OS random source.
pub(crate) fn new_crypto() -> Result<impl Crypto, ControllerError> {
    Ok(default_crypto(
        rand::make_rng::<rand::rngs::StdRng>(),
        CanonPkcSecretKeyRef::new(node_secret()?),
    ))
}

/// A random passcode and discriminator for a commissioning window the Hub
/// never opens.
fn never_opened_window() -> Result<DevCommData<'static>, ControllerError> {
    let mut bytes = [0u8; 6];
    getrandom::fill(&mut bytes).map_err(|_| no_random())?;
    let passcode = (u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % 99_999_997) + 1;
    let discriminator = u16::from_le_bytes([bytes[4], bytes[5]]) & 0x0FFF;
    Ok(DevCommData::Passcode(BasicCommData {
        password: Spake2pVerifierPassword::new_from_ref(Spake2pVerifierPasswordRef::new(
            &passcode.to_le_bytes(),
        )),
        discriminator,
    }))
}

/// The Hub's node: the root endpoint only.
const NODE: Node<'static> = Node {
    endpoints: &[root_endpoint!(eth)],
};

fn data_model<'a>(matter: &'a Matter<'a>, rand: impl rand::Rng + Copy) -> impl DataModel + 'a {
    (
        NODE,
        endpoints::EthSysHandlerBuilder::new().build(matter, rand),
    )
}

// ---- Reports of subscriptions ----

/// One subscription: what it asked for, and where its reports wait. Held
/// weakly: once the driver lets go, the device is told the subscription is
/// gone.
struct Route {
    paths: Vec<(u16, u8)>,
    reports: std::sync::Weak<Reports>,
}

/// Routes each subscription's reports to the driver that made it, by the
/// device's node id (the one CASE authenticated) and the subscription's id.
#[derive(Default)]
struct Routes {
    by_subscription: Mutex<HashMap<(u64, u32), Route>>,
}

impl Routes {
    fn insert(&self, node_id: u64, subscription: u32, route: Route) {
        let mut routes = self
            .by_subscription
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Subscriptions their drivers let go of.
        routes.retain(|_, route| route.reports.strong_count() > 0);
        routes.insert((node_id, subscription), route);
    }

    fn deliver(&self, node_id: u64, subscription: u32, reports: &[Report]) -> bool {
        let mut routes = self
            .by_subscription
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let key = (node_id, subscription);
        let Some(route) = routes.get(&key) else {
            return false;
        };
        let Some(queue) = route.reports.upgrade() else {
            routes.remove(&key);
            return false;
        };
        // Only what was subscribed to.
        let asked: Vec<Report> = reports
            .iter()
            .filter(|r| route.paths.contains(&(r.endpoint, r.value.kind())))
            .copied()
            .collect();
        queue.put(&asked);
        true
    }
}

impl ReportDataHandler for Routes {
    fn handle_report(
        &self,
        ctx: impl ReportContext,
        report: &rs_matter::im::ReportDataResp<'_>,
    ) -> impl core::future::Future<Output = Result<(), IMStatusCode>> {
        let subscription = ctx.subscription();
        let parsed = parse_report(report);
        let delivered = subscription
            .subscription_id
            .is_some_and(|id| self.deliver(subscription.peer_node_id, id, &parsed));
        async move {
            if delivered {
                Ok(())
            } else {
                Err(IMStatusCode::InvalidSubscription)
            }
        }
    }
}

/// The attributes this driver maps, from one report chunk.
fn parse_report(report: &rs_matter::im::ReportDataResp<'_>) -> Vec<Report> {
    let mut out = Vec::new();
    for (endpoint, value) in report.attrs::<bool>(cluster::ON_OFF, attr::ON_OFF) {
        if let Ok(on) = value {
            out.push(Report {
                endpoint,
                value: Reported::OnOff(on),
            });
        }
    }
    for (endpoint, value) in
        report.attrs::<Nullable<u8>>(cluster::LEVEL_CONTROL, attr::CURRENT_LEVEL)
    {
        if let Ok(level) = value {
            out.push(Report {
                endpoint,
                value: Reported::Level(level.into_option()),
            });
        }
    }
    for (endpoint, value) in
        report.attrs::<u16>(cluster::COLOR_CONTROL, attr::COLOR_TEMPERATURE_MIREDS)
    {
        if let Ok(mireds) = value {
            out.push(Report {
                endpoint,
                value: Reported::Mireds(mireds),
            });
        }
    }
    out
}

// ---- The thread ----

/// What the requests share on the controller's thread.
pub(crate) struct Ctx<'a, C: Crypto> {
    pub(crate) matter: &'a Matter<'a>,
    pub(crate) crypto: &'a C,
    pub(crate) fab_idx: NonZeroU8,
    pub(crate) store: &'a FabricStore,
    pub(crate) fabric: &'a RefCell<Fabric>,
    pub(crate) addresses: &'a RefCell<HashMap<u64, SocketAddr>>,
    routes: &'a Routes,
}

/// How one run of the stack ended.
enum Ended {
    /// Told to stop.
    Stopped,
    /// It stopped by itself: started again.
    Failed,
}

/// The controller's thread: the first start answers `ready`; a stack that
/// stops by itself is started again, with a growing delay.
fn run_thread(
    store: FabricStore,
    options: ControllerOptions,
    inbox: async_channel::Receiver<Request>,
    ready: std::sync::mpsc::Sender<Result<u64, ControllerError>>,
) {
    // Kept across restarts: where the devices answer.
    let addresses = RefCell::new(HashMap::new());
    let mut ready = Some(ready);
    let mut restarts = 0usize;
    loop {
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_once(&store, options, &inbox, &addresses, &mut ready)
        }));
        match ran {
            Ok(Ended::Stopped) => return,
            Ok(Ended::Failed) => {}
            Err(_) => tracing::error!("the Matter controller panicked"),
        }
        if let Some(ready) = ready.take() {
            // It never started: the caller is told, and nothing restarts.
            let _ = ready.send(Err(ControllerError::Stopped));
            return;
        }
        let delay = RESTART_DELAYS_SECS[restarts.min(RESTART_DELAYS_SECS.len() - 1)];
        restarts += 1;
        tracing::warn!(delay_secs = delay, "the Matter controller starts again");
        let waited = futures_lite::future::block_on(select(
            pin!(Timer::after(MatterDuration::from_secs(delay))),
            pin!(inbox.recv()),
        ));
        match waited {
            Either::First(()) => {}
            // Told to stop meanwhile, or every handle dropped.
            Either::Second(Ok(Request::Stop)) | Either::Second(Err(_)) => return,
            // Anything else waits no answer (its caller sees the controller
            // as stopped, and tries again).
            Either::Second(Ok(_)) => {}
        }
    }
}

fn run_once(
    store: &FabricStore,
    options: ControllerOptions,
    inbox: &async_channel::Receiver<Request>,
    addresses: &RefCell<HashMap<u64, SocketAddr>>,
    ready: &mut Option<std::sync::mpsc::Sender<Result<u64, ControllerError>>>,
) -> Ended {
    let mut fail = |error: ControllerError| {
        tracing::error!(%error, "the Matter controller cannot run");
        if let Some(ready) = ready.take() {
            let _ = ready.send(Err(error.clone_shallow()));
            // A first start that fails is not retried.
            return Ended::Stopped;
        }
        Ended::Failed
    };
    let crypto = match new_crypto() {
        Ok(crypto) => crypto,
        Err(error) => return fail(error),
    };
    let (key, window) = match (node_secret(), never_opened_window()) {
        (Ok(key), Ok(window)) => (key, window),
        (Err(error), _) | (_, Err(error)) => return fail(error),
    };
    let fabric = match store.load_or_create(&crypto) {
        Ok(fabric) => fabric,
        Err(error) => return fail(error.into()),
    };
    let controller_node_id = fabric.controller_node_id;

    let socket = match bind(options.bind) {
        Ok(socket) => socket,
        Err(error) => return fail(error),
    };
    let receive = HomeOnly {
        socket: &socket,
        known: addresses,
    };

    let attestation = NoAttestation { key };
    let matter = match Box::<Matter>::init(Matter::init(&HUB_DETAILS, window, &attestation, 0)) {
        Ok(matter) => matter,
        Err(_) => return fail(ControllerError::Matter("out of memory".to_owned())),
    };
    let fab_idx = match install_fabric(&matter, &crypto, &fabric) {
        Ok(fab_idx) => fab_idx,
        Err(error) => return fail(error),
    };
    let buffers = match Box::<MatterBuffers>::init(MatterBuffers::init()) {
        Ok(buffers) => buffers,
        Err(_) => return fail(ControllerError::Matter("out of memory".to_owned())),
    };
    let state = match Box::<InteractionModelState<DEFAULT_MAX_SUBSCRIPTIONS, 0>>::init(
        InteractionModelState::init(),
    ) {
        Ok(state) => state,
        Err(_) => return fail(ControllerError::Matter("out of memory".to_owned())),
    };

    let rand = match crypto.rand() {
        Ok(rand) => rand,
        Err(error) => return fail(error.into()),
    };
    let kv = matter.kv(DummyKvBlobStore);
    let routes = Routes::default();
    let im = InteractionModel::new_with_reports(
        &matter,
        &crypto,
        &*buffers,
        data_model(&matter, rand),
        &kv,
        &routes,
        &*state,
    );
    let responder = DefaultResponder::new(&im);

    let fabric_cell = RefCell::new(fabric);
    let ctx = Ctx {
        matter: &matter,
        crypto: &crypto,
        fab_idx,
        store,
        fabric: &fabric_cell,
        addresses,
        routes: &routes,
    };

    if let Some(ready) = ready.take() {
        let _ = ready.send(Ok(controller_node_id));
    }
    tracing::info!("the Matter controller runs");

    let stack = select4(
        matter.run(&crypto, &socket, receive, NoNetwork),
        responder.run::<4, 4>(),
        im.run(),
        resolve(
            &matter,
            addresses,
            options
                .mdns
                .then_some(&crate::discover::Mdns as &dyn crate::discover::Finder),
        ),
    )
    .coalesce();
    let outcome = futures_lite::future::block_on(async {
        match select(pin!(stack), pin!(serve(&ctx, inbox.clone()))).await {
            Either::First(result) => Err(result
                .map_err(ControllerError::from)
                .err()
                .unwrap_or(ControllerError::Stopped)),
            Either::Second(()) => Ok(()),
        }
    });
    match outcome {
        Ok(()) => {
            tracing::info!("the Matter controller stopped");
            Ended::Stopped
        }
        Err(error) => {
            tracing::error!(%error, "the Matter controller stopped by itself");
            Ended::Failed
        }
    }
}

impl ControllerError {
    /// A start that will not succeed by trying again: one of the fabric's
    /// keys will never open, or is missing. Nothing is made in its place.
    pub fn is_lasting(&self) -> bool {
        matches!(
            self,
            Self::Fabric(FabricError::Seal(crate::seal::SealError::Gone))
                | Self::Fabric(FabricError::KeyMissing(_))
        )
    }

    /// For the start's answer: the error, without what cannot cross threads.
    fn clone_shallow(&self) -> Self {
        match self {
            Self::Fabric(FabricError::Seal(crate::seal::SealError::Gone)) => {
                Self::Fabric(FabricError::Seal(crate::seal::SealError::Gone))
            }
            Self::Fabric(FabricError::KeyMissing(name)) => {
                Self::Fabric(FabricError::KeyMissing(name))
            }
            other => Self::Matter(other.to_string()),
        }
    }
}

fn bind(address: SocketAddr) -> Result<async_io::Async<UdpSocket>, ControllerError> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket_error = |error: std::io::Error| ControllerError::Socket(error.to_string());
    let domain = if address.is_ipv6() {
        Domain::IPV6
    } else {
        Domain::IPV4
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP)).map_err(socket_error)?;
    if address.is_ipv6() && address.ip().is_unspecified() {
        // IPv4 devices too, through mapped addresses.
        socket.set_only_v6(false).map_err(socket_error)?;
    }
    socket.bind(&address.into()).map_err(socket_error)?;
    async_io::Async::new_nonblocking(UdpSocket::from(socket)).map_err(socket_error)
}

/// The socket as the stack reads it: only datagrams from the home network
/// or from a device's known address; the rest is dropped unread.
struct HomeOnly<'a> {
    socket: &'a async_io::Async<UdpSocket>,
    known: &'a RefCell<HashMap<u64, SocketAddr>>,
}

impl HomeOnly<'_> {
    fn admits(&self, from: &rs_matter::transport::network::Address) -> bool {
        let rs_matter::transport::network::Address::Udp(from) = from else {
            return false;
        };
        is_home_network(from.ip())
            || crate::discover::on_link(from.ip())
            || self
                .known
                .borrow()
                .values()
                .any(|known| known.ip().to_canonical() == from.ip().to_canonical())
    }
}

/// Loopback, link-local, IPv6 unique local and private IPv4 (also as an
/// IPv4-mapped IPv6 address).
pub(crate) fn is_home_network(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_home_network(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            v6.is_loopback()
                // fe80::/10
                || first & 0xFFC0 == 0xFE80
                // fc00::/7
                || first & 0xFE00 == 0xFC00
        }
    }
}

impl rs_matter::transport::network::NetworkReceive for HomeOnly<'_> {
    async fn wait_available(&mut self) -> Result<(), MatterError> {
        let mut socket = self.socket;
        rs_matter::transport::network::NetworkReceive::wait_available(&mut socket).await
    }

    async fn recv_from(
        &mut self,
        buffer: &mut [u8],
    ) -> Result<(usize, rs_matter::transport::network::Address), MatterError> {
        loop {
            let mut socket = self.socket;
            let (len, from) =
                rs_matter::transport::network::NetworkReceive::recv_from(&mut socket, buffer)
                    .await?;
            if self.admits(&from) {
                return Ok((len, from));
            }
            tracing::debug!("a Matter datagram from outside the home network was dropped");
        }
    }
}

fn install_fabric<C: Crypto>(
    matter: &Matter<'_>,
    crypto: &C,
    fabric: &Fabric,
) -> Result<NonZeroU8, ControllerError> {
    let node_key = CanonPkcSecretKeyRef::new(fabric.node_key.bytes());
    let ipk = fabric.ipk_bytes();
    let ipk_ref = rs_matter::crypto::CanonAeadKeyRef::new(&ipk);
    let fab_idx = matter.with_state(|state| {
        state
            .fabrics
            // An empty access list: no node, the Hub's own included, may
            // read or change anything on the Hub's node.
            .add_with_acl(
                crypto,
                node_key,
                &fabric.rcac,
                &fabric.noc,
                &fabric.icac,
                Some(ipk_ref),
                fabric.vendor_id,
                core::iter::empty(),
            )
            .map(|f| f.fab_idx())
    })?;
    Ok(fab_idx)
}

/// How long a device is looked up on the home network.
const LOOKUP: std::time::Duration = std::time::Duration::from_secs(3);

/// Answers the stack's "where is this node?": at once from the address the
/// driver knows, and, with `finder`, from the home network too (the address
/// it answers at now replaces the known one for the next try).
async fn resolve(
    matter: &Matter<'_>,
    addresses: &RefCell<HashMap<u64, SocketAddr>>,
    finder: Option<&dyn crate::discover::Finder>,
) -> Result<(), MatterError> {
    let responder = matter.transport().mdns_responder();
    let mut lookups = FuturesUnordered::new();
    loop {
        let request = if lookups.is_empty() {
            Either::First(responder.wait_resolve_request().await)
        } else {
            match select(pin!(responder.wait_resolve_request()), lookups.next()).await {
                Either::First(service) => Either::First(service),
                Either::Second(Some(found)) => Either::Second(found),
                Either::Second(None) => continue,
            }
        };
        match request {
            Either::First(service) => {
                let MatterRemoteService::Operational { node_id, .. } = &service else {
                    continue;
                };
                let node_id = *node_id;
                let mut name = MatterString::<128>::new();
                service.instance_name(&mut name);
                let known = addresses.borrow().get(&node_id).copied();
                if let Some(address) = known {
                    deposit(matter, name.as_str(), &[address]);
                }
                if let Some(finder) = finder {
                    let instance = name.as_str().to_owned();
                    let answered = known.is_some();
                    lookups.push(async move {
                        let found = finder.operational(&instance, LOOKUP).await;
                        (node_id, instance, found, answered)
                    });
                }
            }
            Either::Second((node_id, instance, found, answered)) => {
                let Some(first) = found.first().copied() else {
                    continue;
                };
                // Used from the next try on. Handed to the stack only when
                // nothing was: a late answer could otherwise be merged into
                // another lookup the stack is waiting on.
                addresses.borrow_mut().insert(node_id, first);
                if !answered {
                    deposit(matter, &instance, &found);
                }
            }
        }
    }
}

/// Hands the stack where `instance` answers (one interface's addresses).
fn deposit(matter: &Matter<'_>, instance: &str, found: &[SocketAddr]) {
    let Some(first) = found.first() else {
        return;
    };
    let scope_id = match first {
        SocketAddr::V6(v6) => v6.scope_id(),
        SocketAddr::V4(_) => 0,
    };
    matter.transport().try_deposit_mdns_resolve(
        &MdnsRemoteService {
            instance_name: DottedName(instance),
            port: Some(first.port()),
            // One interface's addresses: those with the first one's scope.
            addrs: found
                .iter()
                .filter(|a| {
                    a.port() == first.port()
                        && match a {
                            SocketAddr::V6(v6) => v6.scope_id() == scope_id,
                            SocketAddr::V4(_) => true,
                        }
                })
                .map(|a| a.ip()),
            txt: core::iter::empty(),
            scope_id,
        },
        &[],
    );
}

/// Runs the requests, several at a time, until told to stop.
async fn serve<C: Crypto>(ctx: &Ctx<'_, C>, inbox: async_channel::Receiver<Request>) {
    let mut running = FuturesUnordered::new();
    loop {
        let next = if running.is_empty() {
            inbox.recv().await.ok()
        } else {
            match select(pin!(inbox.recv()), running.next()).await {
                Either::First(Ok(request)) => Some(request),
                Either::First(Err(_)) => None,
                Either::Second(_) => continue,
            }
        };
        let Some(request) = next else { return };
        match request {
            Request::Stop => return,
            Request::KnowAddress { node_id, address } => {
                ctx.addresses.borrow_mut().insert(node_id, address);
            }
            other => running.push(handle(ctx, other)),
        }
    }
}

async fn handle<C: Crypto>(ctx: &Ctx<'_, C>, request: Request) {
    match request {
        Request::Command {
            node_id,
            endpoint,
            command,
            reply,
        } => {
            let _ = reply.send(timed(run_command(ctx, node_id, endpoint, command)).await);
        }
        Request::Subscribe {
            node_id,
            clusters,
            reports,
            reply,
        } => {
            let _ = reply.send(timed(run_subscribe(ctx, node_id, &clusters, reports)).await);
        }
        Request::Describe { node_id, reply } => {
            let _ = reply.send(timed(run_describe(ctx, node_id)).await);
        }
        Request::Remove { node_id, reply } => {
            let _ = reply.send(timed(run_remove(ctx, node_id)).await);
        }
        Request::Commission {
            address,
            passcode,
            roots,
            policy,
            unverified,
            reply,
        } => {
            // Each part has its own time, and the cleanup always runs
            // (`commission.rs`): never cancelled from here.
            let outcome =
                crate::commission::commission(ctx, address, passcode, &roots, policy, &unverified)
                    .await;
            let _ = reply.send(outcome);
        }
        Request::KnowAddress { .. } | Request::Stop => {}
    }
}

async fn timed<T>(
    work: impl core::future::Future<Output = Result<T, ControllerError>>,
) -> Result<T, ControllerError> {
    match select(
        pin!(work),
        pin!(Timer::after(MatterDuration::from_secs(
            REQUEST_TIMEOUT_SECS
        ))),
    )
    .await
    {
        Either::First(result) => result,
        Either::Second(()) => Err(ControllerError::Timeout),
    }
}

async fn exchange<'a, C: Crypto>(
    ctx: &'a Ctx<'a, C>,
    node_id: u64,
) -> Result<Exchange<'a>, ControllerError> {
    Ok(Exchange::initiate(ctx.matter, ctx.crypto, ctx.fab_idx, node_id).await?)
}

async fn run_command<C: Crypto>(
    ctx: &Ctx<'_, C>,
    node_id: u64,
    endpoint: u16,
    command: LightCommand,
) -> Result<(), ControllerError> {
    let exchange = exchange(ctx, node_id).await?;
    match command {
        LightCommand::On => exchange.on_off().on(endpoint).await?,
        LightCommand::Off => exchange.on_off().off(endpoint).await?,
        LightCommand::Toggle => exchange.on_off().toggle(endpoint).await?,
        LightCommand::Level {
            level,
            transition_tenths,
        } => {
            exchange
                .level_control()
                .move_to_level_with_on_off(endpoint, |request| {
                    request
                        .level(level)?
                        .transition_time(Nullable::some(transition_tenths))?
                        .options_mask(LevelOptions::empty())?
                        .options_override(LevelOptions::empty())?
                        .end()
                })
                .await?
        }
        LightCommand::ColorTemperature {
            mireds,
            transition_tenths,
        } => {
            exchange
                .color_control()
                .move_to_color_temperature(endpoint, |request| {
                    request
                        .color_temperature_mireds(mireds)?
                        .transition_time(transition_tenths)?
                        .options_mask(CtOptions::empty())?
                        .options_override(CtOptions::empty())?
                        .end()
                })
                .await?
        }
    }
    Ok(())
}

async fn run_subscribe<C: Crypto>(
    ctx: &Ctx<'_, C>,
    node_id: u64,
    clusters: &[LightClusters],
    reports: Arc<Reports>,
) -> Result<Subscribed, ControllerError> {
    let kinds: Vec<(u16, u8)> = clusters
        .iter()
        .flat_map(|c| {
            [
                (c.on_off, Reported::OnOff(false).kind()),
                (c.level, Reported::Level(None).kind()),
                (c.color_temperature, Reported::Mireds(0).kind()),
            ]
            .into_iter()
            .filter(|(asked, _)| *asked)
            .map(|(_, kind)| (c.endpoint, kind))
        })
        .collect();
    let paths: Vec<(u16, u32, u32)> = clusters
        .iter()
        .flat_map(|c| {
            let mut paths = Vec::new();
            if c.on_off {
                paths.push((c.endpoint, cluster::ON_OFF, attr::ON_OFF));
            }
            if c.level {
                paths.push((c.endpoint, cluster::LEVEL_CONTROL, attr::CURRENT_LEVEL));
            }
            if c.color_temperature {
                paths.push((
                    c.endpoint,
                    cluster::COLOR_CONTROL,
                    attr::COLOR_TEMPERATURE_MIREDS,
                ));
            }
            paths
        })
        .collect();
    if paths.is_empty() {
        return Err(ControllerError::Matter(
            "nothing to subscribe to".to_owned(),
        ));
    }
    let exchange = exchange(ctx, node_id).await?;
    let mut chunk = exchange
        .subscribe_with(|request| {
            let mut array = request
                .keep_subs(false)?
                .min_int_floor(MIN_REPORT_INTERVAL_SECS)?
                .max_int_ceil(MAX_REPORT_INTERVAL_SECS)?
                .attr_requests()?;
            for (endpoint, cluster, attr) in &paths {
                array = array
                    .push()?
                    .endpoint(*endpoint)?
                    .cluster(*cluster)?
                    .attr(*attr)?
                    .end()?;
            }
            array.end()?.fabric_filtered(true)?.end()
        })
        .await?;
    let mut priming = Vec::new();
    loop {
        priming.extend(parse_report(&chunk.response()?));
        match chunk.complete().await? {
            rs_matter::transport::proto::im::SubscribeOutcome::NextChunk(next) => chunk = next,
            rs_matter::transport::proto::im::SubscribeOutcome::Established(established) => {
                ctx.routes.insert(
                    node_id,
                    established.subscription_id,
                    Route {
                        paths: kinds.clone(),
                        reports: Arc::downgrade(&reports),
                    },
                );
                // Only what was subscribed to, as later reports.
                priming.retain(|r| kinds.contains(&(r.endpoint, r.value.kind())));
                return Ok(Subscribed {
                    priming,
                    // Matter lets a device pick up to an hour; beyond that
                    // it counts as gone.
                    max_interval_secs: established.max_int.min(LONGEST_REPORT_INTERVAL_SECS),
                });
            }
        }
    }
}

async fn run_describe<C: Crypto>(
    ctx: &Ctx<'_, C>,
    node_id: u64,
) -> Result<Vec<Described>, ControllerError> {
    let parts: Vec<u16> = exchange(ctx, node_id)
        .await?
        .descriptor()
        .parts_list_read_with(0, |list| {
            list.map(|list| list.iter().filter_map(Result::ok).collect::<Vec<u16>>())
        })
        .await??;
    let mut described = Vec::new();
    for endpoint in parts {
        let device_types: Vec<u32> = exchange(ctx, node_id)
            .await?
            .descriptor()
            .device_type_list_read_with(endpoint, |list| {
                list.map(|list| {
                    list.iter()
                        .filter_map(Result::ok)
                        .filter_map(|t| t.device_type().ok())
                        .collect::<Vec<u32>>()
                })
            })
            .await??;
        let clusters: Vec<u32> = exchange(ctx, node_id)
            .await?
            .descriptor()
            .server_list_read_with(endpoint, |list| {
                list.map(|list| list.iter().filter_map(Result::ok).collect::<Vec<u32>>())
            })
            .await??;
        let mireds_range = if clusters.contains(&cluster::COLOR_CONTROL) {
            let features = exchange(ctx, node_id)
                .await?
                .color_control()
                .feature_map_read(endpoint)
                .await?;
            if features & COLOR_FEATURE_COLOR_TEMPERATURE != 0 {
                let min = exchange(ctx, node_id)
                    .await?
                    .color_control()
                    .color_temp_physical_min_mireds_read(endpoint)
                    .await?;
                let max = exchange(ctx, node_id)
                    .await?
                    .color_control()
                    .color_temp_physical_max_mireds_read(endpoint)
                    .await?;
                Some((min, max))
            } else {
                None
            }
        } else {
            None
        };
        described.push(Described {
            endpoint,
            device_types,
            clusters,
            mireds_range,
        });
    }
    Ok(described)
}

async fn run_remove<C: Crypto>(ctx: &Ctx<'_, C>, node_id: u64) -> Result<(), ControllerError> {
    // The index the device itself gives the fabric this session runs on:
    // the home's, authenticated by CASE.
    let current = exchange(ctx, node_id)
        .await?
        .operational_credentials()
        .current_fabric_index_read(0)
        .await?;
    let index = NonZeroU8::new(current)
        .ok_or_else(|| ControllerError::Matter("fabric index 0".to_owned()))?;
    let handle = exchange(ctx, node_id)
        .await?
        .operational_credentials()
        .remove_fabric(0, |request| request.fabric_index(index.get())?.end())
        .await?;
    let status = handle
        .response()?
        .status_code()
        .map_err(|error| ControllerError::Matter(format!("{error:?}")))?;
    handle.complete().await?;
    if status
        != rs_matter::dm::clusters::decl::operational_credentials::NodeOperationalCertStatusEnum::OK
    {
        return Err(ControllerError::Refused(format!("{status:?}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_home_network_reaches_the_stack() {
        for home in [
            "127.0.0.1",
            "::1",
            "192.168.1.20",
            "10.0.0.5",
            "172.16.4.1",
            "169.254.3.3",
            "fe80::1",
            "fd00::1234",
            "::ffff:192.168.1.20",
        ] {
            assert!(
                is_home_network(home.parse().unwrap_or_else(|_| panic!("{home}"))),
                "{home}"
            );
        }
        for outside in [
            "8.8.8.8",
            "100.64.0.1",
            "2001:db8::1",
            "2a00:1450::1",
            "::ffff:8.8.8.8",
        ] {
            assert!(
                !is_home_network(outside.parse().unwrap_or_else(|_| panic!("{outside}"))),
                "{outside}"
            );
        }
    }

    #[test]
    fn reports_keep_only_the_latest_of_each_value() {
        let reports = Reports::default();
        for level in 1..=200u8 {
            reports.put(&[Report {
                endpoint: 1,
                value: Reported::Level(Some(level)),
            }]);
        }
        reports.put(&[Report {
            endpoint: 1,
            value: Reported::OnOff(true),
        }]);
        let taken = futures_lite::future::block_on(reports.next());
        assert_eq!(taken.len(), 2);
        assert!(taken.contains(&Report {
            endpoint: 1,
            value: Reported::Level(Some(200))
        }));
    }
}
