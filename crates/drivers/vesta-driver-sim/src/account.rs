//! A made-up app to bring things in from, so "connect an app" can be tried
//! in the development loop and in tests without any real account.
//!
//! The sign-in walks through every kind of step: type a code (any six
//! characters or more; [`DemoApp::REFUSED_CODE`] is refused, to show the
//! error), a code to scan (nothing has to scan it: it is accepted on its
//! own a few seconds after it is first shown), a short "looking for your
//! things", then a list with one thing of every status. What is added are
//! ordinary simulated devices, so there are no secrets.

use std::time::Duration;

use serde_json::json;
use tokio::time::Instant;
use vesta_core::account::FlowStep;
use vesta_core::{
    AccountFailure, AccountFlow, AccountInput, AccountInputKind, AccountProvider,
    AccountProviderInfo, DeviceConfig, DeviceId, EndpointType, FoundStatus, FoundThing,
    LocalizedText, async_trait,
};

/// Shortest code the demo app accepts.
const MIN_CODE_CHARS: usize = 6;
/// What the code to scan says. Harmless: it leads nowhere.
const SCAN_PAYLOAD: &str = "vesta-demo:nothing-to-scan";

/// Seed of the first thing; the others count up from it.
const FIRST_SEED: u64 = 7_300;

/// One made-up thing of the demo app.
struct Thing {
    /// The device id it gets in the home; also how "already added" is
    /// recognised.
    device: &'static str,
    name: &'static str,
    kind: EndpointType,
    /// The simulated model, or `None` for a kind the home cannot show.
    model: Option<&'static str>,
    /// It never answers on the home network.
    missing: bool,
    /// Shown as already in the home even on a fresh one.
    always_added: bool,
}

const THINGS: [Thing; 6] = [
    Thing {
        device: "demo_desk_lamp",
        name: "Desk lamp",
        kind: EndpointType::Light,
        model: Some("light"),
        missing: false,
        always_added: false,
    },
    Thing {
        device: "demo_hall_plug",
        name: "Hall plug",
        kind: EndpointType::Outlet,
        model: Some("smart_plug"),
        missing: false,
        always_added: false,
    },
    Thing {
        device: "demo_study_blind",
        name: "Study blind",
        kind: EndpointType::WindowCovering,
        model: Some("blind"),
        missing: false,
        always_added: false,
    },
    Thing {
        device: "demo_porch_light",
        name: "Porch light",
        kind: EndpointType::Light,
        model: Some("light"),
        missing: false,
        always_added: true,
    },
    Thing {
        device: "demo_pet_feeder",
        name: "Pet feeder",
        kind: EndpointType::Sensor,
        model: None,
        missing: false,
        always_added: false,
    },
    Thing {
        device: "demo_garden_lights",
        name: "Garden lights",
        kind: EndpointType::Light,
        model: Some("light"),
        missing: true,
        always_added: false,
    },
];

/// The made-up app. Offered by `vesta-hubd --dev`, never by a real hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DemoApp {
    scan_wait: Duration,
    search_wait: Duration,
}

impl DemoApp {
    /// [`AccountProviderInfo::id`].
    pub const ID: &'static str = "demo_app";
    /// The one code that is refused, to show what a wrong answer looks like.
    pub const REFUSED_CODE: &'static str = "000000";

    /// The code to scan is accepted 4 s after it is first shown; looking
    /// for things takes 2 s more.
    pub const fn new() -> Self {
        Self::with_waits(Duration::from_secs(4), Duration::from_secs(2))
    }

    /// The same with other waits (tests use short ones).
    pub const fn with_waits(scan_wait: Duration, search_wait: Duration) -> Self {
        Self {
            scan_wait,
            search_wait,
        }
    }
}

impl Default for DemoApp {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AccountProvider for DemoApp {
    fn info(&self) -> AccountProviderInfo {
        AccountProviderInfo {
            id: Self::ID.to_owned(),
            name: "Demo app".to_owned(),
            summary: LocalizedText::new(
                "Made-up lights, plugs and blinds, to try this out",
                "Luces, enchufes y persianas de prueba, para ver cómo funciona",
            ),
            way: None,
        }
    }

    async fn begin(
        &self,
        existing: Vec<DeviceConfig>,
    ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
        Ok(Box::new(DemoFlow {
            app: *self,
            existing: existing.into_iter().map(|device| device.id).collect(),
            stage: Stage::Code { refused: false },
        }))
    }
}

enum Stage {
    Code {
        refused: bool,
    },
    /// The clock starts when the code is first shown.
    Scan {
        shown: Option<Instant>,
    },
    Review,
}

struct DemoFlow {
    app: DemoApp,
    existing: Vec<DeviceId>,
    stage: Stage,
}

impl DemoFlow {
    fn status(&self, thing: &Thing) -> FoundStatus {
        if thing.always_added || self.existing.iter().any(|id| id.as_str() == thing.device) {
            FoundStatus::AlreadyAdded
        } else if thing.model.is_none() {
            FoundStatus::Unsupported
        } else if thing.missing {
            FoundStatus::NotFound
        } else {
            FoundStatus::Ready
        }
    }

    fn found(&self) -> Vec<FoundThing> {
        THINGS
            .iter()
            .map(|thing| FoundThing {
                id: thing.device.to_owned(),
                name: thing.name.to_owned(),
                kind: thing.kind,
                status: self.status(thing),
                note: None,
            })
            .collect()
    }
}

#[async_trait]
impl AccountFlow for DemoFlow {
    async fn step(&mut self) -> FlowStep {
        match &mut self.stage {
            Stage::Code { refused } => FlowStep::Ask {
                title: LocalizedText::new(
                    "Type the code from the demo app",
                    "Escribe el código de la app de prueba",
                ),
                help: vec![
                    LocalizedText::new(
                        "There is no real app: any six letters or numbers will do.",
                        "No hay ninguna app de verdad: valen seis letras o números cualesquiera.",
                    ),
                    LocalizedText::new(
                        "Type 000000 to see what a wrong code looks like.",
                        "Escribe 000000 para ver qué pasa con un código incorrecto.",
                    ),
                ],
                input: AccountInput {
                    kind: AccountInputKind::Code,
                    label: LocalizedText::new("Code", "Código"),
                    max_chars: 8,
                    skip: None,
                },
                error: refused.then_some(AccountFailure::WrongAnswer),
            },
            Stage::Scan { shown } => {
                let waited = shown.get_or_insert_with(Instant::now).elapsed();
                if waited < self.app.scan_wait {
                    FlowStep::Scan {
                        title: LocalizedText::new(
                            "Scan this code with the demo app",
                            "Escanea este código con la app de prueba",
                        ),
                        help: vec![LocalizedText::new(
                            "Nothing to do here: in a few seconds it carries on by itself.",
                            "No hay que hacer nada: en unos segundos sigue solo.",
                        )],
                        payload: SCAN_PAYLOAD.to_owned(),
                        expires_at: None,
                    }
                } else if waited < self.app.scan_wait + self.app.search_wait {
                    FlowStep::Working {
                        title: LocalizedText::new("Looking for your things", "Buscando tus cosas"),
                    }
                } else {
                    self.stage = Stage::Review;
                    FlowStep::Review {
                        found: self.found(),
                    }
                }
            }
            Stage::Review => FlowStep::Review {
                found: self.found(),
            },
        }
    }

    async fn answer(&mut self, value: &str) -> Result<(), AccountFailure> {
        let Stage::Code { refused } = &mut self.stage else {
            return Err(AccountFailure::Other);
        };
        let code = value.trim();
        if code.chars().count() < MIN_CODE_CHARS || code == DemoApp::REFUSED_CODE {
            *refused = true;
            return Err(AccountFailure::WrongAnswer);
        }
        self.stage = Stage::Scan { shown: None };
        Ok(())
    }

    async fn finish(&mut self, chosen: &[String]) -> Result<Vec<DeviceConfig>, AccountFailure> {
        if !matches!(self.stage, Stage::Review) {
            return Err(AccountFailure::Other);
        }
        let mut devices = Vec::with_capacity(chosen.len());
        for id in chosen {
            let (thing, seed) = THINGS
                .iter()
                .zip(FIRST_SEED..)
                .find(|(thing, _)| thing.device == id)
                .filter(|(thing, _)| self.status(thing) == FoundStatus::Ready)
                .ok_or(AccountFailure::Other)?;
            let model = thing.model.ok_or(AccountFailure::Other)?;
            let device: DeviceConfig = serde_json::from_value(json!({
                "id": thing.device,
                "name": thing.name,
                "driver": "sim",
                // Its own seed: no two things have the same settings, as
                // no two real devices do.
                "config": { "model": model, "seed": seed },
            }))
            .map_err(|_| AccountFailure::Other)?;
            if !devices
                .iter()
                .any(|known: &DeviceConfig| known.id == device.id)
            {
                devices.push(device);
            }
        }
        if devices.is_empty() {
            return Err(AccountFailure::NothingFound);
        }
        Ok(devices)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SimDriver;

    fn quick() -> DemoApp {
        DemoApp::with_waits(Duration::from_secs(4), Duration::from_secs(2))
    }

    async fn review(flow: &mut dyn AccountFlow) -> Vec<FoundThing> {
        match flow.step().await {
            FlowStep::Review { found } => found,
            other => panic!("expected the list, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn walks_through_every_step() {
        let mut flow = quick().begin(Vec::new()).await.unwrap();
        assert!(matches!(
            flow.step().await,
            FlowStep::Ask { error: None, .. }
        ));

        for wrong in ["12345", DemoApp::REFUSED_CODE, " 000000 "] {
            assert_eq!(flow.answer(wrong).await, Err(AccountFailure::WrongAnswer));
            assert!(matches!(
                flow.step().await,
                FlowStep::Ask {
                    error: Some(AccountFailure::WrongAnswer),
                    ..
                }
            ));
        }
        assert_eq!(
            flow.finish(&["demo_desk_lamp".to_owned()]).await.err(),
            Some(AccountFailure::Other),
            "nothing can be added before the list is shown"
        );

        flow.answer("abc123").await.unwrap();
        // The clock starts when the code is first shown, not when the
        // answer was accepted.
        tokio::time::advance(Duration::from_secs(60)).await;
        let FlowStep::Scan { payload, .. } = flow.step().await else {
            panic!("expected a code to scan");
        };
        assert_eq!(payload, SCAN_PAYLOAD);
        tokio::time::advance(Duration::from_secs(3)).await;
        assert!(matches!(flow.step().await, FlowStep::Scan { .. }));
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(matches!(flow.step().await, FlowStep::Working { .. }));
        tokio::time::advance(Duration::from_secs(2)).await;

        let found = review(flow.as_mut()).await;
        let statuses: Vec<FoundStatus> = found.iter().map(|thing| thing.status).collect();
        assert_eq!(
            statuses,
            [
                FoundStatus::Ready,
                FoundStatus::Ready,
                FoundStatus::Ready,
                FoundStatus::AlreadyAdded,
                FoundStatus::Unsupported,
                FoundStatus::NotFound,
            ]
        );
        assert_eq!(flow.answer("abc123").await, Err(AccountFailure::Other));
    }

    #[tokio::test(start_paused = true)]
    async fn finish_hands_over_simulated_devices() {
        let app = DemoApp::with_waits(Duration::ZERO, Duration::ZERO);
        let mut flow = app.begin(Vec::new()).await.unwrap();
        flow.answer("abc123").await.unwrap();
        let found = review(flow.as_mut()).await;

        for refused in [
            "demo_porch_light",
            "demo_pet_feeder",
            "demo_garden_lights",
            "nope",
        ] {
            assert_eq!(
                flow.finish(&[refused.to_owned()]).await.err(),
                Some(AccountFailure::Other),
                "{refused}"
            );
        }
        assert_eq!(
            flow.finish(&[]).await.err(),
            Some(AccountFailure::NothingFound)
        );

        let ready: Vec<String> = found
            .iter()
            .filter(|thing| thing.status == FoundStatus::Ready)
            .map(|thing| thing.id.clone())
            .collect();
        let devices = flow.finish(&ready).await.unwrap();
        assert_eq!(devices.len(), 3);
        for device in &devices {
            assert_eq!(device.driver, "sim");
            SimDriver::from_config(&device.config, &vesta_core::DriverContext::in_memory())
                .unwrap();
        }

        // Signing in again: what was added is recognised.
        let mut again = app.begin(devices).await.unwrap();
        again.answer("abc123").await.unwrap();
        let found = review(again.as_mut()).await;
        assert!(
            found.iter().all(|thing| thing.status != FoundStatus::Ready),
            "{found:?}"
        );
    }
}
