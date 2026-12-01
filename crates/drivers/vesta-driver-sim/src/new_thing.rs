//! A made-up device out of its box, so "Something new" can be walked in the
//! development loop and in tests without any real device, phone or radio
//! (`docs/architecture/new-devices.md`). Brand-free and secret-free.
//!
//! It brings its own pretend radio, so it never asks for one (no `nearby`
//! step), and walks through the new steps:
//!
//! 1. **Looking near you** (`working`), then **which one is it?** (`pick`):
//!    a made-up light, and a made-up plug that is already set up somewhere
//!    else (choosing it ends with `stopped`, `already_set_up`, and what to
//!    do).
//! 2. **Is this the one?** (`wait`): "When the screen says Now, press its
//!    button 3 times." Nothing has to be pressed: it passes by itself a few
//!    seconds after Now. "I can't do that" (`skip`) asks for the last four
//!    characters of the code on it instead: [`DemoNewThing::CODE`].
//! 3. **Which Wi-Fi** (`wifi`): the networks it "hears". The password
//!    [`DemoNewThing::WRONG_PASSWORD`] does not join (on the faint network
//!    it says "too far"); a network that needs a user name cannot be used;
//!    a protected one needs a password; three failures stop it.
//! 4. **Connecting it**, **getting it ready** (`working`), then the one
//!    thing it set up (`review`), which becomes an ordinary simulated light.
//!    Once saved, it leaves a little work that finishes on its own
//!    ([`AccountFlow::saved`]), as a real device's password would be set.
//!
//! The password is dropped as soon as it was looked at: nothing keeps it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::json;
use tokio::time::Instant;
use vesta_core::account::{
    AddProblem, AddWay, AddedDevice, AfterSaving, FlowStep, SeenNetwork, Signal, WifiCredentials,
    WifiProblem, WifiSecurity,
};
use vesta_core::{
    AccountFailure, AccountFlow, AccountInput, AccountInputKind, AccountProvider,
    AccountProviderInfo, DeviceConfig, EndpointType, FoundStatus, FoundThing, LocalizedText,
    async_trait,
};

/// The made-up light's option id.
const LIGHT: &str = "demo_new_light";
/// The made-up plug, already set up somewhere else.
const PLUG: &str = "demo_new_plug";
/// Flips asked for in the made-up check.
const COUNT: u32 = 3;
/// Failed Wi-Fi answers before it stops.
const MAX_WIFI_TRIES: u8 = 3;
/// Each one added is a new simulated device (its own seed).
static NEXT_SEED: AtomicU64 = AtomicU64::new(9_100);

fn text(en: &str, es: &str) -> LocalizedText {
    LocalizedText::new(en, es)
}

/// The made-up device out of its box. Offered by `vesta-hubd --dev` (and
/// `--demo-app`), never by a real hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DemoNewThing {
    /// Looking near you.
    search: Duration,
    /// From the check's step to "Now".
    now_after: Duration,
    /// From "Now" to it passing by itself.
    check: Duration,
    /// Connecting it, and getting it ready, each.
    join: Duration,
}

impl DemoNewThing {
    /// [`AccountProviderInfo::id`].
    pub const ID: &'static str = "demo_new_thing";
    /// The last four characters of the code on the made-up light.
    pub const CODE: &'static str = "A1B2";
    /// The one Wi-Fi password that does not join.
    pub const WRONG_PASSWORD: &'static str = "wrong-password";
    /// The network the made-up device hears best.
    pub const HOME_WIFI: &'static str = "Home Wi-Fi";
    /// A network it hears faintly.
    pub const FAINT_WIFI: &'static str = "Garden Wi-Fi";
    /// A network that needs a user name.
    pub const WORK_WIFI: &'static str = "Office";

    /// Looking takes 2 s, "Now" comes 2 s into the check and it passes 3 s
    /// later; connecting and getting ready take 2 s each.
    pub const fn new() -> Self {
        Self::with_waits(
            Duration::from_secs(2),
            Duration::from_secs(2),
            Duration::from_secs(3),
            Duration::from_secs(2),
        )
    }

    /// The same with other waits (tests use short ones).
    pub const fn with_waits(
        search: Duration,
        now_after: Duration,
        check: Duration,
        join: Duration,
    ) -> Self {
        Self {
            search,
            now_after,
            check,
            join,
        }
    }
}

impl Default for DemoNewThing {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AccountProvider for DemoNewThing {
    fn info(&self) -> AccountProviderInfo {
        AccountProviderInfo {
            id: Self::ID.to_owned(),
            name: "Demo device".to_owned(),
            summary: text(
                "A made-up device out of its box, to try adding something new",
                "Un aparato de prueba recién sacado de la caja, para probar a añadir algo nuevo",
            ),
            way: Some(AddWay::NewNearby),
        }
    }

    async fn begin(
        &self,
        _existing: Vec<DeviceConfig>,
    ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
        Ok(Box::new(Flow {
            app: *self,
            stage: Stage::Looking { since: None },
            wifi_failures: 0,
            wifi_error: None,
            refused_code: false,
        }))
    }
}

enum Stage {
    Looking {
        since: Option<Instant>,
    },
    Picking,
    /// The clock starts when the check is first shown.
    Checking {
        since: Option<Instant>,
    },
    Code,
    Wifi,
    Joining {
        network: String,
        since: Option<Instant>,
    },
    Review,
    Stopped(AddProblem),
}

struct Flow {
    app: DemoNewThing,
    stage: Stage,
    wifi_failures: u8,
    wifi_error: Option<WifiProblem>,
    refused_code: bool,
}

fn options() -> Vec<FoundThing> {
    vec![
        FoundThing {
            id: LIGHT.to_owned(),
            name: "Demo light".to_owned(),
            kind: EndpointType::Light,
            status: FoundStatus::Ready,
            note: None,
        },
        FoundThing {
            id: PLUG.to_owned(),
            name: "Demo plug".to_owned(),
            kind: EndpointType::Outlet,
            status: FoundStatus::Ready,
            note: None,
        },
    ]
}

fn networks() -> Vec<SeenNetwork> {
    vec![
        SeenNetwork {
            name: Some(DemoNewThing::HOME_WIFI.to_owned()),
            signal: Signal::Good,
            security: WifiSecurity::Protected,
        },
        SeenNetwork {
            name: Some(DemoNewThing::FAINT_WIFI.to_owned()),
            signal: Signal::Weak,
            security: WifiSecurity::Protected,
        },
        SeenNetwork {
            name: None,
            signal: Signal::Fair,
            security: WifiSecurity::Protected,
        },
        SeenNetwork {
            name: Some(DemoNewThing::WORK_WIFI.to_owned()),
            signal: Signal::Good,
            security: WifiSecurity::NeedsUser,
        },
    ]
}

impl Flow {
    fn stopped(reason: AddProblem) -> FlowStep {
        let help = match reason {
            AddProblem::AlreadySetUp => vec![text(
                "If it came from somewhere else, reset it first: hold its button for 10 seconds (made up).",
                "Si viene de otro sitio, restablécelo antes: mantén pulsado su botón 10 segundos (inventado).",
            )],
            AddProblem::WifiFailed => vec![text(
                "Check the password on your router, then start again.",
                "Revisa la contraseña en el router y empieza de nuevo.",
            )],
            _ => Vec::new(),
        };
        FlowStep::Stopped { reason, help }
    }

    fn check_step(&self) -> FlowStep {
        FlowStep::Wait {
            title: text("Is this the one?", "¿Es este?"),
            help: vec![
                text(
                    &format!("When the screen says Now, press its button {COUNT} times."),
                    &format!("Cuando la pantalla diga Ya, pulsa {COUNT} veces el botón que tiene."),
                ),
                text(
                    "Nothing to press here: it carries on by itself a few seconds after Now.",
                    "Aquí no hay nada que pulsar: sigue solo unos segundos después de Ya.",
                ),
            ],
            now_after: Some(self.app.now_after),
            skip: Some(text("I can't do that", "No puedo hacerlo")),
        }
    }
}

#[async_trait]
impl AccountFlow for Flow {
    async fn step(&mut self) -> FlowStep {
        let app = self.app;
        match &mut self.stage {
            Stage::Looking { since } => {
                if since.get_or_insert_with(Instant::now).elapsed() < app.search {
                    return FlowStep::Working {
                        title: text("Looking near you…", "Buscando cerca de ti…"),
                    };
                }
                self.stage = Stage::Picking;
                self.step().await
            }
            Stage::Picking => FlowStep::Pick {
                title: text("Which one is it?", "¿Cuál es?"),
                help: vec![text(
                    "The closest one is first.",
                    "El más cercano sale primero.",
                )],
                options: options(),
            },
            Stage::Checking { since } => {
                let waited = since.get_or_insert_with(Instant::now).elapsed();
                if waited < app.now_after + app.check {
                    return self.check_step();
                }
                self.stage = Stage::Wifi;
                self.step().await
            }
            Stage::Code => FlowStep::Ask {
                title: text(
                    "Type the last 4 characters of the code on it",
                    "Escribe los 4 últimos caracteres del código que lleva",
                ),
                help: vec![text(
                    "This made-up one has A1B2.",
                    "El de prueba lleva A1B2.",
                )],
                input: AccountInput {
                    kind: AccountInputKind::Code,
                    label: text("Last 4 characters", "4 últimos caracteres"),
                    max_chars: 4,
                    skip: None,
                },
                error: self.refused_code.then_some(AccountFailure::WrongAnswer),
            },
            Stage::Wifi => FlowStep::Wifi {
                networks: networks(),
                error: self.wifi_error,
            },
            Stage::Joining { network, since } => {
                let waited = since.get_or_insert_with(Instant::now).elapsed();
                if waited < app.join {
                    FlowStep::Working {
                        title: text(
                            &format!("Connecting it to {network}…"),
                            &format!("Conectándolo a {network}…"),
                        ),
                    }
                } else if waited < app.join * 2 {
                    FlowStep::Working {
                        title: text("Getting it ready…", "Preparándolo…"),
                    }
                } else {
                    self.stage = Stage::Review;
                    self.step().await
                }
            }
            Stage::Review => FlowStep::Review {
                found: options()
                    .into_iter()
                    .filter(|thing| thing.id == LIGHT)
                    .collect(),
            },
            Stage::Stopped(reason) => Self::stopped(*reason),
        }
    }

    async fn pick(&mut self, id: &str) -> Result<(), AccountFailure> {
        if !matches!(self.stage, Stage::Picking) {
            return Err(AccountFailure::Other);
        }
        self.stage = match id {
            LIGHT => Stage::Checking { since: None },
            PLUG => Stage::Stopped(AddProblem::AlreadySetUp),
            _ => return Err(AccountFailure::WrongAnswer),
        };
        Ok(())
    }

    async fn skip(&mut self) -> Result<(), AccountFailure> {
        if !matches!(self.stage, Stage::Checking { .. }) {
            return Err(AccountFailure::Other);
        }
        self.stage = Stage::Code;
        Ok(())
    }

    async fn answer(&mut self, value: &str) -> Result<(), AccountFailure> {
        if !matches!(self.stage, Stage::Code) {
            return Err(AccountFailure::Other);
        }
        if !value.trim().eq_ignore_ascii_case(DemoNewThing::CODE) {
            self.refused_code = true;
            return Err(AccountFailure::WrongAnswer);
        }
        self.stage = Stage::Wifi;
        Ok(())
    }

    async fn wifi(&mut self, credentials: WifiCredentials) -> Result<(), AccountFailure> {
        if !matches!(self.stage, Stage::Wifi) {
            return Err(AccountFailure::Other);
        }
        let heard = networks()
            .into_iter()
            .find(|seen| seen.name.as_deref() == Some(credentials.network.as_str()));
        // A hidden one, typed by name: a protected network it hears fairly.
        let (signal, security) = heard.map_or((Signal::Fair, WifiSecurity::Protected), |seen| {
            (seen.signal, seen.security)
        });
        let problem = if !security.usable() {
            Some(WifiProblem::CannotUse)
        } else if security == WifiSecurity::Protected && credentials.password.is_none() {
            Some(WifiProblem::PasswordNeeded)
        } else if credentials
            .password
            .as_ref()
            .is_some_and(|password| password.expose() == DemoNewThing::WRONG_PASSWORD)
        {
            Some(if signal == Signal::Weak {
                WifiProblem::TooFar
            } else {
                WifiProblem::CouldNotJoin
            })
        } else {
            None
        };
        // The password is not kept: `credentials` is dropped here.
        match problem {
            Some(problem) => {
                self.wifi_failures += 1;
                self.wifi_error = Some(problem);
                if self.wifi_failures >= MAX_WIFI_TRIES {
                    self.stage = Stage::Stopped(AddProblem::WifiFailed);
                }
            }
            None => {
                self.wifi_error = None;
                self.stage = Stage::Joining {
                    network: credentials.network,
                    since: None,
                };
            }
        }
        Ok(())
    }

    async fn finish(&mut self, chosen: &[String]) -> Result<Vec<DeviceConfig>, AccountFailure> {
        if !matches!(self.stage, Stage::Review) || chosen.iter().any(|id| id != LIGHT) {
            return Err(AccountFailure::Other);
        }
        let seed = NEXT_SEED.fetch_add(1, Ordering::Relaxed);
        let device: DeviceConfig = serde_json::from_value(json!({
            "id": "demo_light",
            "name": "Demo light",
            "driver": "sim",
            "config": { "model": "light", "seed": seed },
        }))
        .map_err(|_| AccountFailure::Other)?;
        Ok(vec![device])
    }

    async fn saved(&mut self, added: &[AddedDevice]) -> Option<Box<dyn AfterSaving>> {
        Some(Box::new(Ready {
            ids: added.iter().map(|device| device.id.to_string()).collect(),
            wait: self.app.join,
        }))
    }
}

/// What a real device would still need once saved (its password set);
/// here it only says so.
struct Ready {
    ids: Vec<String>,
    wait: Duration,
}

#[async_trait]
impl AfterSaving for Ready {
    async fn run(self: Box<Self>, _home: std::sync::Arc<dyn vesta_core::account::SavedDevices>) {
        tokio::time::sleep(self.wait).await;
        tracing::info!(devices = ?self.ids, "the made-up new device is ready");
    }
}

#[cfg(test)]
mod tests {
    use vesta_core::account::WifiPassword;

    use super::*;

    fn quick() -> DemoNewThing {
        DemoNewThing::with_waits(
            Duration::from_secs(2),
            Duration::from_secs(2),
            Duration::from_secs(3),
            Duration::from_secs(2),
        )
    }

    fn home(password: Option<&str>) -> WifiCredentials {
        WifiCredentials {
            network: DemoNewThing::HOME_WIFI.to_owned(),
            password: password.map(|p| WifiPassword::new(p.to_owned())),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn walks_through_every_new_step() {
        let app = quick();
        assert_eq!(app.info().way(), AddWay::NewNearby);
        let mut flow = app.begin(Vec::new()).await.unwrap();
        assert!(matches!(flow.step().await, FlowStep::Working { .. }));
        tokio::time::advance(Duration::from_secs(2)).await;
        let FlowStep::Pick { options, .. } = flow.step().await else {
            panic!("expected the choice");
        };
        assert_eq!(options.len(), 2);
        assert_eq!(
            flow.pick("nothing").await.err(),
            Some(AccountFailure::WrongAnswer)
        );
        flow.pick(LIGHT).await.unwrap();

        let FlowStep::Wait {
            now_after, skip, ..
        } = flow.step().await
        else {
            panic!("expected the check");
        };
        assert_eq!(now_after, Some(Duration::from_secs(2)));
        assert!(skip.is_some());
        tokio::time::advance(Duration::from_secs(5)).await;
        let FlowStep::Wifi { networks, error } = flow.step().await else {
            panic!("expected the Wi-Fi");
        };
        assert_eq!(networks.len(), 4);
        assert_eq!(error, None);

        // A protected network needs a password; a wrong one does not join;
        // one that needs a user name cannot be used.
        flow.wifi(home(None)).await.unwrap();
        assert!(matches!(
            flow.step().await,
            FlowStep::Wifi {
                error: Some(WifiProblem::PasswordNeeded),
                ..
            }
        ));
        flow.wifi(home(Some(DemoNewThing::WRONG_PASSWORD)))
            .await
            .unwrap();
        assert!(matches!(
            flow.step().await,
            FlowStep::Wifi {
                error: Some(WifiProblem::CouldNotJoin),
                ..
            }
        ));
        flow.wifi(home(Some(" the right one "))).await.unwrap();
        assert!(matches!(flow.step().await, FlowStep::Working { .. }));
        tokio::time::advance(Duration::from_secs(4)).await;
        let FlowStep::Review { found } = flow.step().await else {
            panic!("expected the one it set up");
        };
        assert_eq!(found.len(), 1);
        let entries = flow.finish(&[LIGHT.to_owned()]).await.unwrap();
        assert_eq!(entries[0].driver, "sim");
        assert!(
            crate::SimDriver::from_config(
                &entries[0].config,
                &vesta_core::DriverContext::in_memory()
            )
            .is_ok()
        );
        let added = [AddedDevice {
            asked: entries[0].id.clone(),
            id: entries[0].id.clone(),
        }];
        assert!(flow.saved(&added).await.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_check_done_by_the_code_and_a_plug_already_set_up() {
        let mut flow = quick().begin(Vec::new()).await.unwrap();
        flow.step().await;
        tokio::time::advance(Duration::from_secs(2)).await;
        flow.step().await;
        flow.pick(LIGHT).await.unwrap();
        flow.step().await;
        flow.skip().await.unwrap();
        assert!(matches!(
            flow.step().await,
            FlowStep::Ask { error: None, .. }
        ));
        assert!(flow.answer("ZZZZ").await.is_err());
        assert!(matches!(
            flow.step().await,
            FlowStep::Ask {
                error: Some(AccountFailure::WrongAnswer),
                ..
            }
        ));
        flow.answer("a1b2").await.unwrap();
        assert!(matches!(flow.step().await, FlowStep::Wifi { .. }));

        let mut flow = quick().begin(Vec::new()).await.unwrap();
        flow.step().await;
        tokio::time::advance(Duration::from_secs(2)).await;
        flow.step().await;
        flow.pick(PLUG).await.unwrap();
        let FlowStep::Stopped { reason, help } = flow.step().await else {
            panic!("expected it to stop");
        };
        assert_eq!(reason, AddProblem::AlreadySetUp);
        assert!(!help.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn three_wifi_failures_stop_it() {
        let mut flow = quick().begin(Vec::new()).await.unwrap();
        flow.step().await;
        tokio::time::advance(Duration::from_secs(2)).await;
        flow.step().await;
        flow.pick(LIGHT).await.unwrap();
        flow.step().await;
        tokio::time::advance(Duration::from_secs(5)).await;
        flow.step().await;
        let faint = || WifiCredentials {
            network: DemoNewThing::FAINT_WIFI.to_owned(),
            password: Some(WifiPassword::new(DemoNewThing::WRONG_PASSWORD.to_owned())),
        };
        flow.wifi(faint()).await.unwrap();
        assert!(matches!(
            flow.step().await,
            FlowStep::Wifi {
                error: Some(WifiProblem::TooFar),
                ..
            }
        ));
        flow.wifi(WifiCredentials {
            network: DemoNewThing::WORK_WIFI.to_owned(),
            password: None,
        })
        .await
        .unwrap();
        assert!(matches!(
            flow.step().await,
            FlowStep::Wifi {
                error: Some(WifiProblem::CannotUse),
                ..
            }
        ));
        flow.wifi(faint()).await.unwrap();
        assert!(matches!(
            flow.step().await,
            FlowStep::Stopped {
                reason: AddProblem::WifiFailed,
                ..
            }
        ));
    }
}
