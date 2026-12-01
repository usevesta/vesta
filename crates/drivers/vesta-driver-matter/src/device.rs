//! One Matter device as VESTA sees it: a [`DeviceDriver`] built from its
//! entry in `config.json`, talking to it through the home's
//! [`MatterController`] (`matter.md`, sections 8 and 9).
//!
//! It subscribes to the attributes it maps, publishes each report as the
//! capability's state, and treats a device silent for longer than the
//! subscription's maximum interval as gone: offline, then subscribed again.
//! Commands go out as Matter invokes; the state that comes back through the
//! subscription is what confirms them (the Hub's pending state).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use vesta_core::capability::{
    Capabilities, ColorTemperatureCapability, ColorTemperatureFeatures, ColorTemperatureState,
    LevelCapability, LevelState, OnOffCapability, OnOffState,
};
use vesta_core::command::{ColorTemperatureCommand, LevelCommand, OnOffCommand};
use vesta_core::units::Percent;
use vesta_core::{
    Command, DeviceDescriptor, DeviceDriver, DriverError, Endpoint, EndpointId, EndpointType,
    EventSink,
};

use crate::config::{KelvinRange, MatterConfig, MatterEndpoint};
use crate::controller::{
    ControllerError, Described, LightClusters, LightCommand, MatterController, Report, Reported,
    Reports,
};
use crate::mapping::{
    cluster, device_type, kelvin_to_mireds, level_to_percent, mireds_to_kelvin, percent_to_level,
    transition_tenths,
};

/// Waits after a failed subscription, doubling up to the last.
const RETRY_DELAYS: [Duration; 5] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
];
/// Margin on the subscription's maximum interval before a silent device
/// counts as gone.
const SILENCE_MARGIN: Duration = Duration::from_secs(15);

/// A Matter device of the home.
pub struct MatterDevice {
    config: MatterConfig,
    controller: Arc<MatterController>,
}

impl MatterDevice {
    pub fn from_config(
        value: &serde_json::Value,
        controller: Arc<MatterController>,
    ) -> Result<Self, DriverError> {
        Ok(Self {
            config: MatterConfig::from_value(value)?,
            controller,
        })
    }

    fn endpoint(&self, id: &EndpointId) -> Result<&MatterEndpoint, DriverError> {
        self.config
            .endpoint(id)
            .ok_or_else(|| DriverError::UnknownEndpoint(id.clone()))
    }

    fn clusters(&self) -> Vec<LightClusters> {
        self.config
            .endpoints
            .iter()
            .map(|e| LightClusters {
                endpoint: e.endpoint,
                on_off: e.on_off,
                level: e.level,
                color_temperature: e.color_temperature.is_some(),
            })
            .collect()
    }

    async fn publish(&self, sink: &EventSink, reports: &[Report]) -> Result<(), DriverError> {
        for report in reports {
            let Some(endpoint) = self
                .config
                .endpoints
                .iter()
                .find(|e| e.endpoint == report.endpoint)
            else {
                continue;
            };
            match report.value {
                Reported::OnOff(on) if endpoint.on_off => {
                    sink.state(&endpoint.id, OnOffState { on }).await?;
                }
                Reported::Level(Some(level)) if endpoint.level => {
                    if let Ok(level) = Percent::new(level_to_percent(level)) {
                        sink.state(&endpoint.id, LevelState { level }).await?;
                    }
                }
                Reported::Mireds(mireds) if endpoint.color_temperature.is_some() => {
                    if let Some(kelvin) = mireds_to_kelvin(mireds) {
                        sink.state(&endpoint.id, ColorTemperatureState { kelvin })
                            .await?;
                    }
                }
                // A null level (never set), or something this endpoint does
                // not map: the driver never invents a state.
                _ => {}
            }
        }
        Ok(())
    }
}

fn driver_error(error: ControllerError) -> DriverError {
    match error {
        ControllerError::Timeout => DriverError::Timeout,
        ControllerError::Stopped | ControllerError::Interrupted => DriverError::Offline,
        // Details stay in the Hub's log; never shown as such.
        other => DriverError::Protocol(other.to_string()),
    }
}

#[async_trait]
impl DeviceDriver for MatterDevice {
    fn describe(&self) -> DeviceDescriptor {
        DeviceDescriptor {
            endpoints: self
                .config
                .endpoints
                .iter()
                .map(|e| Endpoint {
                    id: e.id.clone(),
                    name: e.name.clone(),
                    endpoint_type: e.endpoint_type,
                    room: None,
                    capabilities: Capabilities {
                        on_off: e.on_off.then(OnOffCapability::default),
                        level: e.level.then(LevelCapability::default),
                        color_temperature: e.color_temperature.map(|range| {
                            ColorTemperatureCapability {
                                features: ColorTemperatureFeatures {
                                    min_kelvin: range.min_kelvin,
                                    max_kelvin: range.max_kelvin,
                                },
                                state: None,
                            }
                        }),
                        ..Capabilities::default()
                    },
                })
                .collect(),
        }
    }

    async fn execute(&self, endpoint: &EndpointId, cmd: Command) -> Result<(), DriverError> {
        let endpoint = self.endpoint(endpoint)?;
        let command = match cmd {
            Command::OnOff(command) if endpoint.on_off => match command {
                OnOffCommand::On => LightCommand::On,
                OnOffCommand::Off => LightCommand::Off,
                OnOffCommand::Toggle => LightCommand::Toggle,
            },
            Command::Level(LevelCommand::Set {
                level,
                transition_ms,
            }) if endpoint.level => LightCommand::Level {
                level: percent_to_level(level.get()),
                transition_tenths: transition_tenths(transition_ms),
            },
            Command::ColorTemperature(ColorTemperatureCommand::Set {
                kelvin,
                transition_ms,
            }) => {
                let Some(range) = endpoint.color_temperature else {
                    return Err(DriverError::Unsupported);
                };
                // The range is checked when the entry is read (min <= max).
                let kelvin = kelvin.max(range.min_kelvin).min(range.max_kelvin);
                LightCommand::ColorTemperature {
                    mireds: kelvin_to_mireds(kelvin).ok_or(DriverError::Unsupported)?,
                    transition_tenths: transition_tenths(transition_ms),
                }
            }
            _ => return Err(DriverError::Unsupported),
        };
        self.controller
            .command(self.config.node_id, endpoint.endpoint, command)
            .await
            .map_err(driver_error)
    }

    /// Added without proving who made it (D3): marked for good.
    fn unverified(&self) -> bool {
        !self.config.verified
    }

    async fn run(&self, sink: EventSink) -> Result<(), DriverError> {
        if let Some(address) = self.config.address {
            self.controller
                .know_address(self.config.node_id, address)
                .await;
        }
        let mut failures = 0usize;
        loop {
            let reports = Arc::new(Reports::default());
            match self
                .controller
                .subscribe(self.config.node_id, self.clusters(), reports.clone())
                .await
            {
                Ok(subscribed) => {
                    failures = 0;
                    sink.availability(true).await?;
                    self.publish(&sink, &subscribed.priming).await?;
                    let silence = Duration::from_secs(u64::from(subscribed.max_interval_secs))
                        + SILENCE_MARGIN;
                    // Until the controller drops it, or the device falls
                    // silent: gone until subscribed again.
                    while let Ok(latest) = tokio::time::timeout(silence, reports.next()).await {
                        self.publish(&sink, &latest).await?;
                    }
                    tracing::info!(
                        node = format_args!("{:#x}", self.config.node_id),
                        "a Matter device stopped reporting"
                    );
                    sink.availability(false).await?;
                }
                Err(ControllerError::Stopped) => {
                    sink.availability(false).await?;
                    return Ok(());
                }
                Err(error) => {
                    if failures == 0 {
                        tracing::info!(
                            node = format_args!("{:#x}", self.config.node_id),
                            %error,
                            "a Matter device does not answer"
                        );
                        sink.availability(false).await?;
                    }
                    let delay = RETRY_DELAYS[failures.min(RETRY_DELAYS.len() - 1)];
                    failures += 1;
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }
}

/// The endpoints VESTA shows for a device, from its descriptor: lights,
/// plugs and switches with On/Off, their level and white tone. An endpoint
/// with none of those is left out.
pub fn endpoints_from(described: &[Described]) -> Vec<MatterEndpoint> {
    let mut mapped: Vec<MatterEndpoint> = described
        .iter()
        .filter(|d| d.clusters.contains(&cluster::ON_OFF))
        .map(|d| {
            let endpoint_type = endpoint_type(&d.device_types);
            MatterEndpoint {
                id: EndpointId::main(),
                endpoint: d.endpoint,
                endpoint_type,
                name: default_name(endpoint_type).to_owned(),
                on_off: true,
                level: d.clusters.contains(&cluster::LEVEL_CONTROL),
                color_temperature: d.mireds_range.and_then(|(a, b)| {
                    // The *max* mireds is the warmest, so the min Kelvin. A
                    // device that gives them the wrong way round is read the
                    // right way.
                    let (min_mireds, max_mireds) = (a.min(b), a.max(b));
                    Some(KelvinRange {
                        min_kelvin: mireds_to_kelvin(max_mireds)?,
                        max_kelvin: mireds_to_kelvin(min_mireds)?,
                    })
                }),
            }
        })
        .collect();
    // An endpoint listed twice is mapped once.
    let mut seen = std::collections::BTreeSet::new();
    mapped.retain(|e| seen.insert(e.endpoint));
    if mapped.len() > 1 {
        for endpoint in &mut mapped {
            if let Ok(id) = EndpointId::new(format!("ep{}", endpoint.endpoint)) {
                endpoint.id = id;
            }
        }
    }
    mapped
}

fn endpoint_type(device_types: &[u32]) -> EndpointType {
    let lights = [
        device_type::ON_OFF_LIGHT,
        device_type::DIMMABLE_LIGHT,
        device_type::COLOR_TEMPERATURE_LIGHT,
        device_type::EXTENDED_COLOR_LIGHT,
    ];
    let plugs = [
        device_type::ON_OFF_PLUG_IN_UNIT,
        device_type::DIMMABLE_PLUG_IN_UNIT,
    ];
    if device_types.iter().any(|t| lights.contains(t)) {
        EndpointType::Light
    } else if device_types.iter().any(|t| plugs.contains(t)) {
        EndpointType::Outlet
    } else {
        EndpointType::Switch
    }
}

fn default_name(endpoint_type: EndpointType) -> &'static str {
    match endpoint_type {
        EndpointType::Light => "Light",
        EndpointType::Outlet => "Plug",
        _ => "Switch",
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn described(endpoint: u16, device_types: &[u32], clusters: &[u32]) -> Described {
        Described {
            endpoint,
            device_types: device_types.to_vec(),
            clusters: clusters.to_vec(),
            mireds_range: None,
        }
    }

    #[test]
    fn a_white_tone_light_becomes_one_light_with_its_range() {
        let mut light = described(
            1,
            &[device_type::COLOR_TEMPERATURE_LIGHT],
            &[
                cluster::DESCRIPTOR,
                cluster::ON_OFF,
                cluster::LEVEL_CONTROL,
                cluster::COLOR_CONTROL,
            ],
        );
        light.mireds_range = Some((153, 500));
        let root = described(0, &[0x0016], &[cluster::DESCRIPTOR]);
        let endpoints = endpoints_from(&[root, light]);
        assert_eq!(endpoints.len(), 1);
        let main = &endpoints[0];
        assert_eq!(main.id, EndpointId::main());
        assert_eq!(main.endpoint_type, EndpointType::Light);
        assert!(main.on_off && main.level);
        assert_eq!(
            main.color_temperature,
            Some(KelvinRange {
                min_kelvin: 2000,
                max_kelvin: 6536
            })
        );
    }

    #[test]
    fn a_two_gang_switch_becomes_two_endpoints_and_a_plug_an_outlet() {
        let endpoints = endpoints_from(&[
            described(
                1,
                &[device_type::MOUNTED_ON_OFF_CONTROL],
                &[cluster::ON_OFF],
            ),
            described(
                2,
                &[device_type::MOUNTED_ON_OFF_CONTROL],
                &[cluster::ON_OFF],
            ),
        ]);
        let ids: Vec<_> = endpoints.iter().map(|e| e.id.to_string()).collect();
        assert_eq!(ids, ["ep1", "ep2"]);
        assert!(
            endpoints
                .iter()
                .all(|e| e.endpoint_type == EndpointType::Switch)
        );

        let plug = endpoints_from(&[described(
            1,
            &[device_type::ON_OFF_PLUG_IN_UNIT],
            &[cluster::ON_OFF],
        )]);
        assert_eq!(plug[0].endpoint_type, EndpointType::Outlet);
        assert!(!plug[0].level);
    }
}
