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
//!   nothing: its fabric grants no one access. Devices reach it only to send
//!   the reports of subscriptions it made;
//! - one UDP socket on the home network ([`ControllerOptions`]), every
//!   message on it encrypted and authenticated by PASE or CASE;
//! - the requests: read, invoke, subscribe, describe, remove, run
//!   concurrently;
//! - finding a device: the stack asks where a node is, and the controller
//!   answers with the address the driver knows (its config, or where it was
//!   added). Looking it up on the home network (mDNS) is step 3 of the plan.
//!
//! Nothing here is shown to a person: errors reach the screens as the Hub's
//! own codes (`offline`, `timeout`, `rejected`, `device`).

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
use rs_matter::transport::network::{IpAddr, MatterRemoteService, NoNetwork};
use rs_matter::utils::futures::{Coalesce, Either, select, select4};
use rs_matter::utils::init::InPlaceInit;
use rs_matter::utils::storage::String as MatterString;
use rs_matter::utils::timers::{Duration as MatterDuration, Timer};
use rs_matter::{BasicCommData, DevCommData, Matter, root_endpoint};
use tokio::sync::{mpsc, oneshot};

use crate::fabric::{Fabric, FabricError, FabricStore};
use crate::mapping::{COLOR_FEATURE_COLOR_TEMPERATURE, attr, cluster};
use crate::seal::SecretSealer;

/// How long one request to a device may take.
const REQUEST_TIMEOUT_SECS: u64 = 15;
/// Subscriptions: the device reports a change at most this often, and at
/// least every [`MAX_REPORT_INTERVAL_SECS`] (it may choose longer).
const MIN_REPORT_INTERVAL_SECS: u16 = 0;
pub const MAX_REPORT_INTERVAL_SECS: u16 = 60;
/// The controller thread's stack: rs-matter's futures are large.
const THREAD_STACK: usize = 16 * 1024 * 1024;

/// Where the controller listens.
#[derive(Debug, Clone, Copy)]
pub struct ControllerOptions {
    pub bind: SocketAddr,
}

impl ControllerOptions {
    /// Every interface, any free port, IPv6 and IPv4: a home's Hub.
    pub fn home_network() -> Self {
        Self {
            bind: SocketAddr::new(std::net::Ipv6Addr::UNSPECIFIED.into(), 0),
        }
    }

    /// Loopback only: tests, with virtual devices.
    pub fn loopback() -> Self {
        Self {
            bind: SocketAddr::new(std::net::Ipv6Addr::LOCALHOST.into(), 0),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ControllerError {
    #[error(transparent)]
    Fabric(#[from] FabricError),
    #[error("the Matter controller is not running")]
    Stopped,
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

/// A device just added to the home's fabric.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Commissioned {
    pub node_id: u64,
    /// The index the device gave the home's fabric.
    pub fabric_index: u8,
    pub address: SocketAddr,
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
        reports: mpsc::UnboundedSender<Vec<Report>>,
        reply: Reply<Subscribed>,
    },
    Describe {
        node_id: u64,
        reply: Reply<Vec<Described>>,
    },
    Remove {
        node_id: u64,
        fabric_index: u8,
        reply: Reply<()>,
    },
    #[cfg(feature = "test-support")]
    CommissionUnverified {
        address: SocketAddr,
        passcode: u32,
        reply: Reply<Commissioned>,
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
        let thread = std::thread::Builder::new()
            .name("vesta-matter".to_owned())
            .stack_size(THREAD_STACK)
            .spawn(move || run_thread(store, options, inbox, ready))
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
        answer.await.map_err(|_| ControllerError::Stopped)?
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

    /// Subscribes to what `clusters` report; later reports arrive on
    /// `reports` until it is dropped or the subscription ends.
    pub async fn subscribe(
        &self,
        node_id: u64,
        clusters: Vec<LightClusters>,
        reports: mpsc::UnboundedSender<Vec<Report>>,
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

    /// Takes the home's fabric off the device (`RemoveFabric` with the index
    /// the device gave it).
    pub async fn remove(&self, node_id: u64, fabric_index: u8) -> Result<(), ControllerError> {
        self.ask(|reply| Request::Remove {
            node_id,
            fabric_index,
            reply,
        })
        .await
    }

    /// Adds the device at `address` to the home's fabric **without checking
    /// that it is genuine**. Tests with virtual devices only: attestation is
    /// step 2 of the plan, and no build a household uses has this.
    #[cfg(feature = "test-support")]
    pub async fn commission_unverified(
        &self,
        address: SocketAddr,
        passcode: u32,
    ) -> Result<Commissioned, ControllerError> {
        self.ask(|reply| Request::CommissionUnverified {
            address,
            passcode,
            reply,
        })
        .await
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
struct NoAttestation;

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
        CanonPkcSecretKeyRef::new(node_secret())
    }
}

/// A random key for the stack's "singleton" slot (the attestation key of a
/// device), never used: made once per process.
fn node_secret() -> &'static [u8; 32] {
    static SECRET: OnceLock<[u8; 32]> = OnceLock::new();
    SECRET.get_or_init(|| {
        let mut bytes = [0u8; 32];
        // A failing OS random source leaves zeros: the key is never used.
        let _ = getrandom::fill(&mut bytes);
        bytes
    })
}

/// The stack's crypto (RustCrypto), with the OS random source.
pub fn new_crypto() -> impl Crypto {
    default_crypto(
        rand::make_rng::<rand::rngs::StdRng>(),
        CanonPkcSecretKeyRef::new(node_secret()),
    )
}

/// A random passcode and discriminator for a commissioning window the Hub
/// never opens.
fn never_opened_window() -> DevCommData<'static> {
    let mut bytes = [0u8; 6];
    let _ = getrandom::fill(&mut bytes);
    let passcode = (u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % 99_999_997) + 1;
    let discriminator = u16::from_le_bytes([bytes[4], bytes[5]]) & 0x0FFF;
    DevCommData::Passcode(BasicCommData {
        password: Spake2pVerifierPassword::new_from_ref(Spake2pVerifierPasswordRef::new(
            &passcode.to_le_bytes(),
        )),
        discriminator,
    })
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

/// Where one subscription's reports go.
type ReportSender = mpsc::UnboundedSender<Vec<Report>>;

/// Routes each subscription's reports to the driver that made it, by the
/// device's node id and the subscription's id.
#[derive(Default)]
struct Routes {
    by_subscription: Mutex<HashMap<(u64, u32), ReportSender>>,
}

impl Routes {
    fn insert(&self, node_id: u64, subscription: u32, tx: mpsc::UnboundedSender<Vec<Report>>) {
        self.by_subscription
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((node_id, subscription), tx);
    }

    fn deliver(&self, node_id: u64, subscription: u32, reports: Vec<Report>) -> bool {
        let mut routes = self
            .by_subscription
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let key = (node_id, subscription);
        let delivered = routes.get(&key).is_some_and(|tx| tx.send(reports).is_ok());
        if !delivered {
            // The driver let go of it: the device is told, and stops.
            routes.remove(&key);
        }
        delivered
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
            .is_some_and(|id| self.deliver(subscription.peer_node_id, id, parsed));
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
struct Ctx<'a, C: Crypto> {
    matter: &'a Matter<'a>,
    crypto: &'a C,
    fab_idx: NonZeroU8,
    // Adding a device (only `test-support` until attestation, step 2).
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    store: &'a FabricStore,
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    fabric: &'a RefCell<Fabric>,
    addresses: &'a RefCell<HashMap<u64, SocketAddr>>,
    routes: &'a Routes,
}

fn run_thread(
    store: FabricStore,
    options: ControllerOptions,
    inbox: async_channel::Receiver<Request>,
    ready: std::sync::mpsc::Sender<Result<u64, ControllerError>>,
) {
    let fail = |error: ControllerError| {
        tracing::error!(%error, "the Matter controller cannot run");
        let _ = ready.send(Err(error.clone_shallow()));
    };
    let crypto = new_crypto();
    let fabric = match store.load_or_create(&crypto) {
        Ok(fabric) => fabric,
        Err(error) => return fail(error.into()),
    };
    let controller_node_id = fabric.controller_node_id;

    let socket = match bind(options.bind) {
        Ok(socket) => socket,
        Err(error) => return fail(error),
    };

    let matter = match Box::<Matter>::init(Matter::init(
        &HUB_DETAILS,
        never_opened_window(),
        &NoAttestation,
        0,
    )) {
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
    let addresses = RefCell::new(HashMap::new());
    let ctx = Ctx {
        matter: &matter,
        crypto: &crypto,
        fab_idx,
        store: &store,
        fabric: &fabric_cell,
        addresses: &addresses,
        routes: &routes,
    };

    let _ = ready.send(Ok(controller_node_id));
    tracing::info!("the Matter controller runs");

    let stack = select4(
        matter.run(&crypto, &socket, &socket, NoNetwork),
        responder.run::<4, 4>(),
        im.run(),
        resolve_by_known_address(&matter, &addresses),
    )
    .coalesce();
    let outcome = futures_lite::future::block_on(async {
        match select(pin!(stack), pin!(serve(&ctx, inbox))).await {
            Either::First(result) => result.map_err(ControllerError::from),
            Either::Second(()) => Ok(()),
        }
    });
    match outcome {
        Ok(()) => tracing::info!("the Matter controller stopped"),
        Err(error) => tracing::error!(%error, "the Matter controller stopped"),
    }
}

impl ControllerError {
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
            .add(
                crypto,
                node_key,
                &fabric.rcac,
                &fabric.noc,
                &fabric.icac,
                Some(ipk_ref),
                fabric.vendor_id,
                fabric.controller_node_id,
            )
            .map(|f| f.fab_idx())
    })?;
    Ok(fab_idx)
}

/// Answers the stack's "where is this node?" from the addresses the driver
/// knows.
async fn resolve_by_known_address(
    matter: &Matter<'_>,
    addresses: &RefCell<HashMap<u64, SocketAddr>>,
) -> Result<(), MatterError> {
    let responder = matter.transport().mdns_responder();
    loop {
        let service = responder.wait_resolve_request().await;
        let MatterRemoteService::Operational { node_id, .. } = &service else {
            continue;
        };
        let Some(address) = addresses.borrow().get(node_id).copied() else {
            continue;
        };
        let mut name = MatterString::<128>::new();
        service.instance_name(&mut name);
        let scope_id = match address {
            SocketAddr::V6(v6) => v6.scope_id(),
            SocketAddr::V4(_) => 0,
        };
        matter.transport().try_deposit_mdns_resolve(
            &MdnsRemoteService {
                instance_name: DottedName(name.as_str()),
                port: Some(address.port()),
                addrs: core::iter::once::<IpAddr>(address.ip()),
                txt: core::iter::empty(),
                scope_id,
            },
            &[],
        );
    }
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
        Request::Remove {
            node_id,
            fabric_index,
            reply,
        } => {
            let _ = reply.send(timed(run_remove(ctx, node_id, fabric_index)).await);
        }
        #[cfg(feature = "test-support")]
        Request::CommissionUnverified {
            address,
            passcode,
            reply,
        } => {
            let _ = reply.send(run_commission_unverified(ctx, address, passcode).await);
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
    reports: mpsc::UnboundedSender<Vec<Report>>,
) -> Result<Subscribed, ControllerError> {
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
                ctx.routes
                    .insert(node_id, established.subscription_id, reports);
                return Ok(Subscribed {
                    priming,
                    max_interval_secs: established.max_int,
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

async fn run_remove<C: Crypto>(
    ctx: &Ctx<'_, C>,
    node_id: u64,
    fabric_index: u8,
) -> Result<(), ControllerError> {
    let index = NonZeroU8::new(fabric_index)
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

#[cfg(feature = "test-support")]
async fn run_commission_unverified<C: Crypto>(
    ctx: &Ctx<'_, C>,
    address: SocketAddr,
    passcode: u32,
) -> Result<Commissioned, ControllerError> {
    use rs_matter::cert::r#gen::VALID_FOREVER;
    use rs_matter::cert::{MAX_CERT_TLV_AND_ASN1_LEN, MAX_CERT_TLV_LEN};
    use rs_matter::onboard::noc::NocGenerator;
    use rs_matter::onboard::{CommissionOptions, Commissioner};
    use rs_matter::transport::network::Address;

    let node_id = {
        let mut fabric = ctx.fabric.borrow_mut();
        ctx.store.next_node_id(&mut fabric)?
    };
    ctx.addresses.borrow_mut().insert(node_id, address);
    let (icac_key, rcac, icac) = {
        let fabric = ctx.fabric.borrow();
        (
            *fabric.icac_key.bytes(),
            fabric.rcac.clone(),
            fabric.icac.clone(),
        )
    };
    let mut noc_buf = [0u8; MAX_CERT_TLV_AND_ASN1_LEN];
    let mut nocs = NocGenerator::create(
        CanonPkcSecretKeyRef::new(&icac_key),
        &rcac,
        &icac,
        &mut noc_buf,
    )?;
    let mut scratch = [0u8; MAX_CERT_TLV_LEN];
    let mut commissioner =
        Commissioner::new(ctx.matter, ctx.crypto, ctx.fab_idx, &mut nocs, &mut scratch);
    let options = CommissionOptions {
        // No attestation: tests with virtual devices only (`test-support`).
        allow_test_attestation: true,
        ..CommissionOptions::default()
    };
    let phase1 = commissioner
        .commission(
            Address::Udp(address),
            passcode,
            &options,
            node_id,
            VALID_FOREVER,
            &(),
        )
        .await?;
    commissioner.complete_via_case(&phase1, &()).await?;
    Ok(Commissioned {
        node_id,
        fabric_index: phase1.fabric_index.get(),
        address,
    })
}
