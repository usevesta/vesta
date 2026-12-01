//! The virtual on/off light: an rs-matter node with the root endpoint and one
//! On/Off Light endpoint, on `[::1]:5540` only, with no mDNS at all (it
//! announces nothing, on any network).

use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};

use log::info;
use rand::Rng;
use static_cell::StaticCell;

use rs_matter::crypto::{Crypto, default_crypto};
use rs_matter::dm::clusters::app::level_control::LevelControlHooks;
use rs_matter::dm::clusters::app::on_off::{
    self, EffectVariantEnum, NoLevelControl, OnOffHooks, test::TestOnOffDeviceLogic,
};
use rs_matter::dm::clusters::desc::{self, ClusterHandler as _};
use rs_matter::dm::devices::DEV_TYPE_ON_OFF_LIGHT;
use rs_matter::dm::devices::test::{DAC_PRIVKEY, TEST_DEV_ATT, TEST_DEV_COMM, TEST_DEV_DET};
use rs_matter::dm::{Async, Cluster, DataModel, Dataver, Endpoint, Node, endpoints};
use rs_matter::error::{Error, ErrorCode};
use rs_matter::im::subscriptions::DEFAULT_MAX_SUBSCRIPTIONS;
use rs_matter::im::{InteractionModel, InteractionModelState};
use rs_matter::persist::DummyKvBlobStore;
use rs_matter::respond::DefaultResponder;
use rs_matter::sc::pase::MAX_COMM_WINDOW_TIMEOUT_SECS;
use rs_matter::transport::MatterBuffers;
use rs_matter::transport::network::NoNetwork;
use rs_matter::utils::futures::{Coalesce, select4};
use rs_matter::utils::init::InitMaybeUninit;
use rs_matter::{Matter, clusters, devices, root_endpoint};

use crate::{LIGHT_ADDR, LIGHT_ENDPOINT};

/// The lamp itself: what a real light's firmware would switch.
pub struct VirtualLamp {
    on: AtomicBool,
}

impl VirtualLamp {
    pub const fn new() -> Self {
        Self {
            on: AtomicBool::new(false),
        }
    }
}

impl Default for VirtualLamp {
    fn default() -> Self {
        Self::new()
    }
}

impl OnOffHooks for VirtualLamp {
    // The On/Off cluster as the On/Off Light device type requires it (the
    // Lighting feature), as rs-matter's own test light declares it.
    const CLUSTER: Cluster<'static> = TestOnOffDeviceLogic::CLUSTER;

    fn set_on_off(&self, on: bool) {
        self.on.store(on, Ordering::SeqCst);
        info!(
            "virtual light: the lamp is now {}",
            if on { "ON" } else { "OFF" }
        );
    }

    async fn handle_off_with_effect(&self, _effect: EffectVariantEnum) {}
}

const NODE: Node<'static> = Node {
    endpoints: &[
        root_endpoint!(eth),
        Endpoint::new(
            LIGHT_ENDPOINT,
            devices!(DEV_TYPE_ON_OFF_LIGHT),
            clusters!(desc::DescHandler::CLUSTER, VirtualLamp::CLUSTER),
        ),
    ],
};

fn data_model<'a, OH: OnOffHooks, LH: LevelControlHooks>(
    matter: &'a Matter<'a>,
    mut rand: impl Rng + Copy,
    on_off: &'a on_off::OnOffHandler<'a, OH, LH>,
) -> impl DataModel + 'a {
    (
        NODE,
        // The root endpoint, without network interface diagnostics: the
        // light reports nothing about the machine's interfaces.
        endpoints::EthSysHandlerBuilder::new()
            .build(matter, rand)
            .chain(
                |e, c| e == LIGHT_ENDPOINT && c == desc::DescHandler::CLUSTER.id,
                Async(desc::DescHandler::new(Dataver::new_rand(&mut rand)).adapt()),
            )
            .chain(
                |e, c| e == LIGHT_ENDPOINT && c == VirtualLamp::CLUSTER.id,
                Async(on_off::HandlerAdaptor(on_off)),
            ),
    )
}

static MATTER: StaticCell<Matter> = StaticCell::new();
static BUFFERS: StaticCell<MatterBuffers> = StaticCell::new();
static STATE: StaticCell<InteractionModelState<DEFAULT_MAX_SUBSCRIPTIONS, 0>> = StaticCell::new();
static LAMP: VirtualLamp = VirtualLamp::new();

/// Run the virtual light until it fails. It opens its commissioning window at
/// once, with rs-matter's test passcode.
pub async fn run() -> Result<(), Error> {
    let matter = MATTER.uninit().init_with(Matter::init(
        &TEST_DEV_DET,
        TEST_DEV_COMM,
        &TEST_DEV_ATT,
        LIGHT_ADDR.port(),
    ));

    let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), DAC_PRIVKEY);
    let mut rand = crypto.rand()?;

    let buffers = BUFFERS.uninit().init_with(MatterBuffers::init());
    let state = STATE.init(InteractionModelState::new());

    let on_off_handler = on_off::OnOffHandler::<_, NoLevelControl>::new_standalone(
        Dataver::new_rand(&mut rand),
        LIGHT_ENDPOINT,
        rs_matter::persist::VENDOR_KEYS_START + 0x10,
        &LAMP,
    );

    let kv = matter.kv(DummyKvBlobStore);

    let dm = InteractionModel::new(
        matter,
        &crypto,
        buffers,
        data_model(matter, rand, &on_off_handler),
        &kv,
        state,
    );

    matter.open_basic_comm_window(MAX_COMM_WINDOW_TIMEOUT_SECS, &crypto, &())?;

    // Loopback only: nothing on any other interface can reach it.
    let socket = async_io::Async::<UdpSocket>::bind(std::net::SocketAddr::V6(LIGHT_ADDR))
        .map_err(|_| ErrorCode::NoNetworkInterface)?;
    info!(
        "virtual light: listening on {LIGHT_ADDR} (loopback only, no mDNS); \
         commissioning window open, passcode {}",
        crate::PASSCODE
    );

    let responder = DefaultResponder::new(&dm);

    select4(
        // No multicast transport: no mDNS, no announcements.
        matter.run(&crypto, &socket, &socket, NoNetwork),
        responder.run::<4, 4>(),
        dm.run(),
        core::future::pending::<Result<(), Error>>(),
    )
    .coalesce()
    .await
}
