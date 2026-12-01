//! Adding a device to the home's fabric: VESTA's own first phase of
//! commissioning, built on rs-matter's public API (`matter.md`, sections 3
//! and 7; step 2 of the plan).
//!
//! rs-matter's commissioner cannot check a device is genuine at the right
//! moment, nor the device's signature over its CSR, nor name the panels'
//! tag as the device's administrator. This does all three, in the order
//! Matter sets:
//!
//! 1. PASE with the passcode (rs-matter);
//! 2. the device's Basic Information `VendorID` and `ProductID`, over PASE;
//! 3. `ArmFailSafe`: from here, anything that goes wrong rolls the device
//!    back;
//! 4. attestation: `AttestationRequest` with a fresh nonce, the DAC and the
//!    PAI (`CertificateChainRequest`), checked by [`attest::verify`] **before
//!    anything is installed on the device**. A device that is not verified
//!    goes on only if the caller decides so (the owner's decision D3: an
//!    admin with the settings PIN; never for a lock or an opener), else the
//!    fail-safe is disarmed and nothing is left on it;
//! 5. `CSRRequest`: the nonce echo, and for a verified device its signature
//!    over the CSR by the same attested key; the device's operational
//!    certificate signed by the home's intermediate;
//! 6. `AddTrustedRootCertificate`, then `AddNOC` naming the panels' CASE
//!    Authenticated Tag as the device's administrator;
//! 7. rs-matter's second phase: the device found on the home network, CASE,
//!    `CommissioningComplete`.

use std::net::SocketAddr;
use std::num::NonZeroU8;
use std::time::SystemTime;

use rs_matter::cert::MAX_CERT_TLV_AND_ASN1_LEN;
use rs_matter::cert::r#gen::VALID_FOREVER;
use rs_matter::crypto::{CanonPkcSecretKeyRef, Crypto, Rng as _};
use rs_matter::dm::clusters::decl::basic_information::BasicInformationClient as _;
use rs_matter::dm::clusters::decl::general_commissioning::{
    CommissioningErrorEnum, GeneralCommissioningClient as _,
};
use rs_matter::dm::clusters::decl::operational_credentials::{
    CertificateChainTypeEnum, NodeOperationalCertStatusEnum, OperationalCredentialsClient as _,
};
use rs_matter::onboard::noc::NocGenerator;
use rs_matter::onboard::{CommissionResult, Commissioner};
use rs_matter::sc::ExchangeInitiator as _;
use rs_matter::tlv::{FromTLV, OctetStr, TLVElement};
use rs_matter::transport::exchange::Exchange;
use rs_matter::transport::network::Address;

use crate::attest::{self, Evidence, Policy, Roots, Verdict};
use crate::controller::{ControllerError, Ctx};
use crate::fabric::PANELS_CAT;

/// How long the device keeps its fail-safe armed: the whole commissioning
/// must finish within it, or the device rolls back.
const FAIL_SAFE_SECS: u16 = 90;
/// The whole of adding a device, the household's answer included: past it
/// VESTA gives up, and the device rolls back at its fail-safe.
pub(crate) const COMMISSION_TIMEOUT_SECS: u64 = 120;
// The patched PASE (PBKDF iteration count bounded) is the one built:
// `vendor/rs-matter-sc/README.md`.
const _: () = rs_matter::sc::pase::VESTA_PATCHED;
/// A CASE Authenticated Tag as an access-control subject (Matter Core:
/// `0xFFFF_FFFD` in the upper 32 bits).
const CAT_SUBJECT_PREFIX: u64 = 0xFFFF_FFFD_0000_0000;
/// NOCSR elements: tag 1 the CSR, tag 2 its nonce.
const NOCSR_TAG_CSR: u8 = 1;
const NOCSR_TAG_NONCE: u8 = 2;

/// How long VESTA waits for the household's answer about a device that is
/// not verified: well within the device's fail-safe.
const DECISION_SECS: u64 = 60;

/// What to do with a device that is not verified (the owner's decision D3).
#[derive(Debug)]
pub enum Unverified {
    /// Refuse it: nothing is left on it.
    Refuse,
    /// Ask: the verdict goes out with a one-shot answer (`true`: add it
    /// anyway, marked unverified for good). No answer within a minute is a
    /// "no".
    Ask(tokio::sync::mpsc::UnboundedSender<Question>),
}

/// A device that is not verified, and the answer awaited.
#[derive(Debug)]
pub struct Question {
    pub verdict: Verdict,
    pub answer: tokio::sync::oneshot::Sender<bool>,
}

impl Unverified {
    async fn go_on(&self, verdict: &Verdict) -> bool {
        match self {
            Self::Refuse => false,
            Self::Ask(questions) => {
                let (answer, answered) = tokio::sync::oneshot::channel();
                if questions
                    .send(Question {
                        verdict: verdict.clone(),
                        answer,
                    })
                    .is_err()
                {
                    return false;
                }
                let deadline = rs_matter::utils::timers::Timer::after(
                    rs_matter::utils::timers::Duration::from_secs(DECISION_SECS),
                );
                match rs_matter::utils::futures::select(
                    std::pin::pin!(answered),
                    std::pin::pin!(deadline),
                )
                .await
                {
                    rs_matter::utils::futures::Either::First(Ok(yes)) => yes,
                    _ => false,
                }
            }
        }
    }
}

/// What happened to a device VESTA tried to add.
#[derive(Debug, Clone)]
pub struct Added {
    pub node_id: u64,
    /// The index the device gave the home's fabric.
    pub fabric_index: u8,
    pub address: SocketAddr,
    /// Verified, or added anyway (D3): kept with the device for good.
    pub verified: bool,
    pub vendor_id: u16,
    pub product_id: u16,
    /// The maker's name for the product, cleaned; `None` if it sent none.
    pub product_name: Option<String>,
}

/// Why a device was not added.
#[derive(Debug, thiserror::Error)]
pub enum NotAdded {
    /// Not verified, and the caller did not decide to go on: nothing was
    /// left on the device.
    #[error("the device was not added: {0:?}")]
    NotVerified(Verdict),
    /// No session with the device: it did not take the passcode, or did not
    /// answer (the panel: "check the number").
    #[error("no session with the device: {0}")]
    NoSession(ControllerError),
    #[error(transparent)]
    Controller(#[from] ControllerError),
}

impl From<rs_matter::error::Error> for NotAdded {
    fn from(error: rs_matter::error::Error) -> Self {
        Self::Controller(error.into())
    }
}

/// Adds the device at `address` with `passcode`; `unverified` says what to
/// do with a device that is not verified.
pub(crate) async fn commission<C: Crypto>(
    ctx: &Ctx<'_, C>,
    address: SocketAddr,
    passcode: u32,
    roots: &Roots,
    policy: Policy,
    unverified: &Unverified,
) -> Result<Added, NotAdded> {
    // 1. PASE.
    let pase = Exchange::establish_pase(ctx.matter, ctx.crypto, Address::Udp(address), passcode)
        .await
        .map_err(|error| NotAdded::NoSession(error.into()))?;
    let result = commission_over(ctx, pase, address, roots, policy, unverified).await;
    if result.is_err() {
        // Whatever happened, the device is rolled back and the session ends.
        let _ = disarm(ctx, pase).await;
        expire(ctx, pase);
    }
    result
}

async fn commission_over<C: Crypto>(
    ctx: &Ctx<'_, C>,
    pase: u32,
    address: SocketAddr,
    roots: &Roots,
    policy: Policy,
    unverified: &Unverified,
) -> Result<Added, NotAdded> {
    let on_pase = || Exchange::initiate_for_session(ctx.matter.transport(), ctx.crypto, pase);

    // 2. Who it says it is.
    let vendor_id = on_pase()?.basic_information().vendor_id_read(0).await?;
    let product_id = on_pase()?.basic_information().product_id_read(0).await?;
    // Its maker's name for it, as a first name the household then changes;
    // whatever the device sends is cleaned (`clean_name`).
    let product_name = on_pase()?
        .basic_information()
        .product_name_read_with(0, |name| name.ok().map(clean_name))
        .await
        .ok()
        .flatten()
        .flatten();

    // 3. The fail-safe.
    arm(ctx, pase, FAIL_SAFE_SECS).await?;

    // 4. Attestation, before anything is installed.
    let mut nonce = [0u8; 32];
    ctx.crypto.rand()?.fill_bytes(&mut nonce);
    let handle = on_pase()?
        .operational_credentials()
        .attestation_request(0, |request| {
            request.attestation_nonce(OctetStr::new(&nonce))?.end()
        })
        .await?;
    let (elements, signature) = {
        let response = handle.response()?;
        (
            response
                .attestation_elements()
                .map_err(tlv_error)?
                .0
                .to_vec(),
            response
                .attestation_signature()
                .map_err(tlv_error)?
                .0
                .to_vec(),
        )
    };
    handle.complete().await?;
    let dac = certificate(ctx, pase, CertificateChainTypeEnum::DACCertificate).await?;
    let pai = certificate(ctx, pase, CertificateChainTypeEnum::PAICertificate).await?;
    let challenge = challenge(ctx, pase)?;
    let verdict = attest::verify(
        ctx.crypto,
        roots,
        &Evidence {
            nonce: &nonce,
            challenge: &challenge,
            elements: &elements,
            signature: &signature,
            dac: &dac,
            pai: &pai,
            vendor_id,
            product_id,
            now: SystemTime::now(),
        },
        policy,
    );
    let genuine = match &verdict {
        Verdict::Verified(genuine) => Some(genuine.clone()),
        other => {
            tracing::warn!(verdict = ?other, "a Matter device was not verified");
            if !unverified.go_on(other).await {
                return Err(NotAdded::NotVerified(verdict));
            }
            // The answer took some of the fail-safe: armed again in full.
            arm(ctx, pase, FAIL_SAFE_SECS).await?;
            None
        }
    };

    // 5. Its operational key: the CSR, checked, then its certificate.
    let mut csr_nonce = [0u8; 32];
    ctx.crypto.rand()?.fill_bytes(&mut csr_nonce);
    let handle = on_pase()?
        .operational_credentials()
        .csr_request(0, |request| {
            request
                .csr_nonce(OctetStr::new(&csr_nonce))?
                .is_for_update_noc(None)?
                .end()
        })
        .await?;
    let (nocsr, nocsr_signature) = {
        let response = handle.response()?;
        (
            response.nocsr_elements().map_err(tlv_error)?.0.to_vec(),
            response
                .attestation_signature()
                .map_err(tlv_error)?
                .0
                .to_vec(),
        )
    };
    handle.complete().await?;
    if let Some(genuine) = &genuine {
        attest::verify_nocsr(genuine, &nocsr, &nocsr_signature, &challenge)
            .map_err(|failure| NotAdded::NotVerified(Verdict::Failed(failure)))?;
    }
    let root = TLVElement::new(&nocsr).structure().map_err(tlv_error)?;
    let csr =
        OctetStr::from_tlv(&root.ctx(NOCSR_TAG_CSR).map_err(tlv_error)?).map_err(tlv_error)?;
    let echo =
        OctetStr::from_tlv(&root.ctx(NOCSR_TAG_NONCE).map_err(tlv_error)?).map_err(tlv_error)?;
    if echo.0 != csr_nonce {
        return Err(ControllerError::Refused("the CSR's nonce".to_owned()).into());
    }

    let node_id = {
        let mut fabric = ctx.fabric.borrow_mut();
        ctx.store
            .next_node_id(&mut fabric)
            .map_err(ControllerError::from)?
    };
    let (icac_key, rcac, icac, ipk, vendor) = {
        let fabric = ctx.fabric.borrow();
        (
            zeroize::Zeroizing::new(*fabric.icac_key.bytes()),
            fabric.rcac.clone(),
            fabric.icac.clone(),
            fabric.ipk_bytes(),
            fabric.vendor_id,
        )
    };
    let mut noc_buf = [0u8; MAX_CERT_TLV_AND_ASN1_LEN];
    let mut nocs = NocGenerator::create(
        CanonPkcSecretKeyRef::new(&icac_key),
        &rcac,
        &icac,
        &mut noc_buf,
    )?;
    let noc = nocs
        .generate(ctx.crypto, csr.0, node_id, &[], VALID_FOREVER)?
        .to_vec();

    // 6. The home's root, then its certificate with the panels as admin.
    on_pase()?
        .operational_credentials()
        .add_trusted_root_certificate(0, |request| {
            request.root_ca_certificate(OctetStr::new(&rcac))?.end()
        })
        .await?;
    let handle = on_pase()?
        .operational_credentials()
        .add_noc(0, |request| {
            request
                .noc_value(OctetStr::new(&noc))?
                .icac_value(Some(OctetStr::new(&icac)))?
                .ipk_value(OctetStr::new(&ipk[..]))?
                .case_admin_subject(CAT_SUBJECT_PREFIX | u64::from(PANELS_CAT))?
                .admin_vendor_id(vendor)?
                .end()
        })
        .await?;
    let (status, index) = {
        let response = handle.response()?;
        (
            response.status_code().map_err(tlv_error)?,
            response.fabric_index().map_err(tlv_error)?,
        )
    };
    handle.complete().await?;
    if status != NodeOperationalCertStatusEnum::OK {
        // Told apart: a device with no room for another fabric says so.
        return Err(ControllerError::Refused(format!("AddNOC: {status:?}")).into());
    }
    let fabric_index = index
        .and_then(NonZeroU8::new)
        .ok_or_else(|| ControllerError::Refused("AddNOC without a fabric index".to_owned()))?;

    // 7. On the home network, over CASE.
    ctx.addresses.borrow_mut().insert(node_id, address);
    let mut scratch = [0u8; rs_matter::cert::MAX_CERT_TLV_LEN];
    let mut commissioner =
        Commissioner::new(ctx.matter, ctx.crypto, ctx.fab_idx, &mut nocs, &mut scratch);
    commissioner
        .complete_via_case(
            &CommissionResult {
                fabric_index,
                device_node_id: node_id,
                pase_session_id: pase,
            },
            &(),
        )
        .await?;

    Ok(Added {
        node_id,
        fabric_index: fabric_index.get(),
        address,
        verified: genuine.is_some(),
        vendor_id,
        product_id,
        product_name,
    })
}

async fn certificate<C: Crypto>(
    ctx: &Ctx<'_, C>,
    pase: u32,
    kind: CertificateChainTypeEnum,
) -> Result<Vec<u8>, NotAdded> {
    let handle = Exchange::initiate_for_session(ctx.matter.transport(), ctx.crypto, pase)?
        .operational_credentials()
        .certificate_chain_request(0, |request| request.certificate_type(kind)?.end())
        .await?;
    let certificate = handle
        .response()?
        .certificate()
        .map_err(tlv_error)?
        .0
        .to_vec();
    handle.complete().await?;
    Ok(certificate)
}

/// The PASE session's attestation challenge.
fn challenge<C: Crypto>(ctx: &Ctx<'_, C>, pase: u32) -> Result<Vec<u8>, NotAdded> {
    ctx.matter
        .with_state(|state| {
            state
                .sessions
                .iter()
                .find(|session| session.id() == pase)
                .and_then(|session| session.get_att_challenge())
                .map(|challenge| challenge.access().to_vec())
        })
        .ok_or_else(|| ControllerError::Matter("no attestation challenge".to_owned()).into())
}

/// Arms the fail-safe for `secs`: if commissioning is not complete by then,
/// the device rolls back whatever was installed.
async fn arm<C: Crypto>(ctx: &Ctx<'_, C>, pase: u32, secs: u16) -> Result<(), NotAdded> {
    let handle = Exchange::initiate_for_session(ctx.matter.transport(), ctx.crypto, pase)?
        .general_commissioning()
        .arm_fail_safe(0, |request| {
            request.expiry_length_seconds(secs)?.breadcrumb(0)?.end()
        })
        .await?;
    let code = handle.response()?.error_code().map_err(tlv_error)?;
    handle.complete().await?;
    if code != CommissioningErrorEnum::OK {
        return Err(ControllerError::Refused(format!("ArmFailSafe: {code:?}")).into());
    }
    Ok(())
}

/// Disarms the fail-safe: the device rolls back whatever was installed.
async fn disarm<C: Crypto>(ctx: &Ctx<'_, C>, pase: u32) -> Result<(), NotAdded> {
    arm(ctx, pase, 0).await
}

fn expire<C: Crypto>(ctx: &Ctx<'_, C>, pase: u32) {
    ctx.matter.with_state(|state| {
        state.sessions.remove_where(|session| session.id() == pase);
    });
}

/// A name a device sent: printable characters only, spaces collapsed, at
/// most 32 characters (Basic Information's own limit); `None` if nothing is
/// left.
pub(crate) fn clean_name(name: &str) -> Option<String> {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(32)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn tlv_error(error: impl std::fmt::Debug) -> NotAdded {
    NotAdded::Controller(ControllerError::Matter(format!("{error:?}")))
}
