//! Driver for Shelly devices of the current generations (Gen2 and later:
//! Plus, Pro, Gen3, Gen4), which share one local RPC API. Gen1 devices
//! speak another API and are not supported.
//!
//! One driver instance is one device. Its parts (relays, dimmers, covers,
//! energy meters) become endpoints with brand-free capabilities
//! ([`model`] has the table). The driver:
//!
//! - **reads** the device's state from its push channel, the WebSocket at
//!   `ws://<device>/rpc` ([`push`]; `wss://` for a device that asked for
//!   HTTPS): the full status once, then what
//!   changes (`NotifyStatus`), and the full status again every 30 s to
//!   check the channel still works. While the channel is down (or with
//!   `"push": false`) it polls `Shelly.GetStatus` over HTTP ([`http`])
//!   every few seconds, and keeps trying the channel again, less and less
//!   often. A device that stops answering becomes unavailable (after three
//!   failed reads); nothing stale is shown as current.
//! - **sends** only the everyday requests of a closed list ([`rpc::Request`]):
//!   switch on and off, brightness, open, close, stop and go to a position.
//!   Never configuration, never a safety setting (power limits,
//!   calibration, protections), never a reboot or an update. The device's
//!   own protections keep working as they do without VESTA (AGENTS.md
//!   rule 7), and its buttons and app keep working too.
//! - **signs in** to a device with a password the documented way (digest
//!   authentication, [`digest`]); the password lives in the device's
//!   config only and is never logged.
//! - **speaks HTTPS** to a device that asked for it when it was added
//!   (factory firmware 2.0.0 and later redirect plain HTTP to HTTPS), to
//!   the key it showed then and to no other ([`tls`]); never plain HTTP to
//!   it again.
//! - **follows** the device when its address changes: after a minute
//!   without answers it looks for it by its id on the home network
//!   ([`discovery`]).
//!
//! Households add their devices from the panel: [`account::ShellyDevices`]
//! finds them on the home network, asks for a password only when one is
//! set, and writes the device entries.
//!
//! **Bluetooth sensors** ([`blu`]): a device of the current generations
//! (Pro, Gen3, Gen4) passes on what the Shelly BLU sensors paired with it
//! say. Its driver tells a [`blu::Hearing`] shared by every Shelly entry of
//! the home ([`factory`]), and each sensor is a thing of its own
//! ([`blu::BluDriver`]): `{ "blu": { "addr": …, "parts": [...] } }`.
//!
//! Everything here follows Shelly's published Gen2+ API documentation
//! (<https://shelly-api-docs.shelly.cloud/gen2/>); each module names the
//! pages it follows. It has been tested against mocked devices only:
//! `README.md` lists what a first real device must confirm.
//!
//! Config (`devices[].config` in `config.json`, see [`ShellyConfig`]):
//!
//! ```json
//! { "host": "192.0.2.21", "device_id": "shellyplusplugs-000000000001",
//!   "components": [{ "type": "switch", "id": 0, "power": true }] }
//! ```

pub mod account;
pub mod blu;
mod config;
mod digest;
pub mod discovery;
mod http;
#[cfg(any(test, feature = "mock"))]
pub mod mock;
mod model;
pub mod new_device;
mod push;
mod rpc;
#[cfg(test)]
mod tests;
mod tls;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout};
use vesta_core::{
    CapabilityKind, CapabilityState, Command, CoverCommand, DeviceDescriptor, DeviceDriver,
    DriverContext, DriverError, EndpointId, EventSink, LevelCommand, OnOffCommand, async_trait,
};

pub use crate::account::ShellyDevices;
use crate::blu::{BluDriver, Hearing};
use crate::config::{Address, Route};
pub use crate::config::{
    Component, DEFAULT_POLL_INTERVAL_MS, DEFAULT_REQUEST_TIMEOUT_MS, Https, MAX_COMPONENTS,
    MAX_POLL_INTERVAL_MS, MAX_REQUEST_TIMEOUT_MS, MIN_POLL_INTERVAL_MS, MIN_REQUEST_TIMEOUT_MS,
    Password, ShellyConfig,
};
use crate::discovery::{Finder, Mdns};
use crate::http::Http;
use crate::push::{Incoming, Push};
use crate::rpc::{Failure, Request};
pub use crate::tls::{InvalidKeyPin, KeyPin};

/// The `driver` key of Shelly devices in `config.json`.
pub const DRIVER: &str = "shelly";

/// A driver factory for every Shelly entry of one home: a Shelly device, or
/// a BLU sensor one of them hears (`{ "blu": … }`). The sensors hear
/// through the devices built by the same factory, so a hub registers one.
pub fn factory()
-> impl Fn(&Value, &DriverContext) -> Result<Arc<dyn DeviceDriver>, DriverError> + Send + Sync + 'static
{
    let hearing = Hearing::new();
    move |config, context| {
        if blu::is_entry(config) {
            Ok(Arc::new(BluDriver::from_config(
                config,
                context,
                Arc::clone(&hearing),
            )?) as Arc<dyn DeviceDriver>)
        } else {
            Ok(Arc::new(ShellyDriver::from_config_hearing(
                config,
                context,
                Arc::clone(&hearing),
            )?) as Arc<dyn DeviceDriver>)
        }
    }
}

/// How the driver paces itself. Tests shorten everything.
#[derive(Debug, Clone, Copy)]
struct Timing {
    /// Between two readings over HTTP (while the push channel is down).
    poll: Duration,
    request_timeout: Duration,
    /// With the push channel: the full status again this often, which
    /// also proves the channel still works.
    reconcile: Duration,
    /// Trying the push channel again after it failed: from this…
    push_retry_min: Duration,
    /// …doubling up to this.
    push_retry_max: Duration,
    /// Failed readings in a row before the device shows as not responding.
    offline_after: u32,
    /// Longest wait between readings while it does not answer.
    max_backoff: Duration,
    /// A command, including the fresh reading after it, ends within this
    /// (the Hub gives up after 5 s).
    command_budget: Duration,
    /// Look for the device elsewhere after it failed for this long…
    rediscover_after: Duration,
    /// …and at most this often…
    rescan_every: Duration,
    /// …listening this long.
    listen: Duration,
}

impl Timing {
    fn new(config: &ShellyConfig) -> Self {
        Self {
            poll: config.poll_interval(),
            request_timeout: config.request_timeout(),
            reconcile: Duration::from_secs(30),
            push_retry_min: Duration::from_secs(5),
            push_retry_max: Duration::from_secs(300),
            offline_after: 3,
            max_backoff: Duration::from_secs(30),
            command_budget: Duration::from_millis(4_500),
            rediscover_after: Duration::from_secs(60),
            rescan_every: Duration::from_secs(600),
            listen: Duration::from_secs(4),
        }
    }
}

/// A fresh reading, asked for by a command; answered once published.
type Refresh = oneshot::Sender<()>;

/// What the device loop knows.
#[derive(Debug, Default)]
struct Watch {
    /// The device's full status as last read.
    status: Map<String, Value>,
    published: HashMap<(EndpointId, CapabilityKind), CapabilityState>,
    online: bool,
    failures: u32,
    failing_since: Option<Instant>,
    last_scan: Option<Instant>,
    /// The last failure was a refusal (a changed key, or HTTPS asked with
    /// no key noted): the device did answer at its address, so it is not
    /// looked for elsewhere.
    refused: bool,
    /// What the device hears from Bluetooth sensors.
    ears: blu::Ears,
}

/// One Shelly device.
pub struct ShellyDriver {
    config: ShellyConfig,
    timing: Timing,
    http: Http,
    finder: Arc<dyn Finder>,
    /// Who VESTA says it is in its requests (`src`).
    src: String,
    /// Where the device is now (changes when it is found elsewhere).
    address: RwLock<Address>,
    /// The device's id: only this device is ever read or controlled.
    known_id: Mutex<Option<String>>,
    /// The last answer came from our device and it is responding: commands
    /// are only sent then.
    ours: AtomicBool,
    refresh_tx: mpsc::Sender<Refresh>,
    refresh_rx: tokio::sync::Mutex<mpsc::Receiver<Refresh>>,
    /// Where it tells what it hears from Bluetooth sensors, as `token`.
    hearing: Arc<Hearing>,
    token: u64,
}

impl Drop for ShellyDriver {
    /// Removed from the home (or restarted): what it heard no longer
    /// counts.
    fn drop(&mut self) {
        self.hearing.forget(self.token);
    }
}

impl std::fmt::Debug for ShellyDriver {
    /// Without the address or the password: driver config never reaches
    /// logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellyDriver")
            .field("components", &self.config.components)
            .field("read_only", &self.config.read_only)
            .field("push", &self.config.push)
            .finish_non_exhaustive()
    }
}

/// Forgets what a device's loop heard when the loop ends.
struct Forget<'a>(&'a Hearing, u64);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.0.forget(self.1);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `vesta-` and a few random hex digits: how VESTA names itself to the
/// device ("you can choose whatever string you like").
pub(crate) fn source_name() -> String {
    let mut bytes = [0u8; 4];
    if getrandom::fill(&mut bytes).is_err() {
        return "vesta".to_owned();
    }
    format!("vesta-{:08x}", u32::from_le_bytes(bytes))
}

impl ShellyDriver {
    /// Builds a driver from the device's driver config JSON.
    pub fn from_config(
        value: &serde_json::Value,
        context: &DriverContext,
    ) -> Result<Self, DriverError> {
        Self::from_config_hearing(value, context, Hearing::new())
    }

    /// The same, telling `hearing` what it hears from Bluetooth sensors.
    pub fn from_config_hearing(
        value: &serde_json::Value,
        _context: &DriverContext,
        hearing: Arc<Hearing>,
    ) -> Result<Self, DriverError> {
        Self::with_hearing(ShellyConfig::from_value(value)?, hearing)
    }

    pub fn new(config: ShellyConfig) -> Result<Self, DriverError> {
        Self::with_hearing(config, Hearing::new())
    }

    /// A device that tells `hearing` what it hears from Bluetooth sensors.
    pub fn with_hearing(config: ShellyConfig, hearing: Arc<Hearing>) -> Result<Self, DriverError> {
        config.validate()?;
        let timing = Timing::new(&config);
        Self::build(config, timing, Arc::new(Mdns::new()), hearing)
    }

    fn build(
        config: ShellyConfig,
        timing: Timing,
        finder: Arc<dyn Finder>,
        hearing: Arc<Hearing>,
    ) -> Result<Self, DriverError> {
        let address = config.address()?;
        let src = source_name();
        let http = Http::new(timing.request_timeout, config.password.clone(), src.clone())?;
        let (refresh_tx, refresh_rx) = mpsc::channel(8);
        Ok(Self {
            known_id: Mutex::new(config.device_id.clone()),
            ours: AtomicBool::new(false),
            config,
            timing,
            http,
            finder,
            src,
            address: RwLock::new(address),
            refresh_tx,
            refresh_rx: tokio::sync::Mutex::new(refresh_rx),
            token: hearing.token(),
            hearing,
        })
    }

    pub fn config(&self) -> &ShellyConfig {
        &self.config
    }

    fn address(&self) -> Address {
        self.address
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How the device is reached now: its address, and HTTPS to its pinned
    /// key when its entry has one (never plain HTTP then).
    fn route(&self) -> Route {
        Route {
            address: self.address(),
            https: self.config.https,
        }
    }

    fn known_id(&self) -> Option<String> {
        lock(&self.known_id).clone()
    }

    /// The component behind `endpoint`.
    fn part(&self, endpoint: &EndpointId) -> Option<config::Component> {
        self.config
            .components
            .iter()
            .copied()
            .find(|component| &model::endpoint_id(*component, &self.config.components) == endpoint)
    }

    /// Whether an answer came from our device. A device that does not say
    /// is taken at its word only when no id is known yet.
    fn accept(&self, src: Option<&str>) -> Result<(), Failure> {
        let mut known = lock(&self.known_id);
        match (known.as_deref(), src) {
            (Some(ours), Some(src)) if ours == src => Ok(()),
            (Some(_), Some(_)) => {
                self.ours.store(false, Ordering::SeqCst);
                Err(Failure::Protocol(
                    "a different device answers at this address".to_owned(),
                ))
            }
            (Some(_), None) => Ok(()),
            (None, Some(src)) if config::valid_device_id(src) => {
                *known = Some(src.to_owned());
                Ok(())
            }
            (None, _) => Ok(()),
        }
    }

    /// The one request a command needs, or why it cannot be sent.
    fn plan(&self, component: config::Component, cmd: &Command) -> Result<Request, DriverError> {
        use config::Component as C;
        let read_only = || {
            tracing::info!("command refused: the device is set up as read-only");
            Err(DriverError::ReadOnly)
        };
        Ok(match (component, cmd) {
            (C::Switch { .. } | C::Light { .. }, Command::OnOff(_) | Command::Level(_))
                if self.config.read_only =>
            {
                return read_only();
            }
            (C::Switch { id, .. }, Command::OnOff(OnOffCommand::On)) => {
                Request::SwitchSet { id, on: true }
            }
            (C::Switch { id, .. }, Command::OnOff(OnOffCommand::Off)) => {
                Request::SwitchSet { id, on: false }
            }
            (C::Switch { id, .. }, Command::OnOff(OnOffCommand::Toggle)) => {
                Request::SwitchToggle { id }
            }
            (C::Light { id, .. }, Command::OnOff(OnOffCommand::On | OnOffCommand::Off)) => {
                Request::LightSet {
                    id,
                    on: Some(matches!(cmd, Command::OnOff(OnOffCommand::On))),
                    brightness: None,
                    transition_s: None,
                }
            }
            (C::Light { id, .. }, Command::OnOff(OnOffCommand::Toggle)) => {
                Request::LightToggle { id }
            }
            (
                C::Light { id, .. },
                Command::Level(LevelCommand::Set {
                    level,
                    transition_ms,
                }),
            ) => Request::LightSet {
                id,
                // Like Matter's MoveToLevelWithOnOff: the slider lights the
                // lamp.
                on: (level.get() > 0).then_some(true),
                brightness: Some(level.get()),
                transition_s: transition_ms.map(|ms| f64::from(ms) / 1000.0),
            },
            (C::Cover { id, .. }, Command::Cover(CoverCommand::Open)) => Request::CoverOpen { id },
            (C::Cover { id, .. }, Command::Cover(CoverCommand::Close)) => {
                Request::CoverClose { id }
            }
            (C::Cover { id, .. }, Command::Cover(CoverCommand::Stop)) => Request::CoverStop { id },
            (
                C::Cover { id, position, .. },
                Command::Cover(CoverCommand::SetPosition { position: to }),
            ) => {
                if !position {
                    // "Cover will not accept the command if: Cover is not
                    // calibrated".
                    return Err(DriverError::Unsupported);
                }
                Request::CoverGoToPosition { id, pos: to.get() }
            }
            _ => return Err(DriverError::Unsupported),
        })
    }

    /// Asks the device loop for a fresh reading and waits (within the
    /// command's budget) until it was published, so the screen shows the
    /// result before the command is confirmed.
    async fn refresh(&self, started: Instant) {
        let (done, published) = oneshot::channel();
        if self.refresh_tx.try_send(done).is_err() {
            return;
        }
        let remaining = self.timing.command_budget.saturating_sub(started.elapsed());
        let _ = timeout(remaining, published).await;
    }

    /// Publishes what changed since the last time.
    async fn publish(&self, sink: &EventSink, watch: &mut Watch) -> Result<(), DriverError> {
        for component in &self.config.components {
            let endpoint = model::endpoint_id(*component, &self.config.components);
            for state in model::states(*component, &watch.status) {
                let key = (endpoint.clone(), state.kind());
                if watch.published.get(&key) != Some(&state) {
                    sink.state(&endpoint, state.clone()).await?;
                    watch.published.insert(key, state);
                }
            }
        }
        Ok(())
    }

    /// A full status came from our device.
    async fn answered(
        &self,
        sink: &EventSink,
        watch: &mut Watch,
        status: Map<String, Value>,
    ) -> Result<(), DriverError> {
        watch.status = status;
        watch.failures = 0;
        watch.failing_since = None;
        watch.refused = false;
        self.ours.store(true, Ordering::SeqCst);
        if !watch.online {
            watch.online = true;
            tracing::info!("the Shelly device answers");
            sink.availability(true).await?;
        }
        watch.ears.clock(&watch.status, blu::unix_now());
        self.hear(watch).await;
        self.publish(sink, watch).await
    }

    /// Tells the home's [`Hearing`] what the device hears from Bluetooth
    /// sensors, reading which sensor each component is first when that is
    /// not known yet (or the device's settings changed).
    async fn hear(&self, watch: &mut Watch) {
        if !blu::has_blu(&watch.status) {
            if watch.ears.told {
                watch.ears.told = false;
                self.hearing.forget(self.token);
            }
            return;
        }
        let now = Instant::now();
        if watch.ears.needs_map(&watch.status, now) {
            watch.ears.tried(now);
            let id = self.known_id();
            // Bounded: commands wait for the same connection meanwhile.
            let limit = self.timing.request_timeout.saturating_mul(2);
            match blu::read_map(&self.http, &self.route(), id.as_deref(), limit).await {
                Ok(map) => {
                    tracing::debug!(
                        sensors = map.devices.len(),
                        "read which Bluetooth sensors the Shelly device hears"
                    );
                    watch.ears.set_map(map, &watch.status);
                }
                Err(failure) => {
                    watch.ears.failed();
                    tracing::debug!(%failure, "could not read which Bluetooth sensors the Shelly device hears");
                }
            }
        }
        if !watch.ears.current(&watch.status) {
            // Which sensor is which may have changed: nothing is told
            // until it is read again.
            if watch.ears.told {
                watch.ears.told = false;
                self.hearing.forget(self.token);
            }
            return;
        }
        let heard = watch.ears.hear(&watch.status, blu::unix_now());
        self.hearing.tell(self.token, heard);
        watch.ears.told = true;
    }

    /// A reading failed. After a few in a row the device shows as not
    /// responding, and what was shown is published again when it is back.
    async fn missed(
        &self,
        sink: &EventSink,
        watch: &mut Watch,
        failure: &Failure,
    ) -> Result<(), DriverError> {
        watch.failures = watch.failures.saturating_add(1);
        watch.failing_since.get_or_insert_with(Instant::now);
        watch.refused = matches!(failure, Failure::KeyChanged | Failure::AsksForHttps { .. });
        if watch.failures == 1 && watch.refused {
            // Not a device that is away: one the home will not talk to
            // until a person adds it again. Said once per streak.
            tracing::warn!(%failure, "the Shelly device is not used");
        }
        if watch.online && watch.failures >= self.timing.offline_after {
            watch.online = false;
            watch.published.clear();
            self.ours.store(false, Ordering::SeqCst);
            // Nothing it heard counts while it does not answer.
            self.hearing.forget(self.token);
            watch.ears.told = false;
            tracing::warn!(%failure, "the Shelly device stopped answering");
            sink.availability(false).await?;
        } else {
            tracing::debug!(%failure, failures = watch.failures, "reading the Shelly device failed");
        }
        Ok(())
    }

    /// One reading over HTTP.
    async fn read(&self) -> Result<Map<String, Value>, Failure> {
        let answer = self.http.call(&self.route(), Request::GetStatus).await?;
        self.accept(answer.src.as_deref())?;
        match answer.result {
            Value::Object(status) => Ok(status),
            _ => Err(Failure::Protocol("the device sent no status".to_owned())),
        }
    }

    /// Listens to the push channel until it fails. Returns quietly when it
    /// cannot be opened (polling carries on).
    async fn listen(
        &self,
        sink: &EventSink,
        watch: &mut Watch,
        refresh: &mut mpsc::Receiver<Refresh>,
    ) -> Result<(), DriverError> {
        let opened = Push::open(
            &self.route(),
            self.src.clone(),
            self.config.password.clone(),
            self.timing.request_timeout,
        )
        .await;
        let (mut push, src, status) = match opened {
            Ok(opened) => opened,
            Err(failure) => {
                tracing::debug!(%failure, "no push channel from the Shelly device; reading it now and then");
                return Ok(());
            }
        };
        if let Err(failure) = self.accept(src.as_deref()) {
            tracing::warn!(%failure, "the push channel is not our device's");
            push.close().await;
            return Ok(());
        }
        self.answered(sink, watch, status).await?;
        tracing::debug!("the Shelly device pushes its changes");
        let mut asked: Option<(u64, Instant)> = None;
        let mut waiting: Vec<Refresh> = Vec::new();
        let mut next_check = Instant::now() + self.timing.reconcile;
        loop {
            let answer_by = asked.map_or(next_check, |(_, by)| by);
            tokio::select! {
                incoming = push.next() => match incoming {
                    Ok(Incoming::Changed { src, patch }) => {
                        if self.accept(src.as_deref()).is_err() {
                            break;
                        }
                        model::overlay(&mut watch.status, &patch);
                        if blu::touches(&patch) {
                            self.hear(watch).await;
                        }
                        self.publish(sink, watch).await?;
                    }
                    Ok(Incoming::Full { src, status, answers }) => {
                        if self.accept(src.as_deref()).is_err() {
                            break;
                        }
                        self.answered(sink, watch, status).await?;
                        if let (Some(id), Some((wanted, _))) = (answers, asked)
                            && id >= wanted
                        {
                            asked = None;
                            next_check = Instant::now() + self.timing.reconcile;
                            for done in waiting.drain(..) {
                                let _ = done.send(());
                            }
                        }
                    }
                    Ok(Incoming::Other | Incoming::Events { .. } | Incoming::Answered { .. }) => {}
                    Err(failure) => {
                        tracing::info!(%failure, "the Shelly device's push channel ended");
                        break;
                    }
                },
                () = sleep_until(answer_by) => {
                    if asked.is_some() {
                        let failure = Failure::Timeout;
                        tracing::info!("the Shelly device's push channel stopped answering");
                        self.missed(sink, watch, &failure).await?;
                        break;
                    }
                    match push.ask_status().await {
                        Ok(id) => asked = Some((id, Instant::now() + self.timing.request_timeout)),
                        Err(_) => break,
                    }
                },
                request = refresh.recv() => match request {
                    Some(done) => {
                        waiting.push(done);
                        if asked.is_none() {
                            match push.ask_status().await {
                                Ok(id) => asked = Some((id, Instant::now() + self.timing.request_timeout)),
                                Err(_) => break,
                            }
                        }
                    }
                    // The driver holds the sender: never happens.
                    None => return Ok(()),
                },
            }
        }
        // Commands still waiting are served by the reading that follows.
        push.close().await;
        Ok(())
    }

    fn should_rediscover(&self, watch: &Watch) -> bool {
        self.config.rediscover
            && !watch.online
            && !watch.refused
            && self.known_id().is_some()
            && watch
                .failing_since
                .is_some_and(|since| since.elapsed() >= self.timing.rediscover_after)
            && watch
                .last_scan
                .is_none_or(|at| at.elapsed() >= self.timing.rescan_every)
    }

    /// Looks for our device (same id) on the home network and follows it
    /// to its new address. Returns whether it was found.
    async fn rediscover(&self) -> bool {
        let Some(id) = self.known_id() else {
            return false;
        };
        let current = self.address();
        let heard: Vec<_> = self
            .finder
            .find(self.timing.listen)
            .await
            .into_iter()
            .filter(|heard| heard.address() != current)
            .collect();
        if heard.is_empty() {
            return false;
        }
        tracing::info!(
            devices = heard.len(),
            "the Shelly device does not answer; looking for it on the home network"
        );
        match discovery::find_again(heard, &id, self.config.https, self.timing.request_timeout)
            .await
        {
            Some(found) => {
                tracing::info!(from = %current, to = %found, "found the Shelly device at a new address");
                *self.address.write().unwrap_or_else(PoisonError::into_inner) = found;
                true
            }
            None => {
                tracing::info!("the Shelly device was not found on the home network");
                false
            }
        }
    }

    fn retry_delay(&self, watch: &Watch) -> Duration {
        if watch.online {
            return self.timing.poll;
        }
        let doublings = watch.failures.saturating_sub(1).min(5);
        self.timing
            .poll
            .saturating_mul(1 << doublings)
            .min(self.timing.max_backoff.max(self.timing.poll))
    }
}

#[async_trait]
impl DeviceDriver for ShellyDriver {
    fn describe(&self) -> DeviceDescriptor {
        DeviceDescriptor {
            endpoints: self
                .config
                .components
                .iter()
                .map(|component| {
                    model::describe(*component, &self.config.components, self.config.read_only)
                })
                .collect(),
        }
    }

    async fn execute(&self, endpoint: &EndpointId, cmd: Command) -> Result<(), DriverError> {
        let component = self
            .part(endpoint)
            .ok_or_else(|| DriverError::UnknownEndpoint(endpoint.clone()))?;
        let request = self.plan(component, &cmd)?;
        if !self.ours.load(Ordering::SeqCst) {
            // Not read yet, not responding, or another device answers at
            // its address.
            return Err(DriverError::Offline);
        }
        let started = Instant::now();
        let answer = timeout(
            self.timing.command_budget,
            self.http.call(&self.route(), request),
        )
        .await
        .map_err(|_| DriverError::Timeout)?;
        match answer {
            Ok(answer) => {
                if let Err(failure) = self.accept(answer.src.as_deref()) {
                    tracing::warn!(%failure, request = request.method(), "the answer came from another device");
                    return Err(failure.into());
                }
                tracing::info!(request = request.method(), "sent to the Shelly device");
            }
            Err(failure) => {
                tracing::warn!(%failure, request = request.method(), "the Shelly device did not take a command");
                return Err(failure.into());
            }
        }
        self.refresh(started).await;
        Ok(())
    }

    async fn run(&self, sink: EventSink) -> Result<(), DriverError> {
        // One loop at a time; a restarted loop picks up where the last one
        // stopped.
        let mut refresh = self.refresh_rx.lock().await;
        // What a loop heard counts only while it runs.
        let _forget = Forget(&self.hearing, self.token);
        self.hearing.forget(self.token);
        let mut watch = Watch::default();
        let mut push_at = Instant::now();
        let mut push_backoff = self.timing.push_retry_min;
        let mut next_read = Instant::now();
        loop {
            if self.config.push && Instant::now() >= push_at {
                let started = Instant::now();
                self.listen(&sink, &mut watch, &mut refresh).await?;
                if started.elapsed() >= self.timing.push_retry_max {
                    // It worked for a good while: try again soon.
                    push_backoff = self.timing.push_retry_min;
                }
                push_at = Instant::now() + push_backoff;
                push_backoff = push_backoff
                    .saturating_mul(2)
                    .min(self.timing.push_retry_max);
                next_read = Instant::now();
            }
            let wake = if self.config.push {
                next_read.min(push_at)
            } else {
                next_read
            };
            let mut waiting = Vec::new();
            tokio::select! {
                () = sleep_until(wake) => {}
                request = refresh.recv() => match request {
                    Some(done) => waiting.push(done),
                    // The driver holds the sender: never happens.
                    None => return Ok(()),
                },
            }
            // Commands that came in meanwhile share this reading.
            while let Ok(done) = refresh.try_recv() {
                waiting.push(done);
            }
            if waiting.is_empty() && Instant::now() < next_read {
                // Woken to try the push channel again.
                continue;
            }
            match self.read().await {
                Ok(status) => {
                    self.answered(&sink, &mut watch, status).await?;
                    next_read = Instant::now() + self.timing.poll;
                }
                Err(failure) => {
                    self.missed(&sink, &mut watch, &failure).await?;
                    next_read = Instant::now() + self.retry_delay(&watch);
                    if self.should_rediscover(&watch) {
                        watch.last_scan = Some(Instant::now());
                        if self.rediscover().await {
                            next_read = Instant::now();
                            push_at = Instant::now();
                        }
                    }
                }
            }
            for done in waiting {
                let _ = done.send(());
            }
        }
    }
}
