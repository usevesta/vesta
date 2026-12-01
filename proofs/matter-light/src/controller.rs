//! The controller: what VESTA's Hub would run. It makes a fabric of its own,
//! commissions the light into it over IP (PASE with the passcode, then the
//! operational certificate, then CASE), and switches it, reading its state
//! back after each command.
//!
//! What a real Hub adds and this proof leaves out, on purpose:
//! - keeping the fabric (root and operational keys, IPK, node ids) across
//!   restarts: here everything lives in memory and dies with the process;
//! - verifying the device's attestation: rs-matter 0.5.1's commissioner has
//!   no verification yet and only accepts `allow_test_attestation`;
//! - mDNS: the light's operational address is given by hand.

use core::num::NonZeroU8;
use core::pin::pin;
use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6, UdpSocket};

use log::info;
use static_cell::StaticCell;

use rs_matter::Matter;
use rs_matter::cert::r#gen::VALID_FOREVER;
use rs_matter::cert::{MAX_CERT_TLV_AND_ASN1_LEN, MAX_CERT_TLV_LEN};
use rs_matter::crypto::{
    CanonAeadKey, CanonPkcSecretKey, Crypto, Rng as _, SecretKey, SigningSecretKey, default_crypto,
};
use rs_matter::dm::clusters::app::on_off::OnOffClient as _;
use rs_matter::dm::devices::test::{DAC_PRIVKEY, TEST_DEV_ATT, TEST_DEV_COMM, TEST_DEV_DET};
use rs_matter::error::{Error, ErrorCode};
use rs_matter::onboard::cac::{IcacGenerator, RcacGenerator};
use rs_matter::onboard::noc::NocGenerator;
use rs_matter::onboard::{CommissionOptions, CommissionStep, Commissioner};
use rs_matter::sc::ExchangeInitiator as _;
use rs_matter::transport::exchange::Exchange;
use rs_matter::transport::network::mdns::{DottedName, MdnsRemoteService};
use rs_matter::transport::network::{Address, IpAddr, MatterRemoteService, NoNetwork};
use rs_matter::utils::futures::{Either, Either3, select, select3};
use rs_matter::utils::init::InitMaybeUninit;
use rs_matter::utils::storage::String;
use rs_matter::utils::timers::{Duration, Timer};

use crate::LIGHT_ENDPOINT;

/// The fabric's id. A Hub would pick a random one per home.
const FABRIC_ID: u64 = 1;
/// The controller's own node id on its fabric.
const CONTROLLER_NODE_ID: u64 = 112233;
/// The node id the light gets on the fabric.
const LIGHT_NODE_ID: u64 = 0x1001;
/// The CSA's test vendor id (a Hub would use the project's own, once it has one).
const ADMIN_VENDOR_ID: u16 = 0xFFF1;

const STEP_TIMEOUT_SECS: u64 = 60;

static CTRL_MATTER: StaticCell<Matter> = StaticCell::new();

/// What the proof observed, in order: the state read back after each step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub fabric_index_on_light: u8,
    pub light_node_id: u64,
    pub readings: Vec<(&'static str, bool)>,
}

/// Commission the light at `light` with `passcode`, then switch it on and off,
/// reading `OnOff` back after each command.
pub async fn run(light: SocketAddrV6, passcode: u32) -> Result<Outcome, Error> {
    // Loopback only, any free port.
    let socket = async_io::Async::<UdpSocket>::bind(SocketAddr::V6(SocketAddrV6::new(
        Ipv6Addr::LOCALHOST,
        0,
        0,
        0,
    )))
    .map_err(|_| ErrorCode::NoNetworkInterface)?;

    // The Hub is itself a Matter node on its fabric. The "device" data it is
    // initialised with (test fixtures here) is never shown to anyone: nothing
    // commissions the controller.
    let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), DAC_PRIVKEY);
    let matter = CTRL_MATTER.uninit().init_with(Matter::init(
        &TEST_DEV_DET,
        TEST_DEV_COMM,
        &TEST_DEV_ATT,
        0,
    ));

    let transport = pin!(matter.run(&crypto, &socket, &socket, NoNetwork));
    let resolver = pin!(resolve_by_hand(matter, LIGHT_NODE_ID, light));
    let flow = pin!(flow(matter, &crypto, light, passcode));

    match select3(transport, resolver, flow).await {
        Either3::First(r) => {
            r?;
            Err(ErrorCode::NoExchange.into())
        }
        Either3::Second(never) => match never {},
        Either3::Third(outcome) => outcome,
    }
}

async fn flow<C: Crypto>(
    matter: &Matter<'_>,
    crypto: &C,
    light: SocketAddrV6,
    passcode: u32,
) -> Result<Outcome, Error> {
    // ---- The home's fabric: root (RCAC), intermediate (ICAC) ----
    // In a Hub these are made once per home and kept (see matter.md, "The keys").
    let mut rcac_buf = [0u8; MAX_CERT_TLV_AND_ASN1_LEN];
    let mut rcac_gen = RcacGenerator::new(&mut rcac_buf);
    let (rcac_priv, rcac) = rcac_gen.generate(crypto, FABRIC_ID, VALID_FOREVER)?;
    let mut icac_buf = [0u8; MAX_CERT_TLV_AND_ASN1_LEN];
    let mut icac_gen = IcacGenerator::new(&mut icac_buf);
    let (icac_priv, icac) =
        icac_gen.generate(crypto, rcac_priv.reference(), rcac, VALID_FOREVER)?;
    drop(rcac_priv);

    let mut noc_buf = [0u8; MAX_CERT_TLV_AND_ASN1_LEN];
    let mut nocs = NocGenerator::create(icac_priv.reference(), rcac, icac, &mut noc_buf)?;

    // ---- The controller's own operational identity on that fabric ----
    let key = crypto.generate_secret_key()?;
    let mut csr_buf = [0u8; 256];
    let csr = key.csr(&mut csr_buf)?;
    let mut key_canon = CanonPkcSecretKey::new();
    key.write_canon(&mut key_canon)?;
    let noc = nocs.generate(crypto, csr, CONTROLLER_NODE_ID, &[], VALID_FOREVER)?;

    let mut ipk = CanonAeadKey::new();
    crypto.rand()?.fill_bytes(ipk.access_mut());

    let fab_idx = matter.with_state(|state| {
        state
            .fabrics
            .add(
                crypto,
                key_canon.reference(),
                rcac,
                noc,
                icac,
                Some(ipk.reference()),
                ADMIN_VENDOR_ID,
                CONTROLLER_NODE_ID,
            )
            .map(|f| f.fab_idx())
    })?;
    info!("controller: fabric {FABRIC_ID:#x} made, controller node {CONTROLLER_NODE_ID:#x}");

    // ---- Commissioning: PASE, ArmFailSafe … AddNOC; then CASE + CommissioningComplete ----
    let mut scratch = [0u8; MAX_CERT_TLV_LEN];
    let mut commissioner = Commissioner::new(matter, crypto, fab_idx, &mut nocs, &mut scratch);
    let opts = CommissionOptions {
        // The only mode rs-matter 0.5.1 has: no attestation verification.
        allow_test_attestation: true,
        ..CommissionOptions::default()
    };

    let phase1 = with_timeout(
        "commission (PASE … AddNOC)",
        commissioner.commission(
            Address::Udp(SocketAddr::V6(light)),
            passcode,
            &opts,
            LIGHT_NODE_ID,
            VALID_FOREVER,
            &Steps,
        ),
    )
    .await?;
    info!(
        "controller: phase 1 done, the light gave our fabric its slot {}",
        phase1.fabric_index
    );

    with_timeout(
        "complete (CASE + CommissioningComplete)",
        commissioner.complete_via_case(&phase1, &Steps),
    )
    .await?;
    info!("controller: the light is commissioned into our fabric as node {LIGHT_NODE_ID:#x}");

    // ---- Use: read, on, read, off, read; each over the CASE session ----
    let mut readings = Vec::new();
    readings.push((
        "after commissioning",
        read_on_off(matter, crypto, fab_idx).await?,
    ));
    switch(matter, crypto, fab_idx, true).await?;
    readings.push(("after On", read_on_off(matter, crypto, fab_idx).await?));
    switch(matter, crypto, fab_idx, false).await?;
    readings.push(("after Off", read_on_off(matter, crypto, fab_idx).await?));

    Ok(Outcome {
        fabric_index_on_light: phase1.fabric_index.get(),
        light_node_id: LIGHT_NODE_ID,
        readings,
    })
}

async fn read_on_off<C: Crypto>(
    matter: &Matter<'_>,
    crypto: &C,
    fab_idx: NonZeroU8,
) -> Result<bool, Error> {
    let exchange = Exchange::initiate(matter, crypto, fab_idx, LIGHT_NODE_ID).await?;
    let on = with_timeout("read OnOff", exchange.on_off().on_off_read(LIGHT_ENDPOINT)).await?;
    info!("controller: read OnOff = {on}");
    Ok(on)
}

async fn switch<C: Crypto>(
    matter: &Matter<'_>,
    crypto: &C,
    fab_idx: NonZeroU8,
    on: bool,
) -> Result<(), Error> {
    let exchange = Exchange::initiate(matter, crypto, fab_idx, LIGHT_NODE_ID).await?;
    if on {
        with_timeout("invoke On", exchange.on_off().on(LIGHT_ENDPOINT)).await?;
    } else {
        with_timeout("invoke Off", exchange.on_off().off(LIGHT_ENDPOINT)).await?;
    }
    info!("controller: invoked {}", if on { "On" } else { "Off" });
    Ok(())
}

async fn with_timeout<T>(
    what: &str,
    fut: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    let fut = pin!(fut);
    let timeout = pin!(Timer::after(Duration::from_secs(STEP_TIMEOUT_SECS)));
    match select(fut, timeout).await {
        Either::First(r) => r,
        Either::Second(()) => {
            log::error!("controller: {what} timed out after {STEP_TIMEOUT_SECS} s");
            Err(ErrorCode::RxTimeout.into())
        }
    }
}

/// Operational discovery answered by hand: when the stack asks where node
/// `node_id` of our fabric is, answer `addr`. A Hub would browse mDNS (DNS-SD
/// `_matter._tcp`) on the home network instead; this proof keeps everything
/// on loopback, so nothing is browsed or announced.
async fn resolve_by_hand(
    matter: &Matter<'_>,
    node_id: u64,
    addr: SocketAddrV6,
) -> core::convert::Infallible {
    let responder = matter.transport().mdns_responder();
    loop {
        let service = responder.wait_resolve_request().await;
        let MatterRemoteService::Operational { node_id: asked, .. } = &service else {
            continue;
        };
        if *asked != node_id {
            continue;
        }
        let mut name = String::<128>::new();
        service.instance_name(&mut name);
        info!("controller: where is node {node_id:#x}? answered by hand: {addr}");
        matter.transport().try_deposit_mdns_resolve(
            &MdnsRemoteService {
                instance_name: DottedName(name.as_str()),
                port: Some(addr.port()),
                addrs: core::iter::once(IpAddr::V6(*addr.ip())),
                txt: core::iter::empty(),
                scope_id: 0,
            },
            &[],
        );
    }
}

/// Logs each commissioning step, as a Hub would show progress.
struct Steps;

impl rs_matter::onboard::CommissionHooks for &Steps {
    fn step(&self, step: CommissionStep) {
        info!("controller: commissioning step {step:?}");
    }
}
