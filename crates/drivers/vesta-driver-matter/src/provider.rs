//! "It's already in another app" (`matter.md`, section 1; the owner's D2):
//! a device the household uses in another app, shared from it with the
//! 11-digit number that app shows, added to the home's fabric as one more
//! administrator, over the home network alone.
//!
//! On today's provider seam (`accounts.md`), which `new-devices.md`'s
//! contract extends. What waits for that contract (`new-devices.md`,
//! section 6, "What it leaves open for Matter"), and is stubbed here:
//! - **the way**: `AddWay::Shared` puts this under "It's already in another
//!   app"; until then the provider has a brand-free name, and no app offers
//!   it (`vesta_drivers::matter_providers`);
//! - **the code step**: an `ask` with today's `code` input, not its own step;
//! - **Matter's outcomes** (wrong number, window closed, device full, can't
//!   verify, refused by the device): today's closest [`AccountFailure`], the
//!   exact outcome in the Hub's log;
//! - **"Add anyway" with the settings PIN** (D3): a device that cannot be
//!   verified is refused for now, as no step can check the PIN yet;
//! - **rollback** (the contract's `cancel`): done here when the flow is
//!   dropped holding a device it added but did not hand over.
//!
//! The words are the ones written down in `matter.md`, "The screens still to
//! build"; none of them says Matter (D6).

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use rs_matter::pairing::qr::QrPayload;
use vesta_core::account::{
    AccountFailure, AccountFlow, AccountInput, AccountInputKind, AccountProvider,
    AccountProviderInfo, FlowStep, FoundStatus, FoundThing, LocalizedText,
};
use vesta_core::{DeviceConfig, DeviceId, EndpointType, RoomId};

use crate::commission::{Added, NotAdded, Unverified};
use crate::config::{MatterConfig, MatterEndpoint};
use crate::controller::{ControllerError, MatterController};
use crate::discover::Finder;
use crate::endpoints_from;

/// Stable and opaque to the panel; brand-free.
pub const PROVIDER_ID: &str = "shared_device";
/// How long the home network is listened to for the device.
const LOOKING: Duration = Duration::from_secs(6);
/// The one thing a code adds.
const THE_DEVICE: &str = "device";
/// The number with its separators ("3497-011-2332"), or the 21-digit form.
const MAX_CODE_CHARS: u16 = 27;

/// Adds a device shared from another app, by its number.
pub struct SharedDevices {
    controller: Arc<MatterController>,
    finder: Arc<dyn Finder>,
    trust: Trust,
}

/// Which makers' roots a device is checked against.
#[derive(Debug, Clone, Copy)]
enum Trust {
    /// The roots shipped with this version: every real home.
    Shipped,
    /// The CHIP SDK's test root and test material: virtual devices.
    #[cfg(feature = "test-support")]
    TestDevices,
}

impl SharedDevices {
    pub fn new(controller: Arc<MatterController>, finder: Arc<dyn Finder>) -> Self {
        Self {
            controller,
            finder,
            trust: Trust::Shipped,
        }
    }

    /// Tests with virtual devices: checked against the CHIP SDK's test root.
    #[cfg(feature = "test-support")]
    pub fn for_test_devices(controller: Arc<MatterController>, finder: Arc<dyn Finder>) -> Self {
        Self {
            controller,
            finder,
            trust: Trust::TestDevices,
        }
    }
}

fn text(en: &str, es: &str) -> LocalizedText {
    LocalizedText::new(en, es)
}

#[async_trait]
impl AccountProvider for SharedDevices {
    fn info(&self) -> AccountProviderInfo {
        AccountProviderInfo {
            id: PROVIDER_ID.to_owned(),
            // Stub: `AddWay::Shared` replaces this with the panel's own
            // words ("It's already in another app").
            name: "VESTA".to_owned(),
            summary: text(
                "Something already in another app, with the number that app shows",
                "Algo que ya está en otra app, con el número que te muestra esa app",
            ),
        }
    }

    async fn begin(
        &self,
        existing: Vec<DeviceConfig>,
    ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
        Ok(Box::new(SharedFlow {
            controller: Arc::clone(&self.controller),
            finder: Arc::clone(&self.finder),
            trust: self.trust,
            taken: existing.iter().map(|d| d.id.as_str().to_owned()).collect(),
            phase: Phase::Asking(None),
            stage: Arc::new(AtomicU8::new(Stage::Looking as u8)),
        }))
    }
}

/// Where the work is, for the panel's sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Stage {
    Looking = 0,
    Adding = 1,
}

/// What the work ended with.
enum Outcome {
    Added(Box<Found>),
    /// Every device that answered refused the number.
    WrongNumber,
    Failed(AccountFailure),
}

/// The device, on the home's fabric, not yet handed to the home.
struct Found {
    added: Added,
    endpoints: Vec<MatterEndpoint>,
}

enum Phase {
    Asking(Option<AccountFailure>),
    Working(tokio::task::JoinHandle<Outcome>),
    Review(Box<Found>),
    Failed(AccountFailure),
    /// Handed over: the home owns it now.
    Done,
}

struct SharedFlow {
    controller: Arc<MatterController>,
    finder: Arc<dyn Finder>,
    trust: Trust,
    taken: BTreeSet<String>,
    phase: Phase,
    stage: Arc<AtomicU8>,
}

impl SharedFlow {
    fn ask(error: Option<AccountFailure>) -> FlowStep {
        FlowStep::Ask {
            title: text("Add something from another app", "Añadir algo de otra app"),
            help: vec![
                text(
                    "Open the app where it works now and choose to share it with another app.",
                    "Abre la app donde funciona ahora y elige compartirlo con otra app.",
                ),
                text(
                    "It shows a number of 11 digits. Type it here within a few minutes.",
                    "Te mostrará un número de 11 cifras. Escríbelo aquí en unos minutos.",
                ),
            ],
            input: AccountInput {
                kind: AccountInputKind::Code,
                label: text("The 11-digit number", "El número de 11 cifras"),
                max_chars: MAX_CODE_CHARS,
                skip: None,
            },
            error,
        }
    }
}

#[async_trait]
impl AccountFlow for SharedFlow {
    async fn step(&mut self) -> FlowStep {
        if let Phase::Working(task) = &mut self.phase
            && task.is_finished()
        {
            self.phase = match task.await {
                Ok(Outcome::Added(found)) => Phase::Review(found),
                Ok(Outcome::WrongNumber) => Phase::Asking(Some(AccountFailure::WrongAnswer)),
                Ok(Outcome::Failed(reason)) => Phase::Failed(reason),
                Err(_) => Phase::Failed(AccountFailure::Other),
            };
        }
        match &self.phase {
            Phase::Asking(error) => Self::ask(*error),
            Phase::Working(_) => FlowStep::Working {
                title: if self.stage.load(Ordering::SeqCst) == Stage::Adding as u8 {
                    text("Adding it to your home…", "Añadiéndolo a tu casa…")
                } else {
                    text("Looking for it…", "Buscándolo…")
                },
            },
            Phase::Review(found) => FlowStep::Review {
                found: vec![FoundThing {
                    id: THE_DEVICE.to_owned(),
                    name: name_of(found),
                    kind: found
                        .endpoints
                        .first()
                        .map_or(EndpointType::Switch, |e| e.endpoint_type),
                    status: if found.endpoints.is_empty() {
                        FoundStatus::Unsupported
                    } else {
                        FoundStatus::Ready
                    },
                }],
            },
            Phase::Failed(reason) => FlowStep::Failed { reason: *reason },
            Phase::Done => FlowStep::Failed {
                reason: AccountFailure::Gone,
            },
        }
    }

    async fn answer(&mut self, value: &str) -> Result<(), AccountFailure> {
        if !matches!(self.phase, Phase::Asking(_)) {
            return Err(AccountFailure::Other);
        }
        // The check digit catches a typo before anything is sent.
        let code = QrPayload::<()>::parse_pairing_code(value.trim())
            .map_err(|_| AccountFailure::WrongAnswer)?;
        let (short, passcode) = (code.short_discriminator(), code.passcode());
        let (controller, finder, stage, trust) = (
            Arc::clone(&self.controller),
            Arc::clone(&self.finder),
            Arc::clone(&self.stage),
            self.trust,
        );
        stage.store(Stage::Looking as u8, Ordering::SeqCst);
        self.phase = Phase::Working(tokio::spawn(async move {
            let candidates = finder.commissionable(short, LOOKING).await;
            stage.store(Stage::Adding as u8, Ordering::SeqCst);
            add_first(&controller, &candidates, passcode, trust).await
        }));
        Ok(())
    }

    async fn finish(&mut self, chosen: &[String]) -> Result<Vec<DeviceConfig>, AccountFailure> {
        if chosen.iter().any(|id| id != THE_DEVICE) {
            return Err(AccountFailure::Other);
        }
        let Phase::Review(found) = &self.phase else {
            return Err(AccountFailure::Gone);
        };
        if found.endpoints.is_empty() {
            return Err(AccountFailure::Other);
        }
        let name = name_of(found);
        let id = free_id(&name, &self.taken).ok_or(AccountFailure::SaveFailed)?;
        let config = serde_json::to_value(MatterConfig {
            node_id: found.added.node_id,
            fabric_index: found.added.fabric_index,
            verified: found.added.verified,
            address: Some(found.added.address),
            endpoints: found.endpoints.clone(),
        })
        .map_err(|_| AccountFailure::SaveFailed)?;
        let entry: DeviceConfig = serde_json::from_value(serde_json::json!({
            "id": id.as_str(),
            "name": name,
            "driver": crate::DRIVER,
            "config": config,
        }))
        .map_err(|_| AccountFailure::SaveFailed)?;
        self.phase = Phase::Done;
        Ok(vec![entry])
    }
}

impl Drop for SharedFlow {
    /// A device added to the home's fabric but never handed over (the
    /// person left, the session timed out, the kind cannot be shown) has
    /// VESTA taken off it again, so nothing is left behind on it.
    fn drop(&mut self) {
        let phase = std::mem::replace(&mut self.phase, Phase::Done);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let controller = Arc::clone(&self.controller);
        match phase {
            Phase::Review(found) => {
                runtime.spawn(take_off(controller, found.added.node_id));
            }
            Phase::Working(task) => {
                runtime.spawn(async move {
                    if let Ok(Outcome::Added(found)) = task.await {
                        take_off(controller, found.added.node_id).await;
                    }
                });
            }
            Phase::Asking(_) | Phase::Failed(_) | Phase::Done => {}
        }
    }
}

async fn take_off(controller: Arc<MatterController>, node_id: u64) {
    if let Err(error) = controller.remove(node_id).await {
        tracing::warn!(%error, "a device added but not kept could not be released");
    }
}

/// Tries each device that answered, in turn, until one takes the number.
async fn add_first(
    controller: &MatterController,
    candidates: &[SocketAddr],
    passcode: u32,
    trust: Trust,
) -> Outcome {
    if candidates.is_empty() {
        return Outcome::Failed(AccountFailure::NothingFound);
    }
    for address in candidates {
        // Stub (D3): refused until a step can ask for the settings PIN.
        let added = match trust {
            Trust::Shipped => {
                controller
                    .commission(*address, passcode, Unverified::Refuse)
                    .await
            }
            #[cfg(feature = "test-support")]
            Trust::TestDevices => {
                controller
                    .commission_with(
                        *address,
                        passcode,
                        crate::testing::test_roots(),
                        crate::Policy::TestDevices,
                        Unverified::Refuse,
                    )
                    .await
            }
        };
        match added {
            Ok(added) => {
                let endpoints = match controller.describe(added.node_id).await {
                    Ok(described) => endpoints_from(&described),
                    Err(error) => {
                        tracing::warn!(%error, "an added device could not be described");
                        let _ = controller.remove(added.node_id).await;
                        return Outcome::Failed(AccountFailure::Other);
                    }
                };
                return Outcome::Added(Box::new(Found { added, endpoints }));
            }
            // Not this one (or not the number): the next.
            Err(NotAdded::NoSession(error)) => {
                tracing::info!(%error, "a device that answered did not take the number");
            }
            Err(NotAdded::NotVerified(verdict)) => {
                tracing::warn!(
                    ?verdict,
                    "a device was not added: VESTA could not verify it"
                );
                return Outcome::Failed(AccountFailure::Other);
            }
            Err(NotAdded::Controller(ControllerError::Timeout)) => {
                tracing::warn!("adding a device ran out of time");
                return Outcome::Failed(AccountFailure::Expired);
            }
            Err(NotAdded::Controller(error)) => {
                tracing::warn!(%error, "a device refused to be added");
                return Outcome::Failed(AccountFailure::Other);
            }
        }
    }
    Outcome::WrongNumber
}

/// The device's first name: its maker's product name, else what it is.
fn name_of(found: &Found) -> String {
    found.added.product_name.clone().unwrap_or_else(|| {
        found
            .endpoints
            .first()
            .map_or_else(|| "Device".to_owned(), |e| e.name.clone())
    })
}

/// A free device id from `name` (`smart_plug`, then `_2`, …).
fn free_id(name: &str, taken: &BTreeSet<String>) -> Option<DeviceId> {
    let room = vesta_core::room::id_for_name(name, |id: &RoomId| taken.contains(id.as_str()))?;
    DeviceId::new(room.as_str()).ok()
}
