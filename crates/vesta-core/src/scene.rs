//! Scenes: saved lists of typed commands (`docs/architecture/scenes.md`).
//!
//! A scene ("Good night": these lights off, that blind down) is activated by
//! sending each of its commands **once**, through the normal command path.
//! Nothing is remembered as "expected" and nothing is ever sent again: if
//! someone presses a wall switch afterwards, the wall switch wins (AGENTS.md
//! rule 7).
//!
//! Scenes never hold sensitive commands (unlock, open a door, gate or
//! garage) and never touch EV chargers, locks or robot vacuums.
//! [`Scenes::validate`] refuses what can be told from the command alone;
//! [`SceneStep::allowed_on`] adds what depends on the endpoint's type and is
//! checked by the Hub when a scene is saved and again when it runs.
//!
//! People never write commands: the Hub builds the steps from the devices'
//! current state ([`crate::Capabilities::restore_commands`]).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::command::{Command, CommandError, CoverCommand, OnOffCommand};
use crate::device::EndpointType;
use crate::id::{MAX_ID_LEN, SceneId, Target};

/// `schema_version` understood by this build for `scenes.json`.
pub const SCENES_SCHEMA_VERSION: u32 = 1;

/// Limits enforced by [`Scenes::validate`].
pub const MAX_SCENES: usize = 32;
pub const MAX_SCENE_STEPS: usize = 128;
/// Scene names, in characters.
pub const MAX_SCENE_NAME_CHARS: usize = 64;
/// Icon names (keys of the frontend's icon registry), in bytes.
pub const MAX_SCENE_ICON_LEN: usize = 64;

/// `scenes.json`: every scene of the home. The UI writes it; nobody edits
/// it by hand.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct Scenes {
    pub schema_version: u32,
    #[serde(default)]
    pub scenes: Vec<Scene>,
}

impl Default for Scenes {
    fn default() -> Self {
        Self {
            schema_version: SCENES_SCHEMA_VERSION,
            scenes: Vec::new(),
        }
    }
}

/// One scene: a name for the button and the commands it sends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct Scene {
    pub id: SceneId,
    pub name: String,
    /// Semantic icon name from the frontend's icon registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Sent in this order within a device; devices run side by side.
    pub steps: Vec<SceneStep>,
}

/// One command for one endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct SceneStep {
    pub target: Target,
    pub command: Command,
}

impl SceneStep {
    /// Whether a scene may hold `command` at all, whatever it targets: only
    /// commands that set a plain, repeatable state. Exhaustive on purpose: a
    /// new command must take a decision here.
    ///
    /// `on_off.toggle` (pressing the scene twice would undo it) and
    /// `cover.stop` are not states. `lock`, `trigger`, `ev_charger` and
    /// `robot_vacuum` commands are never part of a scene.
    pub const fn command_allowed(command: &Command) -> bool {
        match command {
            Command::OnOff(OnOffCommand::On | OnOffCommand::Off) => true,
            Command::OnOff(OnOffCommand::Toggle) => false,
            Command::Level(_) | Command::ColorTemperature(_) | Command::Color(_) => true,
            Command::Cover(
                CoverCommand::Open | CoverCommand::Close | CoverCommand::SetPosition { .. },
            ) => true,
            Command::Cover(CoverCommand::Stop) => false,
            Command::Fan(_) => true,
            Command::Lock(_)
            | Command::Trigger(_)
            | Command::EvCharger(_)
            | Command::RobotVacuum(_) => false,
        }
    }

    /// Whether this step may run on an endpoint of `endpoint_type`: an
    /// allowed command that is not sensitive there, on an endpoint that
    /// does not guard access to the home and is not an EV charger or a
    /// robot vacuum.
    pub const fn allowed_on(&self, endpoint_type: EndpointType) -> bool {
        Self::command_allowed(&self.command)
            && !self.command.is_sensitive(endpoint_type)
            && !endpoint_type.guards_access()
            && !matches!(
                endpoint_type,
                EndpointType::EvCharger | EndpointType::RobotVacuum
            )
    }
}

/// Why a `scenes.json` document is not valid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SceneError {
    #[error("unsupported schema_version {found} (this build understands {supported})")]
    UnsupportedSchemaVersion { found: u32, supported: u32 },
    #[error("{found} scenes, at most {max} are allowed")]
    TooManyScenes { found: usize, max: usize },
    #[error("scene `{0}` is defined more than once")]
    DuplicateScene(SceneId),
    #[error("scene `{scene}`: the name is empty")]
    EmptyName { scene: SceneId },
    #[error("scene `{scene}`: the name is longer than {MAX_SCENE_NAME_CHARS} characters")]
    NameTooLong { scene: SceneId },
    #[error("scene `{scene}`: the icon is not a valid icon name")]
    InvalidIcon { scene: SceneId },
    #[error("scene `{scene}` has no steps")]
    NoSteps { scene: SceneId },
    #[error("scene `{scene}` has {found} steps, at most {max} are allowed")]
    TooManySteps {
        scene: SceneId,
        found: usize,
        max: usize,
    },
    #[error(
        "scene `{scene}`: a scene cannot hold a `{capability}` command like the one for `{target}`"
    )]
    StepNotAllowed {
        scene: SceneId,
        target: Target,
        capability: crate::capability::CapabilityKind,
    },
}

/// A scene name a person typed on the panel, trimmed. `None` when nothing
/// is left, it is longer than [`MAX_SCENE_NAME_CHARS`], or it holds a
/// control character or one nobody can see or that reorders the text:
/// refused, not cleaned, like the names of phones, things and rooms
/// ([`crate::text::typed_name`]).
pub fn typed_scene_name(name: &str) -> Option<String> {
    crate::text::typed_name(name, MAX_SCENE_NAME_CHARS)
}

/// A stored scene name: trimmed, non-empty, at most
/// [`MAX_SCENE_NAME_CHARS`] characters. (Names saved from the panel also
/// passed [`typed_scene_name`].)
pub fn valid_scene_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && name.chars().count() <= MAX_SCENE_NAME_CHARS
}

/// Icon registry keys: lowercase letters, digits, `-` and `_`.
pub fn valid_scene_icon(icon: &str) -> bool {
    !icon.is_empty()
        && icon.len() <= MAX_SCENE_ICON_LEN
        && icon
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

impl Scene {
    fn validate(&self) -> Result<(), SceneError> {
        let scene = || self.id.clone();
        if self.name.trim().is_empty() {
            return Err(SceneError::EmptyName { scene: scene() });
        }
        if !valid_scene_name(&self.name) {
            return Err(SceneError::NameTooLong { scene: scene() });
        }
        if self
            .icon
            .as_deref()
            .is_some_and(|icon| !valid_scene_icon(icon))
        {
            return Err(SceneError::InvalidIcon { scene: scene() });
        }
        if self.steps.is_empty() {
            return Err(SceneError::NoSteps { scene: scene() });
        }
        if self.steps.len() > MAX_SCENE_STEPS {
            return Err(SceneError::TooManySteps {
                scene: scene(),
                found: self.steps.len(),
                max: MAX_SCENE_STEPS,
            });
        }
        for step in &self.steps {
            if !SceneStep::command_allowed(&step.command) {
                return Err(SceneError::StepNotAllowed {
                    scene: scene(),
                    target: step.target.clone(),
                    capability: step.command.capability(),
                });
            }
        }
        Ok(())
    }

    /// The endpoints this scene touches, each once, in step order.
    pub fn targets(&self) -> Vec<&Target> {
        let mut seen = BTreeSet::new();
        self.steps
            .iter()
            .map(|step| &step.target)
            .filter(|target| seen.insert(*target))
            .collect()
    }
}

impl Scenes {
    /// Parses and validates a `scenes.json` document.
    pub fn from_json(json: &str) -> Result<Self, SceneFileError> {
        let scenes: Self = serde_json::from_str(json)?;
        scenes.validate()?;
        Ok(scenes)
    }

    /// Checks what serde cannot express: the schema version, the limits,
    /// unique ids, usable names, and that no step holds a command a scene
    /// may never send (`lock`, `trigger`, `ev_charger`, `robot_vacuum`,
    /// `on_off.toggle`, `cover.stop`). Whether a step is sensitive *on its
    /// endpoint* (opening a garage door) needs the endpoint's type: see
    /// [`SceneStep::allowed_on`]. Whether the targets exist is not checked
    /// (a device may be offline or gone; its steps then fail by themselves).
    pub fn validate(&self) -> Result<(), SceneError> {
        if self.schema_version != SCENES_SCHEMA_VERSION {
            return Err(SceneError::UnsupportedSchemaVersion {
                found: self.schema_version,
                supported: SCENES_SCHEMA_VERSION,
            });
        }
        if self.scenes.len() > MAX_SCENES {
            return Err(SceneError::TooManyScenes {
                found: self.scenes.len(),
                max: MAX_SCENES,
            });
        }
        let mut seen = BTreeSet::new();
        for scene in &self.scenes {
            if !seen.insert(&scene.id) {
                return Err(SceneError::DuplicateScene(scene.id.clone()));
            }
            scene.validate()?;
        }
        Ok(())
    }

    pub fn get(&self, id: &SceneId) -> Option<&Scene> {
        self.scenes.iter().find(|scene| &scene.id == id)
    }

    /// An id for a new scene called `name` that no scene uses yet:
    /// `good_night`, then `good_night_2`, … Names without any ASCII letter
    /// or digit become `scene`.
    pub fn new_id(&self, name: &str) -> SceneId {
        // Room for the `_<n>` suffix.
        const MAX_BASE: usize = MAX_ID_LEN - 8;
        let mut base = String::new();
        for c in name.trim().chars() {
            if base.len() >= MAX_BASE {
                break;
            }
            if c.is_ascii_alphanumeric() {
                base.push(c.to_ascii_lowercase());
            } else if !base.is_empty() && !base.ends_with('_') {
                base.push('_');
            }
        }
        let base = base.trim_end_matches('_');
        let base = if base.is_empty() { "scene" } else { base };
        let taken = |id: &str| self.scenes.iter().any(|scene| scene.id == id);
        let mut candidate = base.to_owned();
        let mut n = 1_u32;
        while taken(&candidate) {
            n += 1;
            candidate = format!("{base}_{n}");
        }
        // `base` is `[a-z0-9]+(_[a-z0-9]+)*` and short enough by
        // construction; the fallback only keeps this free of panics.
        SceneId::new(candidate).unwrap_or_else(|_| SceneId::fallback())
    }
}

/// Why a `scenes.json` file could not be read.
#[derive(Debug, thiserror::Error)]
pub enum SceneFileError {
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Invalid(#[from] SceneError),
}

/// `POST /api/v1/scenes/capture`: save how these endpoints are right now as
/// a new scene. The Hub builds the steps; the client only says what is part
/// of the scene.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct CaptureScene {
    /// As typed: see [`typed_scene_name`].
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub targets: Vec<Target>,
}

/// Answer to [`CaptureScene`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct CapturedScene {
    pub scene: Scene,
    /// Asked for but not part of the scene: not responding right now, in a
    /// state the Hub does not know yet, or something a scene never touches.
    pub skipped: Vec<Target>,
}

/// `PATCH /api/v1/scenes/{id}`: a new name and/or icon. The steps of a
/// scene do not change; save a new one instead.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct SceneUpdate {
    /// As typed: see [`typed_scene_name`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

/// Answer to `POST /api/v1/scenes/{id}/activate`: every command was sent
/// once. `failed` lists the endpoints that did not take theirs, `missing`
/// the ones that are no longer in the home; nothing is sent again later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SceneResult {
    pub scene_id: SceneId,
    /// How many endpoints the scene names, `missing` ones included.
    pub targets: u32,
    /// In the home, but did not take their command.
    pub failed: Vec<SceneFailure>,
    /// Named by the scene but no longer in the home (removed from the
    /// settings, or gone from the config): nothing was sent to them. The
    /// rest of the scene ran.
    pub missing: Vec<Target>,
}

/// One endpoint that did not take a scene's command, and why (the same
/// stable codes as a `command_result`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SceneFailure {
    pub target: Target,
    pub error: CommandError,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::capability::{
        Capabilities, ColorTemperatureCapability, ColorTemperatureFeatures, ColorTemperatureState,
        CoverCapability, CoverFeatures, CoverKind, CoverMotion, CoverState, EvChargerCapability,
        EvChargerFeatures, FanCapability, FanDirection, FanFeatures, FanState, LevelCapability,
        LevelState, LockCapability, LockFeatures, LockState, LockStatus, OnOffCapability,
        OnOffFeatures, OnOffState, TriggerCapability,
    };
    use crate::command::{
        ColorTemperatureCommand, EvChargerCommand, FanCommand, LevelCommand, LockCommand,
        TriggerCommand,
    };
    use crate::units::Percent;

    fn light(on: Option<bool>, level: Option<u8>) -> Capabilities {
        Capabilities {
            on_off: Some(OnOffCapability {
                features: None,
                state: on.map(|on| OnOffState { on }),
            }),
            level: Some(LevelCapability {
                state: level.map(|level| LevelState {
                    level: Percent::saturating(level),
                }),
            }),
            ..Capabilities::default()
        }
    }

    fn cover(kind: CoverKind, position: bool, state: Option<CoverState>) -> Capabilities {
        Capabilities {
            cover: Some(CoverCapability {
                features: CoverFeatures {
                    kind,
                    position,
                    stop: true,
                },
                state,
            }),
            ..Capabilities::default()
        }
    }

    fn stopped(position: Option<u8>, open: Option<bool>) -> CoverState {
        CoverState {
            position: position.map(Percent::saturating),
            motion: CoverMotion::Stopped,
            open,
        }
    }

    fn set_level(level: u8) -> Command {
        Command::Level(LevelCommand::Set {
            level: Percent::saturating(level),
            transition_ms: None,
        })
    }

    const ON: Command = Command::OnOff(OnOffCommand::On);
    const OFF: Command = Command::OnOff(OnOffCommand::Off);

    #[test]
    fn a_light_that_is_off_is_just_switched_off() {
        // Its brightness is known, but setting it would switch it back on.
        let caps = light(Some(false), Some(40));
        assert_eq!(caps.restore_commands(EndpointType::Light), [OFF]);
    }

    #[test]
    fn a_light_that_is_on_gets_its_brightness_and_is_switched_on() {
        let caps = light(Some(true), Some(40));
        assert_eq!(
            caps.restore_commands(EndpointType::Light),
            [set_level(40), ON]
        );
    }

    #[test]
    fn white_tone_is_restored_while_on() {
        let mut caps = light(Some(true), Some(40));
        caps.color_temperature = Some(ColorTemperatureCapability {
            features: ColorTemperatureFeatures {
                min_kelvin: 2700,
                max_kelvin: 6500,
            },
            state: Some(ColorTemperatureState { kelvin: 3000 }),
        });
        let tone = Command::ColorTemperature(ColorTemperatureCommand::Set {
            kelvin: 3000,
            transition_ms: None,
        });
        assert_eq!(
            caps.restore_commands(EndpointType::Light),
            [set_level(40), ON, tone]
        );
        caps.on_off = Some(OnOffCapability::with_state(false));
        assert_eq!(caps.restore_commands(EndpointType::Light), [OFF]);
    }

    #[test]
    fn unknown_state_restores_nothing() {
        assert!(
            Capabilities::default()
                .restore_commands(EndpointType::Light)
                .is_empty()
        );
        // On or off is not known: brightness alone would switch it on.
        assert!(
            light(None, Some(40))
                .restore_commands(EndpointType::Light)
                .is_empty()
        );
        // On, brightness not known yet: only the switch.
        assert_eq!(
            light(Some(true), None).restore_commands(EndpointType::Light),
            [ON]
        );
        assert!(
            cover(CoverKind::Blind, true, None)
                .restore_commands(EndpointType::WindowCovering)
                .is_empty()
        );
    }

    #[test]
    fn read_only_endpoints_restore_nothing() {
        let mut caps = light(Some(true), Some(40));
        caps.on_off = Some(OnOffCapability {
            features: Some(OnOffFeatures { read_only: true }),
            state: Some(OnOffState { on: true }),
        });
        assert!(caps.restore_commands(EndpointType::Outlet).is_empty());
    }

    #[test]
    fn blinds_go_back_to_their_position() {
        let blind = cover(CoverKind::Blind, true, Some(stopped(Some(30), None)));
        assert_eq!(
            blind.restore_commands(EndpointType::WindowCovering),
            [Command::Cover(CoverCommand::SetPosition {
                position: Percent::saturating(30)
            })]
        );
        // Without positions: open or closed, when a sensor says which.
        let closed = cover(CoverKind::Awning, false, Some(stopped(None, Some(false))));
        assert_eq!(
            closed.restore_commands(EndpointType::WindowCovering),
            [Command::Cover(CoverCommand::Close)]
        );
        let open = cover(CoverKind::Awning, false, Some(stopped(None, Some(true))));
        assert_eq!(
            open.restore_commands(EndpointType::WindowCovering),
            [Command::Cover(CoverCommand::Open)]
        );
        let unknown = cover(CoverKind::Awning, false, Some(stopped(None, None)));
        assert!(
            unknown
                .restore_commands(EndpointType::WindowCovering)
                .is_empty()
        );
    }

    #[test]
    fn fans_keep_speed_and_direction() {
        let fan = |on, speed, reversible| Capabilities {
            on_off: Some(OnOffCapability::with_state(on)),
            fan: Some(FanCapability {
                features: FanFeatures {
                    speed_steps: 6,
                    reversible,
                },
                state: Some(FanState {
                    speed,
                    direction: FanDirection::Reverse,
                }),
            }),
            ..Capabilities::default()
        };
        let direction = Command::Fan(FanCommand::SetDirection {
            direction: FanDirection::Reverse,
        });
        let speed = Command::Fan(FanCommand::SetSpeed { speed: 4 });
        assert_eq!(
            fan(true, 4, true).restore_commands(EndpointType::Fan),
            [ON, direction, speed.clone()]
        );
        assert_eq!(
            fan(true, 4, false).restore_commands(EndpointType::Fan),
            [ON, speed]
        );
        // Speed 0 is not a speed the fan can be set to.
        assert_eq!(
            fan(true, 0, false).restore_commands(EndpointType::Fan),
            [ON]
        );
        assert_eq!(
            fan(false, 4, true).restore_commands(EndpointType::Fan),
            [OFF]
        );
    }

    #[test]
    fn nothing_that_guards_access_is_ever_restored() {
        // An open garage door: restoring it would open the home.
        let garage = cover(CoverKind::Garage, false, Some(stopped(None, Some(true))));
        let positioned = cover(CoverKind::Gate, true, Some(stopped(Some(100), Some(true))));
        // Not even closing: a scene never moves these.
        let closed = cover(CoverKind::Garage, false, Some(stopped(None, Some(false))));
        for ty in [
            EndpointType::GarageDoor,
            EndpointType::Gate,
            EndpointType::Door,
            EndpointType::Lock,
        ] {
            for caps in [&garage, &positioned, &closed] {
                assert!(caps.restore_commands(ty).is_empty(), "{ty:?}");
            }
            // A light that the user called a door is still a door.
            assert!(light(Some(true), Some(40)).restore_commands(ty).is_empty());
        }
        let lock = Capabilities {
            lock: Some(LockCapability {
                features: LockFeatures { unlatch: true },
                state: Some(LockState {
                    lock_state: LockStatus::Unlocked,
                }),
            }),
            trigger: Some(TriggerCapability {}),
            ..Capabilities::default()
        };
        // Whatever the type says.
        assert!(lock.restore_commands(EndpointType::Lock).is_empty());
        assert!(lock.restore_commands(EndpointType::Switch).is_empty());
    }

    #[test]
    fn chargers_are_never_restored() {
        let charger = Capabilities {
            on_off: Some(OnOffCapability::with_state(true)),
            ev_charger: Some(EvChargerCapability {
                features: EvChargerFeatures {
                    min_current_a: 6.0,
                    max_current_a: 32.0,
                    modes: Vec::new(),
                    pause: true,
                    adjustable_current: true,
                    lock: true,
                    schedule: true,
                    charging_schedule: None,
                },
                state: None,
            }),
            ..Capabilities::default()
        };
        assert!(charger.restore_commands(EndpointType::EvCharger).is_empty());
        // Even when the user called it something else.
        assert!(charger.restore_commands(EndpointType::Outlet).is_empty());
        // And a plain switch that the user marked as a charger.
        assert!(
            light(Some(true), Some(40))
                .restore_commands(EndpointType::EvCharger)
                .is_empty()
        );
    }

    #[test]
    fn restored_commands_are_supported_and_never_sensitive() {
        let all_types = [
            EndpointType::Light,
            EndpointType::Outlet,
            EndpointType::Switch,
            EndpointType::Fan,
            EndpointType::WindowCovering,
            EndpointType::GarageDoor,
            EndpointType::Gate,
            EndpointType::Door,
            EndpointType::Lock,
            EndpointType::Camera,
            EndpointType::Doorbell,
            EndpointType::Sensor,
            EndpointType::Meter,
            EndpointType::EvCharger,
            EndpointType::RobotVacuum,
        ];
        let endpoints = [
            light(Some(true), Some(40)),
            light(Some(false), None),
            cover(CoverKind::Blind, true, Some(stopped(Some(30), None))),
            cover(CoverKind::Garage, false, Some(stopped(None, Some(true)))),
        ];
        for ty in all_types {
            for caps in &endpoints {
                for command in caps.restore_commands(ty) {
                    assert!(caps.supports(&command), "{command:?} on {ty:?}");
                    let step = SceneStep {
                        target: "a/main".parse().unwrap(),
                        command,
                    };
                    assert!(step.allowed_on(ty), "{step:?} on {ty:?}");
                }
            }
        }
    }

    fn scene(id: &str, steps: Vec<SceneStep>) -> Scene {
        Scene {
            id: SceneId::new(id).unwrap(),
            name: "Good night".to_owned(),
            icon: None,
            steps,
        }
    }

    fn step(target: &str, command: Command) -> SceneStep {
        SceneStep {
            target: target.parse().unwrap(),
            command,
        }
    }

    fn document(scenes: Vec<Scene>) -> Scenes {
        Scenes {
            schema_version: SCENES_SCHEMA_VERSION,
            scenes,
        }
    }

    #[test]
    fn a_plain_scene_is_valid_and_round_trips() {
        let scenes = document(vec![scene(
            "good_night",
            vec![
                step("living_room_light/main", OFF),
                step(
                    "bedroom_blind/main",
                    Command::Cover(CoverCommand::SetPosition {
                        position: Percent::MIN,
                    }),
                ),
            ],
        )]);
        assert_eq!(scenes.validate(), Ok(()));
        let value = serde_json::to_value(&scenes).unwrap();
        assert_eq!(
            value,
            json!({
                "schema_version": 1,
                "scenes": [{
                    "id": "good_night",
                    "name": "Good night",
                    "steps": [
                        { "target": "living_room_light/main",
                          "command": { "capability": "on_off", "action": "off" } },
                        { "target": "bedroom_blind/main",
                          "command": { "capability": "cover", "action": "set_position", "position": 0 } }
                    ]
                }]
            })
        );
        assert_eq!(Scenes::from_json(&value.to_string()).unwrap(), scenes);
        assert_eq!(Scenes::default().validate(), Ok(()));
        assert_eq!(scenes.scenes[0].targets().len(), 2);
    }

    #[test]
    fn validate_refuses_sensitive_steps_and_chargers() {
        for command in [
            Command::Lock(LockCommand::Unlock),
            Command::Lock(LockCommand::Unlatch),
            Command::Lock(LockCommand::Lock),
            Command::Trigger(TriggerCommand::Fire),
            Command::EvCharger(EvChargerCommand::Unlock),
            Command::EvCharger(EvChargerCommand::Pause),
            Command::EvCharger(EvChargerCommand::Resume),
            Command::EvCharger(EvChargerCommand::SetCurrent { amps: 16.0 }),
            Command::RobotVacuum(crate::command::RobotVacuumCommand::Start),
            Command::OnOff(OnOffCommand::Toggle),
            Command::Cover(CoverCommand::Stop),
        ] {
            let scenes = document(vec![scene(
                "good_night",
                vec![step("a/main", OFF), step("b/main", command.clone())],
            )]);
            assert!(
                matches!(scenes.validate(), Err(SceneError::StepNotAllowed { .. })),
                "{command:?}"
            );
            assert!(Scenes::from_json(&serde_json::to_string(&scenes).unwrap()).is_err());
        }
    }

    #[test]
    fn opening_what_guards_access_is_refused_per_endpoint_type() {
        let open = step("garage_door/main", Command::Cover(CoverCommand::Open));
        let close = step("garage_door/main", Command::Cover(CoverCommand::Close));
        let on = step("charger/main", ON);
        assert!(open.allowed_on(EndpointType::WindowCovering));
        assert!(close.allowed_on(EndpointType::WindowCovering));
        for ty in [
            EndpointType::GarageDoor,
            EndpointType::Gate,
            EndpointType::Door,
            EndpointType::Lock,
        ] {
            assert!(!open.allowed_on(ty));
            assert!(!close.allowed_on(ty));
            assert!(!on.allowed_on(ty));
        }
        assert!(on.allowed_on(EndpointType::Light));
        assert!(!on.allowed_on(EndpointType::EvCharger));
        assert!(!on.allowed_on(EndpointType::RobotVacuum));
    }

    #[test]
    fn validate_enforces_limits() {
        let ok = || scene("good_night", vec![step("a/main", OFF)]);

        let mut wrong_version = document(vec![ok()]);
        wrong_version.schema_version = 2;
        assert!(matches!(
            wrong_version.validate(),
            Err(SceneError::UnsupportedSchemaVersion { found: 2, .. })
        ));

        assert_eq!(
            document(vec![ok(), ok()]).validate(),
            Err(SceneError::DuplicateScene(
                SceneId::new("good_night").unwrap()
            ))
        );

        let mut unnamed = ok();
        unnamed.name = "   ".to_owned();
        assert!(matches!(
            document(vec![unnamed]).validate(),
            Err(SceneError::EmptyName { .. })
        ));

        let mut long = ok();
        long.name = "é".repeat(MAX_SCENE_NAME_CHARS + 1);
        assert!(matches!(
            document(vec![long]).validate(),
            Err(SceneError::NameTooLong { .. })
        ));
        let mut longest = ok();
        longest.name = "é".repeat(MAX_SCENE_NAME_CHARS);
        assert_eq!(document(vec![longest]).validate(), Ok(()));

        let mut bad_icon = ok();
        bad_icon.icon = Some("Not An Icon".to_owned());
        assert!(matches!(
            document(vec![bad_icon]).validate(),
            Err(SceneError::InvalidIcon { .. })
        ));
        let mut icon = ok();
        icon.icon = Some("moon".to_owned());
        assert_eq!(document(vec![icon]).validate(), Ok(()));

        assert!(matches!(
            document(vec![scene("good_night", Vec::new())]).validate(),
            Err(SceneError::NoSteps { .. })
        ));
        let many = vec![step("a/main", OFF); MAX_SCENE_STEPS + 1];
        assert!(matches!(
            document(vec![scene("good_night", many)]).validate(),
            Err(SceneError::TooManySteps { .. })
        ));

        let too_many = (0..=MAX_SCENES)
            .map(|n| scene(&format!("scene_{n}"), vec![step("a/main", OFF)]))
            .collect();
        assert!(matches!(
            document(too_many).validate(),
            Err(SceneError::TooManyScenes { .. })
        ));
    }

    #[test]
    fn typed_names_follow_the_rule_for_every_name() {
        assert_eq!(
            typed_scene_name("  Buenas noches ").as_deref(),
            Some("Buenas noches")
        );
        let longest = "ñ".repeat(MAX_SCENE_NAME_CHARS);
        assert_eq!(typed_scene_name(&longest), Some(longest));
        for refused in [
            "",
            "   ",
            "Good\nnight",
            // Looks like "Good night" in a list, is something else.
            "Good night\u{200B}",
            "\u{202E}thgin dooG",
            "Good\u{2066} night",
            &"x".repeat(MAX_SCENE_NAME_CHARS + 1),
        ] {
            assert_eq!(typed_scene_name(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn new_ids_come_from_the_name_and_are_unique() {
        let mut scenes = Scenes::default();
        assert_eq!(scenes.new_id("Good night"), "good_night");
        assert_eq!(scenes.new_id("  Buenas noches!  "), "buenas_noches");
        assert_eq!(scenes.new_id("Salón · cine"), "sal_n_cine");
        assert_eq!(scenes.new_id("夜"), "scene");
        assert_eq!(scenes.new_id("___"), "scene");
        scenes
            .scenes
            .push(scene("good_night", vec![step("a/main", OFF)]));
        assert_eq!(scenes.new_id("Good night"), "good_night_2");
        scenes
            .scenes
            .push(scene("good_night_2", vec![step("a/main", OFF)]));
        assert_eq!(scenes.new_id("good NIGHT"), "good_night_3");
        let long = scenes.new_id(&"a".repeat(500));
        assert!(long.as_str().len() <= MAX_ID_LEN);
    }
}
