//! What a device's parts are in VESTA's terms, and how its status reads as
//! capability state.
//!
//! | Component | Endpoint type | Capabilities |
//! |---|---|---|
//! | `switch` | `switch` | `on_off`; `power_meter` (`load`) when it measures power |
//! | `light` | `light` | `on_off`, `level`; `power_meter` (`load`) when it measures power |
//! | `cover` | `window_covering` | `cover` (`shutter`; `position` only when calibrated); `power_meter` (`load`) |
//! | `em` (three phases) | `meter` | `power_meter` (`grid`): the total of the phases, energy from `emdata` |
//! | `em1` (one channel) | `meter` | `power_meter` (`grid` for channel 0, `load` for the others), energy from `em1data` |
//! | `pm1` | `meter` | `power_meter` (`load`) |
//!
//! A device with one part has one endpoint, `main`; otherwise each part is
//! `<type>_<id>` (`switch_0`, `em1_1`).
//!
//! Sources (Shelly's Gen2+ API documentation, "ComponentsAndServices"):
//! the "Status" tables of `Switch`, `Light`, `Cover`, `EM`, `EMData`,
//! `EM1`, `EM1Data` and `PM1`, and "Notifications" for how a partial
//! status (`NotifyStatus`) lays over a full one. Units there: W, V, A, Wh,
//! brightness and cover position in percent, `100` fully open — the same
//! as VESTA's, so nothing is converted.
//!
//! Choices made here, where the documentation leaves it open:
//! - **Energy of switches, lights, covers and `pm1` is not reported.** Their
//!   `aenergy.total` can be reset from the Shelly app, and the documentation
//!   does not say whether it survives a power cut; a counter that may reset
//!   is not a lifetime counter (`capabilities.md`). `emdata` and `em1data`
//!   are documented as "perpetual counters" and are reported.
//! - **The sign of power is passed on as the device reports it.** The
//!   documentation does not say what a negative `act_power` means; its own
//!   `EM.GetStatus` example shows a negative phase. On a `grid` meter
//!   VESTA reads negative as exporting, as `capabilities.md` says.
//! - **No reading while the meter reports `power_meter_failure`** or a
//!   value is `null`: the last one stays, nothing is made up.
//! - A three-phase meter is one endpoint (the total): VESTA's model has no
//!   phases, and three `grid` meters would read as three connections.

use serde_json::{Map, Value};
use vesta_core::{
    Capabilities, CapabilityState, CoverCapability, CoverFeatures, CoverKind, CoverMotion,
    CoverState, Endpoint, EndpointId, EndpointType, LevelCapability, LevelState, MeterRole,
    OnOffCapability, OnOffFeatures, OnOffState, Percent, PowerMeterCapability, PowerMeterFeatures,
    PowerMeterState,
};

use crate::config::Component;

/// The endpoint of `component` on a device with these `components`.
pub(crate) fn endpoint_id(component: Component, components: &[Component]) -> EndpointId {
    if components.len() == 1 {
        return EndpointId::main();
    }
    // `<type>_<id>` is always lowercase snake_case.
    EndpointId::new(format!("{}_{}", component.kind(), component.id()))
        .unwrap_or_else(|_| EndpointId::main())
}

/// The default meter role of `component` (the installer may change it).
pub(crate) const fn meter_role(component: Component) -> MeterRole {
    match component {
        Component::Em { .. } | Component::Em1 { id: 0 } => MeterRole::Grid,
        _ => MeterRole::Load,
    }
}

fn load_meter() -> PowerMeterCapability {
    PowerMeterCapability {
        features: PowerMeterFeatures {
            role: MeterRole::Load,
            bidirectional: false,
        },
        state: None,
    }
}

fn on_off(read_only: bool) -> OnOffCapability {
    OnOffCapability {
        features: read_only.then_some(OnOffFeatures { read_only: true }),
        state: None,
    }
}

/// What the endpoint of `component` is and can do. `read_only`: VESTA only
/// watches it (no switch, no brightness slider).
pub(crate) fn describe(
    component: Component,
    components: &[Component],
    read_only: bool,
) -> Endpoint {
    let number = u16::from(component.id()) + 1;
    let (name, endpoint_type, capabilities) = match component {
        Component::Switch { power, .. } => (
            format!("Switch {number}"),
            EndpointType::Switch,
            Capabilities {
                on_off: Some(on_off(read_only)),
                power_meter: power.then(load_meter),
                ..Capabilities::default()
            },
        ),
        Component::Light { power, .. } => (
            format!("Light {number}"),
            EndpointType::Light,
            Capabilities {
                on_off: Some(on_off(read_only)),
                // `level` has no "watch only": without it there is no slider.
                level: (!read_only).then(LevelCapability::default),
                power_meter: power.then(load_meter),
                ..Capabilities::default()
            },
        ),
        Component::Cover {
            position, power, ..
        } => (
            format!("Shutter {number}"),
            EndpointType::WindowCovering,
            Capabilities {
                cover: Some(CoverCapability {
                    features: CoverFeatures {
                        kind: CoverKind::Shutter,
                        position,
                        stop: true,
                    },
                    state: None,
                }),
                power_meter: power.then(load_meter),
                ..Capabilities::default()
            },
        ),
        Component::Em { .. } | Component::Em1 { .. } | Component::Pm1 { .. } => (
            match component {
                Component::Em { .. } => "Energy meter".to_owned(),
                Component::Pm1 { .. } => "Power meter".to_owned(),
                _ => format!("Meter {number}"),
            },
            EndpointType::Meter,
            Capabilities {
                power_meter: Some(PowerMeterCapability {
                    features: PowerMeterFeatures {
                        role: meter_role(component),
                        // They count returned energy apart: power flows
                        // both ways through them.
                        bidirectional: true,
                    },
                    state: None,
                }),
                ..Capabilities::default()
            },
        ),
    };
    Endpoint {
        id: endpoint_id(component, components),
        name,
        endpoint_type,
        room: None,
        capabilities,
    }
}

/// Lays a partial status (`NotifyStatus`) over a known one: "This should
/// yield identical results to what would be returned by a fresh GetStatus
/// call." Keys sent as `null` are gone; `ts` is the notification's time.
pub(crate) fn overlay(status: &mut Map<String, Value>, patch: &Map<String, Value>) {
    for (key, value) in patch {
        if key == "ts" {
            continue;
        }
        merge(status, key, value);
    }
}

fn merge(target: &mut Map<String, Value>, key: &str, value: &Value) {
    match value {
        Value::Null => {
            target.remove(key);
        }
        Value::Object(patch) => match target.get_mut(key) {
            Some(Value::Object(known)) => {
                for (inner, value) in patch {
                    merge(known, inner, value);
                }
            }
            _ => {
                target.insert(key.to_owned(), value.clone());
            }
        },
        other => {
            target.insert(key.to_owned(), other.clone());
        }
    }
}

/// A full status without its time (`NotifyFullStatus` carries `ts`).
pub(crate) fn full(params: &Map<String, Value>) -> Map<String, Value> {
    let mut status = params.clone();
    status.remove("ts");
    status
}

fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn percent(value: Option<&Value>) -> Option<Percent> {
    // Saturating cast: the clamp keeps it in range.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    number(value).map(|n| Percent::saturating(n.clamp(0.0, 100.0).round() as u8))
}

fn has_error(status: &Value, error: &str) -> bool {
    status
        .get("errors")
        .and_then(Value::as_array)
        .is_some_and(|errors| errors.iter().any(|e| e.as_str() == Some(error)))
}

/// Power, voltage and current of a part that measures them, under the
/// documented names.
fn power_reading(status: &Value, power_key: &str) -> Option<PowerMeterState> {
    if has_error(status, "power_meter_failure") {
        return None;
    }
    let power_w = number(status.get(power_key))?;
    Some(PowerMeterState {
        voltage_v: number(status.get("voltage")),
        current_a: number(status.get("current")),
        ..PowerMeterState::power(power_w)
    })
}

/// The capability states the device's `status` gives the endpoint of
/// `component`, in the order they are published. What is not in the
/// status (or is `null`) is left out.
pub(crate) fn states(component: Component, status: &Map<String, Value>) -> Vec<CapabilityState> {
    let Some(part) = status.get(&component.key()) else {
        return Vec::new();
    };
    let mut states: Vec<CapabilityState> = Vec::new();
    let output = || part.get("output").and_then(Value::as_bool);
    match component {
        Component::Switch { power, .. } => {
            if let Some(on) = output() {
                states.push(OnOffState { on }.into());
            }
            if power && let Some(reading) = power_reading(part, "apower") {
                states.push(reading.into());
            }
        }
        Component::Light { power, .. } => {
            if let Some(on) = output() {
                states.push(OnOffState { on }.into());
            }
            if let Some(level) = percent(part.get("brightness")) {
                states.push(LevelState { level }.into());
            }
            if power && let Some(reading) = power_reading(part, "apower") {
                states.push(reading.into());
            }
        }
        Component::Cover {
            position, power, ..
        } => {
            let motion = match part.get("state").and_then(Value::as_str) {
                Some("opening") => Some(CoverMotion::Opening),
                Some("closing") => Some(CoverMotion::Closing),
                Some("open" | "closed" | "stopped") => Some(CoverMotion::Stopped),
                // `calibrating` (moving, but neither way on purpose) and
                // anything new: unknown.
                _ => None,
            };
            if let Some(motion) = motion {
                states.push(
                    CoverState {
                        position: if position {
                            percent(part.get("current_pos"))
                        } else {
                            None
                        },
                        motion,
                        open: None,
                    }
                    .into(),
                );
            }
            if power && let Some(reading) = power_reading(part, "apower") {
                states.push(reading.into());
            }
        }
        Component::Em { .. } => {
            if !has_error(part, "power_meter_failure")
                && let Some(power_w) = number(part.get("total_act_power"))
            {
                let counters = component.counters_key().and_then(|key| status.get(&key));
                states.push(
                    PowerMeterState {
                        energy_wh: counters.and_then(|c| number(c.get("total_act"))),
                        energy_exported_wh: counters.and_then(|c| number(c.get("total_act_ret"))),
                        ..PowerMeterState::power(power_w)
                    }
                    .into(),
                );
            }
        }
        Component::Em1 { .. } => {
            if let Some(reading) = power_reading(part, "act_power") {
                let counters = component.counters_key().and_then(|key| status.get(&key));
                states.push(
                    PowerMeterState {
                        energy_wh: counters.and_then(|c| number(c.get("total_act_energy"))),
                        energy_exported_wh: counters
                            .and_then(|c| number(c.get("total_act_ret_energy"))),
                        ..reading
                    }
                    .into(),
                );
            }
        }
        Component::Pm1 { .. } => {
            if let Some(reading) = power_reading(part, "apower") {
                states.push(reading.into());
            }
        }
    }
    states
}

/// The parts of a device VESTA can show, read from its full status: what
/// finding a device writes into its config.
pub(crate) fn components_of(status: &Map<String, Value>) -> Vec<Component> {
    let mut found: Vec<Component> = Vec::new();
    for (key, part) in status {
        let Some((kind, id)) = key.split_once(':') else {
            continue;
        };
        let Ok(id) = id.parse::<u8>() else {
            continue;
        };
        let power = part.get("apower").is_some();
        let component = match kind {
            "switch" => Component::Switch { id, power },
            "light" => Component::Light { id, power },
            "cover" => Component::Cover {
                id,
                position: part.get("pos_control").and_then(Value::as_bool) == Some(true),
                power,
            },
            "em" => Component::Em { id },
            "em1" => Component::Em1 { id },
            "pm1" => Component::Pm1 { id },
            _ => continue,
        };
        found.push(component);
    }
    found.sort();
    found
}

/// Kinds of parts this driver cannot show yet, for a device's icon in the
/// list of what was found (`cct`, `rgb`, `rgbw`: lights in colour).
pub(crate) fn other_kind(status: &Map<String, Value>) -> EndpointType {
    let has = |kind: &str| {
        status
            .keys()
            .any(|key| key.split_once(':').is_some_and(|(k, _)| k == kind))
    };
    if has("cct") || has("rgb") || has("rgbw") {
        EndpointType::Light
    } else {
        EndpointType::Sensor
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn object(text: &str) -> Map<String, Value> {
        match serde_json::from_str(text).unwrap() {
            Value::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    fn status_with(key: &str, part: &str) -> Map<String, Value> {
        let mut status = Map::new();
        status.insert(key.to_owned(), Value::Object(object(part)));
        status
    }

    const PRO4PM: &str = include_str!("../fixtures/pro4pm-status.json");

    #[test]
    fn a_pro_4pm_is_four_metered_switches() {
        let status = object(PRO4PM);
        let components = components_of(&status);
        assert_eq!(
            components,
            (0..4)
                .map(|id| Component::Switch { id, power: true })
                .collect::<Vec<_>>(),
            "inputs, wifi, sys… are not parts"
        );
        let endpoints: Vec<Endpoint> = components
            .iter()
            .map(|c| describe(*c, &components, false))
            .collect();
        let ids: Vec<&str> = endpoints.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["switch_0", "switch_1", "switch_2", "switch_3"]);
        assert_eq!(endpoints[0].endpoint_type, EndpointType::Switch);
        assert_eq!(endpoints[0].name, "Switch 1");
        let meter = endpoints[0].capabilities.power_meter.as_ref().unwrap();
        assert_eq!(meter.features.role, MeterRole::Load);
        assert!(
            !endpoints[0]
                .capabilities
                .on_off
                .as_ref()
                .unwrap()
                .read_only()
        );

        assert_eq!(
            states(components[0], &status),
            vec![
                OnOffState { on: true }.into(),
                PowerMeterState {
                    voltage_v: Some(237.5),
                    ..PowerMeterState::power(8.9)
                }
                .into(),
            ],
            "energy is left out: `aenergy` is not a lifetime counter"
        );
        assert_eq!(
            states(components[1], &status)[0],
            OnOffState { on: false }.into()
        );
    }

    #[test]
    fn one_part_is_main() {
        let plug = [Component::Switch { id: 0, power: true }];
        let endpoint = describe(plug[0], &plug, false);
        assert_eq!(endpoint.id, "main");
        let status = status_with("switch:0", include_str!("../fixtures/switch-status.json"));
        assert_eq!(
            states(plug[0], &status),
            vec![
                OnOffState { on: false }.into(),
                PowerMeterState {
                    voltage_v: Some(225.9),
                    current_a: Some(0.0),
                    ..PowerMeterState::power(0.0)
                }
                .into(),
            ]
        );
        // A relay without metering has no meter.
        let relay = [Component::Switch {
            id: 0,
            power: false,
        }];
        assert!(
            describe(relay[0], &relay, false)
                .capabilities
                .power_meter
                .is_none()
        );
        assert_eq!(
            states(relay[0], &status),
            vec![OnOffState { on: false }.into()]
        );
    }

    #[test]
    fn a_dimmer() {
        let light = [Component::Light {
            id: 0,
            power: false,
        }];
        let endpoint = describe(light[0], &light, false);
        assert_eq!(endpoint.endpoint_type, EndpointType::Light);
        assert!(endpoint.capabilities.level.is_some());
        let status = status_with("light:0", include_str!("../fixtures/light-status.json"));
        assert_eq!(
            states(light[0], &status),
            vec![
                OnOffState { on: false }.into(),
                LevelState {
                    level: Percent::new(50).unwrap()
                }
                .into(),
            ]
        );
        // Watched only: no switch, no slider.
        let watched = describe(light[0], &light, true);
        assert!(watched.capabilities.on_off.unwrap().read_only());
        assert!(watched.capabilities.level.is_none());
    }

    #[test]
    fn covers_with_and_without_calibration() {
        let text = include_str!("../fixtures/cover-status.json");
        let status = status_with("cover:0", text);
        assert_eq!(
            components_of(&status),
            [Component::Cover {
                id: 0,
                position: true,
                power: true
            }]
        );
        let calibrated = [Component::Cover {
            id: 0,
            position: true,
            power: false,
        }];
        let endpoint = describe(calibrated[0], &calibrated, false);
        assert_eq!(endpoint.endpoint_type, EndpointType::WindowCovering);
        let features = endpoint.capabilities.cover.unwrap().features;
        assert!(features.position && features.stop);
        assert_eq!(features.kind, CoverKind::Shutter);
        assert_eq!(
            states(calibrated[0], &status),
            vec![
                CoverState {
                    position: Some(Percent::MAX),
                    motion: CoverMotion::Stopped,
                    open: None
                }
                .into()
            ]
        );

        // Not calibrated: no positions, only open, close and stop.
        let mut uncalibrated_part = object(text);
        uncalibrated_part.insert("pos_control".to_owned(), false.into());
        uncalibrated_part.remove("current_pos");
        uncalibrated_part.insert("state".to_owned(), "closing".into());
        let mut uncalibrated = Map::new();
        uncalibrated.insert("cover:0".to_owned(), Value::Object(uncalibrated_part));
        let found = components_of(&uncalibrated);
        assert_eq!(
            found,
            [Component::Cover {
                id: 0,
                position: false,
                power: true
            }]
        );
        assert!(
            !describe(found[0], &found, false)
                .capabilities
                .cover
                .unwrap()
                .features
                .position
        );
        assert_eq!(
            states(found[0], &uncalibrated)[0],
            CoverState {
                position: None,
                motion: CoverMotion::Closing,
                open: None
            }
            .into()
        );

        for (state, motion) in [
            ("opening", Some(CoverMotion::Opening)),
            ("closed", Some(CoverMotion::Stopped)),
            ("stopped", Some(CoverMotion::Stopped)),
            ("calibrating", None),
        ] {
            let mut part = object(text);
            part.insert("state".to_owned(), state.into());
            let mut status = Map::new();
            status.insert("cover:0".to_owned(), Value::Object(part));
            let got = states(calibrated[0], &status).first().cloned();
            let want = motion.map(|motion| {
                CapabilityState::from(CoverState {
                    position: Some(Percent::MAX),
                    motion,
                    open: None,
                })
            });
            assert_eq!(got, want, "{state}");
        }
    }

    #[test]
    fn a_three_phase_meter_is_its_total() {
        let mut status = status_with("em:0", include_str!("../fixtures/em-status.json"));
        status.insert(
            "emdata:0".to_owned(),
            Value::Object(object(include_str!("../fixtures/emdata-status.json"))),
        );
        let components = components_of(&status);
        assert_eq!(
            components,
            [Component::Em { id: 0 }],
            "emdata is not a part"
        );
        let endpoint = describe(components[0], &components, false);
        assert_eq!(endpoint.id, "main");
        assert_eq!(endpoint.endpoint_type, EndpointType::Meter);
        let features = endpoint.capabilities.power_meter.unwrap().features;
        assert_eq!(features.role, MeterRole::Grid);
        assert!(features.bidirectional);
        assert_eq!(
            states(components[0], &status),
            vec![
                PowerMeterState {
                    energy_wh: Some(0.0),
                    energy_exported_wh: Some(0.0),
                    ..PowerMeterState::power(2484.782)
                }
                .into()
            ]
        );
        // Exporting: negative, as the device says.
        let mut exporting = status.clone();
        exporting["em:0"]["total_act_power"] = json!(-1200.5);
        exporting["emdata:0"]["total_act"] = json!(5_000.0);
        exporting["emdata:0"]["total_act_ret"] = json!(812.25);
        assert_eq!(
            states(components[0], &exporting),
            vec![
                PowerMeterState {
                    energy_wh: Some(5_000.0),
                    energy_exported_wh: Some(812.25),
                    ..PowerMeterState::power(-1200.5)
                }
                .into()
            ]
        );
        // A failing meter and an unknown value give no reading.
        let mut failing = status.clone();
        failing["em:0"]["errors"] = json!(["power_meter_failure"]);
        assert!(states(components[0], &failing).is_empty());
        let mut unknown = status;
        unknown["em:0"]["total_act_power"] = Value::Null;
        assert!(states(components[0], &unknown).is_empty());
    }

    #[test]
    fn a_two_channel_meter() {
        let em1 = object(include_str!("../fixtures/em1-status.json"));
        let em1data = object(include_str!("../fixtures/em1data-status.json"));
        let mut status = Map::new();
        for id in 0..2 {
            let mut part = em1.clone();
            part.insert("id".to_owned(), id.into());
            status.insert(format!("em1:{id}"), Value::Object(part));
            let mut counters = em1data.clone();
            counters.insert("id".to_owned(), id.into());
            status.insert(format!("em1data:{id}"), Value::Object(counters));
        }
        status.insert(
            "switch:0".to_owned(),
            json!({ "id": 0, "source": "init", "output": false }),
        );
        let components = components_of(&status);
        assert_eq!(
            components,
            [
                Component::Switch {
                    id: 0,
                    power: false
                },
                Component::Em1 { id: 0 },
                Component::Em1 { id: 1 }
            ]
        );
        let endpoints: Vec<Endpoint> = components
            .iter()
            .map(|c| describe(*c, &components, false))
            .collect();
        let ids: Vec<&str> = endpoints.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["switch_0", "em1_0", "em1_1"]);
        let roles: Vec<MeterRole> = endpoints[1..]
            .iter()
            .map(|e| e.capabilities.power_meter.as_ref().unwrap().features.role)
            .collect();
        assert_eq!(roles, [MeterRole::Grid, MeterRole::Load]);
        assert_eq!(endpoints[2].name, "Meter 2");
        assert_eq!(
            states(components[1], &status),
            vec![
                PowerMeterState {
                    energy_wh: Some(0.0),
                    energy_exported_wh: Some(0.0),
                    voltage_v: Some(236.1),
                    current_a: Some(4.029),
                    ..PowerMeterState::power(951.2)
                }
                .into()
            ],
            "an out-of-range current is still a reading"
        );
    }

    #[test]
    fn a_power_meter() {
        let text = include_str!("../fixtures/pm1-status.json");
        let failing = status_with("pm1:0", text);
        let components = components_of(&failing);
        assert_eq!(components, [Component::Pm1 { id: 0 }]);
        assert_eq!(
            describe(components[0], &components, false).name,
            "Power meter"
        );
        assert!(
            states(components[0], &failing).is_empty(),
            "the documented example reports power_meter_failure"
        );
        let mut working = failing.clone();
        working["pm1:0"]["errors"] = json!([]);
        working["pm1:0"]["apower"] = json!(42.5);
        assert_eq!(
            states(components[0], &working),
            vec![
                PowerMeterState {
                    voltage_v: Some(225.9),
                    current_a: Some(0.0),
                    ..PowerMeterState::power(42.5)
                }
                .into()
            ]
        );
    }

    #[test]
    fn notifications_lay_over_the_status() {
        let mut status = object(PRO4PM);
        let notify: Value =
            serde_json::from_str(include_str!("../fixtures/notify-status.json")).unwrap();
        let Value::Object(params) = &notify["params"] else {
            panic!("params");
        };
        let switch = Component::Switch { id: 0, power: true };
        // Switch 0 starts on; the button turned it... on again: nothing
        // else in its status changes.
        overlay(&mut status, params);
        assert_eq!(status["switch:0"]["output"], true);
        assert_eq!(status["switch:0"]["source"], "button");
        assert_eq!(status["switch:0"]["apower"], 8.9, "the rest stays");
        assert!(!status.contains_key("ts"));

        let off = object(
            r#"{ "ts": 1.0, "switch:0": { "id": 0, "output": false, "timer_started_at": null } }"#,
        );
        overlay(&mut status, &off);
        assert_eq!(states(switch, &status)[0], OnOffState { on: false }.into());
        assert!(
            status["switch:0"].get("timer_started_at").is_none(),
            "a key sent as null is gone"
        );
        // A new component appears whole.
        overlay(
            &mut status,
            &object(r#"{ "switch:9": { "id": 9, "output": true } }"#),
        );
        assert_eq!(status["switch:9"]["output"], true);

        let replaced = full(&object(
            r#"{ "ts": 2.0, "switch:0": { "id": 0, "output": true } }"#,
        ));
        assert!(!replaced.contains_key("ts"));
        assert_eq!(replaced.len(), 1);
    }

    #[test]
    fn kinds_this_driver_cannot_show() {
        assert_eq!(
            other_kind(&object(r#"{ "rgbw:0": {}, "input:0": {} }"#)),
            EndpointType::Light
        );
        assert_eq!(
            other_kind(&object(r#"{ "temperature:0": {}, "humidity:0": {} }"#)),
            EndpointType::Sensor
        );
        assert!(components_of(&object(r#"{ "cct:0": {}, "input:0": {}, "sys": {} }"#)).is_empty());
    }
}
