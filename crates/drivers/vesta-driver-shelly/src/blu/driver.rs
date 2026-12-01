//! One BLU sensor: a thing of its own, with one endpoint, `main` (type
//! `sensor`), that reports what the Shelly devices of the home hear from it.
//!
//! **Responding** means: at least one Shelly device that is answering knows
//! the sensor, can read it, and heard it within its longest documented
//! silence (twice it, and ten minutes more: [`super::max_silence`]).
//! Otherwise the sensor shows as not responding, and the Hub shows its last
//! state as unavailable, never as current: a door nobody has heard from for
//! too long is not shown as closed. A sensor that only speaks when
//! something happens is still responding between events, because it is
//! documented to speak now and then whatever happens (a door/window sensor
//! at least every 6 hours).
//!
//! **Last heard.** Every time the sensor is heard anew, and when it stops
//! responding, the driver tells the Hub when it was last heard
//! ([`EventSink::availability_heard`]): the time a device heard it, not the
//! time the Hub happened to read that device, so "last heard 3 h ago" is
//! right even just after the Hub starts.
//!
//! Sensors take no commands.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tokio::time::{Instant, sleep_until};
use vesta_core::{
    CapabilityState, Command, DeviceDescriptor, DeviceDriver, DriverContext, DriverError, Endpoint,
    EndpointId, EndpointType, EventKind, EventSink, OccupancyState, Timestamp, async_trait,
};

use super::hearing::View;
use super::{BluConfig, BluEntry, Hearing, Part};

/// The hub's clock, in Unix seconds.
pub(crate) fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |since| since.as_secs_f64())
}

fn timestamp(at: f64) -> Timestamp {
    // Unix seconds as milliseconds: in range for any real clock.
    #[allow(clippy::cast_possible_truncation)]
    Timestamp::from_millisecond((at * 1000.0) as i64).unwrap_or_else(|_| Timestamp::now())
}

/// One BLU sensor of the home.
pub struct BluDriver {
    config: BluConfig,
    hearing: Arc<Hearing>,
    max_silence: Duration,
}

impl std::fmt::Debug for BluDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BluDriver")
            .field("parts", &self.config.parts)
            .field("max_silence", &self.max_silence)
            .finish_non_exhaustive()
    }
}

impl BluDriver {
    /// Builds a sensor's driver from its driver config JSON; it hears
    /// through the Shelly devices that tell `hearing`.
    pub fn from_config(
        value: &Value,
        _context: &DriverContext,
        hearing: Arc<Hearing>,
    ) -> Result<Self, DriverError> {
        Self::new(BluEntry::from_value(value)?.blu, hearing)
    }

    pub fn new(config: BluConfig, hearing: Arc<Hearing>) -> Result<Self, DriverError> {
        config.validate()?;
        let max_silence = config.max_silence();
        Ok(Self {
            config,
            hearing,
            max_silence,
        })
    }

    /// The same, silent for at most `max_silence` (tests).
    #[cfg(test)]
    pub(crate) fn with_silence(mut self, max_silence: Duration) -> Self {
        self.max_silence = max_silence;
        self
    }

    pub fn config(&self) -> &BluConfig {
        &self.config
    }

    /// Whether `view` says the sensor is responding at `now`, and until
    /// when (hub clock).
    fn fresh_until(&self, view: &View, now: f64) -> Option<f64> {
        if view.gateways == 0 {
            return None;
        }
        let until = view.at? + self.max_silence.as_secs_f64();
        (now < until).then_some(until)
    }
}

#[async_trait]
impl DeviceDriver for BluDriver {
    fn describe(&self) -> DeviceDescriptor {
        DeviceDescriptor {
            endpoints: vec![Endpoint {
                id: EndpointId::main(),
                name: "Sensor".to_owned(),
                endpoint_type: EndpointType::Sensor,
                room: None,
                capabilities: self.config.capabilities(),
            }],
        }
    }

    async fn execute(&self, endpoint: &EndpointId, _cmd: Command) -> Result<(), DriverError> {
        if *endpoint != EndpointId::main() {
            return Err(DriverError::UnknownEndpoint(endpoint.clone()));
        }
        Err(DriverError::Unsupported)
    }

    async fn run(&self, sink: EventSink) -> Result<(), DriverError> {
        let endpoint = EndpointId::main();
        let mut changes = self.hearing.subscribe();
        let mut online = false;
        let mut troubled = false;
        // When the Hub was last told the sensor was heard.
        let mut told: Option<f64> = None;
        let mut published: HashMap<Part, CapabilityState> = HashMap::new();
        loop {
            changes.mark_unchanged();
            let now = unix_now();
            let view = self.hearing.view(&self.config.addr, now, self.max_silence);
            let until = self.fresh_until(&view, now);
            if view.gateways == 0 && view.troubled > 0 && !troubled {
                tracing::warn!(
                    "a Shelly device hears a Bluetooth sensor but cannot read it (its encryption key is missing or wrong in the Shelly app)"
                );
            }
            troubled = view.gateways == 0 && view.troubled > 0;
            if let (Some(_), Some(at)) = (until, view.at) {
                if !online || told != Some(at) {
                    if !online {
                        online = true;
                        published.clear();
                        tracing::info!(gateways = view.gateways, "the Bluetooth sensor is heard");
                    }
                    sink.availability_heard(true, timestamp(at)).await?;
                    told = Some(at);
                }
                for part in &self.config.parts {
                    let Some((state, at)) = view.readings.get(part) else {
                        continue;
                    };
                    let before = published.get(part);
                    if before == Some(state) {
                        continue;
                    }
                    let started = matches!(
                        (before, state),
                        (
                            Some(CapabilityState::Occupancy(OccupancyState {
                                occupied: false
                            })),
                            CapabilityState::Occupancy(OccupancyState { occupied: true })
                        )
                    );
                    sink.state(&endpoint, state.clone()).await?;
                    if started {
                        sink.event_at(&endpoint, EventKind::OccupancyDetected, timestamp(*at))
                            .await?;
                    }
                    published.insert(*part, state.clone());
                }
            } else if online {
                online = false;
                published.clear();
                tracing::warn!(
                    gateways = view.gateways,
                    "the Bluetooth sensor has not been heard for too long, or no Shelly device that hears it answers"
                );
                match told {
                    Some(at) => sink.availability_heard(false, timestamp(at)).await?,
                    None => sink.availability(false).await?,
                }
            }
            let wake = until.map(|until| {
                Instant::now() + Duration::from_secs_f64((until - now).clamp(0.0, 86_400.0 * 7.0))
            });
            tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() {
                        // The hearing is gone with the hub.
                        return Ok(());
                    }
                }
                () = sleep_until(wake.unwrap_or_else(Instant::now)), if wake.is_some() => {}
            }
        }
    }
}
