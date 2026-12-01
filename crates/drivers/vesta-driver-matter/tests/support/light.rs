//! A virtual Matter white-tone light (Color Temperature Light): On/Off,
//! Level Control and Color Control (colour temperature only), on loopback
//! only, with no mDNS: it announces nothing on any network. rs-matter's own
//! cluster handlers, wired as rs-matter's examples wire them, with its test
//! credentials (the CHIP SDK's example ones, no real device's).

#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::net::{SocketAddr, UdpSocket};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rand::Rng;
use rs_matter::crypto::{Crypto, default_crypto};
use rs_matter::dm::clusters::app::color_control::{
    self, ColorCapabilitiesBitmap, ColorControlHooks, SetDeviceColor,
};
use rs_matter::dm::clusters::app::level_control::{self, LevelControlHooks};
use rs_matter::dm::clusters::app::on_off::{self, OnOffHooks};
use rs_matter::dm::clusters::decl::color_control as cc;
use rs_matter::dm::clusters::decl::level_control::{
    AttributeId, CommandId, FULL_CLUSTER as LEVEL_FULL_CLUSTER, OptionsBitmap,
};
use rs_matter::dm::clusters::decl::on_off as oo;
use rs_matter::dm::clusters::desc::{self, ClusterHandler as _};
use rs_matter::dm::devices::DEV_TYPE_COLOR_TEMPERATURE_LIGHT;
use rs_matter::dm::devices::test::{DAC_PRIVKEY, TEST_DEV_ATT, TEST_DEV_COMM, TEST_DEV_DET};
use rs_matter::dm::{Async, Cluster, DataModel, Dataver, Endpoint, Node, endpoints};
use rs_matter::error::Error;
use rs_matter::im::subscriptions::DEFAULT_MAX_SUBSCRIPTIONS;
use rs_matter::im::{InteractionModel, InteractionModelState};
use rs_matter::persist::DummyKvBlobStore;
use rs_matter::respond::DefaultResponder;
use rs_matter::sc::pase::MAX_COMM_WINDOW_TIMEOUT_SECS;
use rs_matter::transport::MatterBuffers;
use rs_matter::transport::network::NoNetwork;
use rs_matter::utils::futures::{Coalesce, Either, select, select4};
use rs_matter::utils::init::InPlaceInit;
use rs_matter::{Matter, clusters, devices, root_endpoint, with};

/// rs-matter's test passcode.
pub const PASSCODE: u32 = 20202021;

pub struct OnOffLogic;

impl OnOffHooks for OnOffLogic {
    const CLUSTER: Cluster<'static> = oo::FULL_CLUSTER
        .with_revision(6)
        .with_features(oo::Feature::LIGHTING.bits())
        .with_attrs(with!(
            required;
            oo::AttributeId::OnOff
            | oo::AttributeId::GlobalSceneControl
            | oo::AttributeId::OnTime
            | oo::AttributeId::OffWaitTime
            | oo::AttributeId::StartUpOnOff
        ))
        .with_cmds(with!(
            oo::CommandId::Off
                | oo::CommandId::On
                | oo::CommandId::Toggle
                | oo::CommandId::OffWithEffect
                | oo::CommandId::OnWithRecallGlobalScene
                | oo::CommandId::OnWithTimedOff
        ));

    fn set_on_off(&self, _on: bool) {}

    async fn handle_off_with_effect(&self, _effect: on_off::EffectVariantEnum) {}
}

pub struct LevelLogic;

impl LevelControlHooks for LevelLogic {
    const MIN_LEVEL: u8 = 1;
    const MAX_LEVEL: u8 = 254;
    const FASTEST_RATE: u8 = 50;
    const ON_LEVEL: Option<u8> = None;
    const OPTIONS: OptionsBitmap = OptionsBitmap::empty();
    const CURRENT_LEVEL: Option<u8> = Some(127);
    const CLUSTER: Cluster<'static> = LEVEL_FULL_CLUSTER
        .with_features(
            level_control::Feature::LIGHTING.bits() | level_control::Feature::ON_OFF.bits(),
        )
        .with_attrs(with!(
            required;
            AttributeId::CurrentLevel
            | AttributeId::RemainingTime
            | AttributeId::MinLevel
            | AttributeId::MaxLevel
            | AttributeId::OnOffTransitionTime
            | AttributeId::OnLevel
            | AttributeId::OnTransitionTime
            | AttributeId::OffTransitionTime
            | AttributeId::DefaultMoveRate
            | AttributeId::Options
            | AttributeId::StartUpCurrentLevel
        ))
        .with_cmds(with!(
            CommandId::MoveToLevel
                | CommandId::Move
                | CommandId::Step
                | CommandId::Stop
                | CommandId::MoveToLevelWithOnOff
                | CommandId::MoveWithOnOff
                | CommandId::StepWithOnOff
                | CommandId::StopWithOnOff
        ));

    fn set_device_level(&self, level: u8) -> Result<Option<u8>, ()> {
        Ok(Some(level))
    }
}

pub struct WhiteToneLogic;

impl ColorControlHooks for WhiteToneLogic {
    const CLUSTER: Cluster<'static> = cc::FULL_CLUSTER
        .with_features(cc::Feature::COLOR_TEMPERATURE.bits())
        .with_attrs(with!(
            required;
            cc::AttributeId::RemainingTime
                | cc::AttributeId::ColorTemperatureMireds
                | cc::AttributeId::ColorTempPhysicalMinMireds
                | cc::AttributeId::ColorTempPhysicalMaxMireds
                | cc::AttributeId::CoupleColorTempToLevelMinMireds
                | cc::AttributeId::StartUpColorTemperatureMireds
        ))
        .with_cmds(with!(
            cc::CommandId::MoveToColorTemperature
                | cc::CommandId::MoveColorTemperature
                | cc::CommandId::StepColorTemperature
                | cc::CommandId::StopMoveStep
        ));

    const COLOR_CAPABILITIES: ColorCapabilitiesBitmap = ColorCapabilitiesBitmap::COLOR_TEMPERATURE;
    // 6536 K to 2000 K.
    const COLOR_TEMP_PHYSICAL_MIN_MIREDS: u16 = 153;
    const COLOR_TEMP_PHYSICAL_MAX_MIREDS: u16 = 500;
    const COLOR: Option<SetDeviceColor> = Some(SetDeviceColor::ColorTemperature { mireds: 370 });

    fn set_device_color(&self, _target: SetDeviceColor) -> Result<(), ()> {
        Ok(())
    }
}

const NODE: Node<'static> = Node {
    endpoints: &[
        root_endpoint!(eth),
        Endpoint::new(
            1,
            devices!(DEV_TYPE_COLOR_TEMPERATURE_LIGHT),
            clusters!(
                desc::DescHandler::CLUSTER,
                OnOffLogic::CLUSTER,
                LevelLogic::CLUSTER,
                WhiteToneLogic::CLUSTER
            ),
        ),
    ],
};

fn data_model<'a>(
    matter: &'a Matter<'a>,
    mut rand: impl Rng + Copy,
    on_off: &'a on_off::OnOffHandler<'a, OnOffLogic, LevelLogic>,
    level: &'a level_control::LevelControlHandler<'a, LevelLogic, OnOffLogic>,
    color: &'a color_control::ColorControlHandler<'a, WhiteToneLogic, OnOffLogic, LevelLogic>,
) -> impl DataModel + 'a {
    (
        NODE,
        endpoints::EthSysHandlerBuilder::new()
            .build(matter, rand)
            .chain(
                |e, c| e == 1 && c == desc::DescHandler::CLUSTER.id,
                Async(desc::DescHandler::new(Dataver::new_rand(&mut rand)).adapt()),
            )
            .chain(
                |e, c| e == 1 && c == OnOffLogic::CLUSTER.id,
                Async(on_off::HandlerAdaptor(on_off)),
            )
            .chain(
                |e, c| e == 1 && c == LevelLogic::CLUSTER.id,
                Async(level_control::HandlerAdaptor(level)),
            )
            .chain(
                |e, c| e == 1 && c == WhiteToneLogic::CLUSTER.id,
                Async(color_control::HandlerAdaptor(color)),
            ),
    )
}

/// A running virtual light. Stopped when dropped.
pub struct VirtualLight {
    pub address: SocketAddr,
    stop: Arc<AtomicBool>,
    fabrics: Arc<std::sync::atomic::AtomicUsize>,
    admins: Arc<std::sync::Mutex<Vec<u64>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl VirtualLight {
    /// Starts it on `[::1]` on a free port, its commissioning window open.
    pub fn start() -> Self {
        let socket = UdpSocket::bind("[::1]:0").unwrap();
        let address = socket.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let fabrics = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let admins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (stop2, fabrics2, admins2) = (stop.clone(), fabrics.clone(), admins.clone());
        let thread = std::thread::Builder::new()
            .name("virtual-light".into())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let _ = futures_lite::future::block_on(run(socket, stop2, fabrics2, admins2));
            })
            .unwrap();
        Self {
            address,
            stop,
            fabrics,
            admins,
            thread: Some(thread),
        }
    }

    /// How many fabrics the light has (its own count, checked every 100 ms).
    pub fn fabrics(&self) -> usize {
        self.fabrics.load(Ordering::SeqCst)
    }

    /// The subjects its access lists give Administer to, on every fabric.
    pub fn admins(&self) -> Vec<u64> {
        self.admins.lock().unwrap().clone()
    }
}

impl Drop for VirtualLight {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

async fn run(
    socket: UdpSocket,
    stop: Arc<AtomicBool>,
    fabrics: Arc<std::sync::atomic::AtomicUsize>,
    admins: Arc<std::sync::Mutex<Vec<u64>>>,
) -> Result<(), Error> {
    let port = socket.local_addr().map(|a| a.port()).unwrap_or(5540);
    let matter = Box::<Matter>::init(Matter::init(
        &TEST_DEV_DET,
        TEST_DEV_COMM,
        &TEST_DEV_ATT,
        port,
    ))
    .expect("memory");
    let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), DAC_PRIVKEY);
    let mut rand = crypto.rand()?;
    let buffers = Box::<MatterBuffers>::init(MatterBuffers::init()).expect("memory");
    let state = Box::<InteractionModelState<DEFAULT_MAX_SUBSCRIPTIONS, 0>>::init(
        InteractionModelState::init(),
    )
    .expect("memory");

    let on_off = on_off::OnOffHandler::new(
        Dataver::new_rand(&mut rand),
        1,
        rs_matter::persist::VENDOR_KEYS_START + 0x10,
        OnOffLogic,
    );
    let level = level_control::LevelControlHandler::new(
        Dataver::new_rand(&mut rand),
        1,
        rs_matter::persist::VENDOR_KEYS_START + 0x11,
        LevelLogic,
    );
    let color = color_control::ColorControlHandler::new(
        Dataver::new_rand(&mut rand),
        1,
        rs_matter::persist::VENDOR_KEYS_START + 0x12,
        WhiteToneLogic,
    );
    on_off.init(Some(&level));
    level.init(Some(&on_off));
    color.init(Some(&on_off));

    let kv = matter.kv(DummyKvBlobStore);
    let im = InteractionModel::new(
        &matter,
        &crypto,
        &*buffers,
        data_model(&matter, rand, &on_off, &level, &color),
        &kv,
        &*state,
    );
    matter.open_basic_comm_window(MAX_COMM_WINDOW_TIMEOUT_SECS, &crypto, &())?;
    let socket = async_io::Async::new(socket).expect("nonblocking");
    let responder = DefaultResponder::new(&im);

    let watch = async {
        loop {
            if stop.load(Ordering::SeqCst) {
                return Ok::<(), Error>(());
            }
            let count = matter.with_state(|s| s.fabrics.iter().count());
            fabrics.store(count, Ordering::SeqCst);
            let subjects = matter.with_state(|s| {
                s.fabrics
                    .iter()
                    .flat_map(|f| f.acl_iter())
                    .filter(|e| e.privilege().contains(rs_matter::dm::Privilege::A))
                    .flat_map(|e| {
                        e.subjects()
                            .into_option()
                            .map(|s| s.to_vec())
                            .unwrap_or_default()
                    })
                    .collect::<Vec<u64>>()
            });
            *admins.lock().unwrap() = subjects;
            async_io::Timer::after(std::time::Duration::from_millis(100)).await;
        }
    };
    let stack = select4(
        matter.run(&crypto, &socket, &socket, NoNetwork),
        responder.run::<4, 4>(),
        im.run(),
        core::future::pending::<Result<(), Error>>(),
    )
    .coalesce();
    match select(pin!(stack), pin!(watch)).await {
        Either::First(r) | Either::Second(r) => r,
    }
}
