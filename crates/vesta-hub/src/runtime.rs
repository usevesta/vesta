//! Device runtime: builds drivers, keeps the current state of every device
//! and routes commands.
//!
//! ```text
//! driver.run(sink) ──mpsc──▶ record_updates ──▶ snapshot cache (source of truth)
//!                                          └──▶ EventBus ──▶ WebSocket sessions
//! ```
//!
//! Updates are recorded in the cache *before* they are published, and
//! sessions subscribe *before* taking their snapshot, so a client never
//! misses an update (it may see one twice, which is harmless: `state`
//! always carries the full capability state).
//!
//! Devices can be added while the Hub runs ([`Runtime::add_devices`]):
//! every driver is built first, the new entries are saved through the
//! [`ConfigStore`], and only then do they go live (cache, then a resync for
//! every session, then their loops). A failure at any point adds nothing.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use anyhow::{Context, bail};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};
use vesta_core::{
    AvailabilityChange, BusEvent, BusRecv, CommandError, CommandRequest, DeviceConfig,
    DeviceDescriptor, DeviceDriver, DeviceId, DriverContext, DriverError, Endpoint, EventBus,
    EventSink, HubConfig, RejectReason, Snapshot, Subscription, Target, Timestamp,
};
use vesta_drivers::{BuildError, Registry};

use crate::HubOptions;
use crate::access::CommandRights;
use crate::dashboard::write_private;

/// Updates buffered between drivers and the cache. Bounded so a runaway
/// driver applies backpressure instead of growing memory; never lossy.
const UPDATE_BUFFER: usize = 1024;
const RESTART_MIN: Duration = Duration::from_secs(1);
const RESTART_MAX: Duration = Duration::from_secs(60);
/// A device loop that ran at least this long resets the restart backoff.
const HEALTHY_RUN: Duration = Duration::from_secs(60);

pub(crate) struct Runtime {
    /// In config order; devices added later come last. Never held across an
    /// `.await`.
    devices: RwLock<Vec<vesta_core::Device>>,
    /// Grows when devices are added. Never held across an `.await`.
    drivers: RwLock<HashMap<DeviceId, Arc<dyn DeviceDriver>>>,
    /// Every configured device, including those whose driver could not be
    /// built (their ids are taken too). Hub-side only: these hold device
    /// secrets and never reach a client or a log. Never held across an
    /// `.await`.
    configs: RwLock<Vec<DeviceConfig>>,
    /// Builds the drivers of devices added later.
    registry: Registry,
    /// Where added devices are saved.
    store: RwLock<Arc<dyn ConfigStore>>,
    /// Where each device keeps its own durable state, for the devices
    /// added after start too.
    driver_state: crate::StateStorage,
    /// One addition at a time: checking ids, saving and going live are one
    /// step.
    adding: tokio::sync::Mutex<()>,
    /// The loops of devices added after start.
    added: Mutex<JoinSet<()>>,
    /// Feeds `record_updates`.
    updates: mpsc::Sender<BusEvent>,
    /// Bumped when the set of devices changes: every session resyncs.
    changed: watch::Sender<u64>,
    bus: EventBus,
    command_timeout: Duration,
    slow_command_timeout: Duration,
}

impl Runtime {
    /// Builds a driver for every configured device, each with its own
    /// durable state (`options.driver_state`), and spawns the device loops
    /// into `tasks`. A device whose driver cannot be built is skipped (and
    /// logged) so one bad entry never takes the others down.
    pub(crate) fn start(
        config: &HubConfig,
        registry: &Registry,
        options: &HubOptions,
        tasks: &mut JoinSet<()>,
    ) -> Arc<Self> {
        let mut devices = Vec::new();
        let mut drivers = HashMap::new();
        for device_config in &config.devices {
            let context = DriverContext::new(options.driver_state.open(&device_config.id));
            let driver = match registry.build(device_config, &context) {
                Ok(driver) => driver,
                Err(error) => {
                    tracing::error!(%error, "device skipped");
                    continue;
                }
            };
            devices.push(assemble(device_config, driver.describe()));
            drivers.insert(device_config.id.clone(), driver);
        }
        tracing::info!(devices = devices.len(), "device runtime starting");

        let (tx, rx) = mpsc::channel(UPDATE_BUFFER);
        for (id, driver) in &drivers {
            tasks.spawn(supervise(id.clone(), Arc::clone(driver), tx.clone()));
        }
        let (changed, _) = watch::channel(0);
        let runtime = Arc::new(Self {
            devices: RwLock::new(devices),
            drivers: RwLock::new(drivers),
            configs: RwLock::new(config.devices.clone()),
            registry: registry.clone(),
            store: RwLock::new(Arc::new(MemoryConfigStore)),
            driver_state: options.driver_state.clone(),
            adding: tokio::sync::Mutex::new(()),
            added: Mutex::new(JoinSet::new()),
            updates: tx,
            changed,
            bus: EventBus::new(options.bus_capacity),
            command_timeout: options.command_timeout,
            slow_command_timeout: options.slow_command_timeout,
        });
        tasks.spawn(record_updates(Arc::clone(&runtime), rx));
        runtime
    }

    /// Whether devices added now survive a restart.
    pub(crate) fn saves_durably(&self) -> bool {
        self.store
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_durable()
    }

    pub(crate) fn set_store(&self, store: Arc<dyn ConfigStore>) {
        *self.store.write().unwrap_or_else(PoisonError::into_inner) = store;
    }

    /// The home's devices as configured, for a sign-in that needs to know
    /// what is already there. Holds device secrets: Hub-side only.
    pub(crate) fn device_configs(&self) -> Vec<DeviceConfig> {
        self.configs
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Adds devices to the running home, all or nothing. In order: ids that
    /// are already taken get a free one, every driver is built, the entries
    /// are saved, and only then they go live: cache first, then every
    /// session is told to resync, then the device loops start (so a session
    /// never sees an update for a device it has no snapshot of). Returns
    /// how many were added.
    ///
    /// Not cancel safe between saving and going live: callers run it in a
    /// task of its own.
    pub(crate) async fn add_devices(&self, mut new: Vec<DeviceConfig>) -> Result<usize, AddError> {
        let _adding = self.adding.lock().await;
        {
            let configs = self.configs.read().unwrap_or_else(PoisonError::into_inner);
            // An entry identical to one already here (same driver, same
            // settings) is the same device: it is not added again, whatever
            // id it comes with.
            let mut fresh: Vec<DeviceConfig> = Vec::with_capacity(new.len());
            for device in new {
                let same = |known: &DeviceConfig| {
                    known.driver == device.driver && known.config == device.config
                };
                if !configs.iter().any(same) && !fresh.iter().any(same) {
                    fresh.push(device);
                }
            }
            new = fresh;
            for index in 0..new.len() {
                let (earlier, rest) = new.split_at_mut(index);
                let device = &mut rest[0];
                let taken = |id: &DeviceId| {
                    configs.iter().any(|known| &known.id == id)
                        || earlier.iter().any(|known| &known.id == id)
                };
                if taken(&device.id) {
                    device.id = free_id(&device.id, taken).ok_or(AddError::NoFreeId)?;
                }
            }
        }
        if new.is_empty() {
            return Ok(0);
        }
        let mut built = Vec::with_capacity(new.len());
        for config in &new {
            // Like a device configured from the start: its own durable state.
            let context = DriverContext::new(self.driver_state.open(&config.id));
            let driver = self
                .registry
                .build(config, &context)
                .map_err(AddError::Build)?;
            built.push((assemble(config, driver.describe()), driver));
        }

        let store = Arc::clone(&*self.store.read().unwrap_or_else(PoisonError::into_inner));
        let to_store = new.clone();
        tokio::task::spawn_blocking(move || store.add_devices(&to_store))
            .await
            .context("config store task failed")
            .and_then(|stored| stored)
            .map_err(AddError::Store)?;

        // Saved: from here on nothing can fail and nothing awaits.
        let added = built.len();
        {
            let mut drivers = self.drivers.write().unwrap_or_else(PoisonError::into_inner);
            for (device, driver) in &built {
                drivers.insert(device.id.clone(), Arc::clone(driver));
            }
        }
        self.write()
            .extend(built.iter().map(|(device, _)| device.clone()));
        self.configs
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(new);
        self.changed
            .send_modify(|generation| *generation = generation.wrapping_add(1));
        let mut loops = self.added.lock().unwrap_or_else(PoisonError::into_inner);
        for (device, driver) in built {
            loops.spawn(supervise(device.id, driver, self.updates.clone()));
        }
        tracing::info!(devices = added, "devices added");
        Ok(added)
    }

    /// Stops the loops of devices added after start (the others belong to
    /// the Hub's own task set).
    pub(crate) async fn stop(&self) {
        let mut loops =
            std::mem::take(&mut *self.added.lock().unwrap_or_else(PoisonError::into_inner));
        loops.shutdown().await;
    }

    fn read(&self) -> RwLockReadGuard<'_, Vec<vesta_core::Device>> {
        self.devices.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Vec<vesta_core::Device>> {
        self.devices.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every device with its current state.
    pub(crate) fn snapshot(&self) -> Snapshot {
        Snapshot {
            devices: self.read().clone(),
        }
    }

    /// Subscribe *before* taking a snapshot (see the module docs).
    pub(crate) fn subscribe(&self) -> Updates {
        Updates {
            bus: self.bus.subscribe(),
            devices: self.changed.subscribe(),
        }
    }

    pub(crate) fn has_target(&self, target: &Target) -> bool {
        self.read()
            .iter()
            .find(|device| &device.id == target.device())
            .is_some_and(|device| device.endpoint(target.endpoint()).is_some())
    }

    /// Runs one command for a caller with `rights` (`access.rs`). Checks, in
    /// order: the target exists and supports the command (`unsupported`),
    /// the caller may send it (`rejected` / `not_allowed`), sensitive
    /// commands carry `confirmed: true` (`rejected` /
    /// `confirmation_required`), the device is online (`offline`); then the
    /// driver gets `command_timeout` (`slow_command_timeout` for a slow
    /// command) to accept it (`timeout`).
    pub(crate) async fn execute(
        &self,
        request: &CommandRequest,
        rights: CommandRights,
    ) -> Result<(), CommandError> {
        let target = &request.target;
        let (endpoint_type, online) = {
            let devices = self.read();
            let device = devices
                .iter()
                .find(|device| &device.id == target.device())
                .ok_or(CommandError::Unsupported)?;
            let endpoint = device
                .endpoint(target.endpoint())
                .ok_or(CommandError::Unsupported)?;
            if !endpoint.capabilities.supports(&request.command) {
                return Err(CommandError::Unsupported);
            }
            (endpoint.endpoint_type, device.online)
        };
        if !rights.allow(&request.command, endpoint_type) {
            return Err(CommandError::Rejected {
                reason: RejectReason::NotAllowed,
            });
        }
        if request.command.is_sensitive(endpoint_type) && !request.confirmed {
            return Err(CommandError::Rejected {
                reason: RejectReason::ConfirmationRequired,
            });
        }
        if !online {
            return Err(CommandError::Offline);
        }
        let driver = self
            .drivers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(target.device())
            .cloned()
            .ok_or(CommandError::Unsupported)?;
        let capability = request.command.capability();
        let limit = if request.command.is_slow() {
            self.slow_command_timeout
        } else {
            self.command_timeout
        };
        match timeout(
            limit,
            driver.execute(target.endpoint(), request.command.clone()),
        )
        .await
        {
            Ok(Ok(())) => {
                tracing::debug!(endpoint = %target, %capability, "command accepted");
                Ok(())
            }
            Ok(Err(error)) => {
                // Details (hosts, protocol errors) stay in the Hub's log;
                // the client only gets the stable code.
                tracing::warn!(endpoint = %target, %capability, %error, "command failed");
                Err(CommandError::from(&error))
            }
            Err(_) => {
                tracing::warn!(endpoint = %target, %capability, "command timed out");
                Err(CommandError::Timeout)
            }
        }
    }

    /// Stores an update in the cache. Returns whether it should be
    /// published to clients.
    fn record(&self, update: &BusEvent) -> bool {
        let mut devices = self.write();
        let device_id = match update {
            BusEvent::State(change) => change.target.device(),
            BusEvent::Event(event) => event.target.device(),
            BusEvent::Availability(change) => &change.device_id,
        };
        let Some(device) = devices.iter_mut().find(|device| &device.id == device_id) else {
            tracing::warn!(device = %device_id, "dropped update for an unknown device");
            return false;
        };
        let now = Timestamp::now();
        match update {
            BusEvent::State(change) => {
                let applied =
                    device
                        .endpoint_mut(change.target.endpoint())
                        .is_some_and(|endpoint| {
                            endpoint.capabilities.apply_state(change.state.clone())
                        });
                if !applied {
                    tracing::warn!(
                        endpoint = %change.target,
                        capability = %change.state.kind(),
                        "dropped state for a capability the endpoint does not have"
                    );
                    return false;
                }
                device.last_seen = Some(now);
                true
            }
            BusEvent::Event(event) => {
                let capability = event.event.capability();
                let known = device
                    .endpoint(event.target.endpoint())
                    .is_some_and(|endpoint| endpoint.capabilities.has(capability));
                if !known {
                    tracing::warn!(
                        endpoint = %event.target,
                        event = %event.event,
                        "dropped event for a capability the endpoint does not have"
                    );
                    return false;
                }
                device.last_seen = Some(now);
                true
            }
            BusEvent::Availability(change) => {
                if change.online {
                    device.last_seen = Some(now);
                }
                let changed = device.online != change.online;
                device.online = change.online;
                if changed {
                    tracing::info!(device = %device.id, online = change.online, "availability changed");
                }
                changed
            }
        }
    }
}

/// What a WebSocket session listens to: the bus, plus "the set of devices
/// changed".
pub(crate) struct Updates {
    bus: Subscription,
    devices: watch::Receiver<u64>,
}

impl Updates {
    /// Like [`Subscription::recv`], and also [`BusRecv::Resync`] when
    /// devices were added, so the session sends a fresh snapshot exactly as
    /// it does after falling behind. Cancel safe.
    pub(crate) async fn recv(&mut self) -> Option<BusRecv> {
        tokio::select! {
            // First, so the snapshot with a new device comes before its
            // first update.
            biased;
            Ok(()) = self.devices.changed() => Some(BusRecv::Resync),
            update = self.bus.recv() => update,
        }
    }
}

/// Why devices were not added. Hub-side only: the messages may name driver
/// keys and must never reach a client.
#[derive(Debug)]
pub(crate) enum AddError {
    /// A driver could not be built.
    Build(BuildError),
    /// No free id could be found for a device whose id was taken.
    NoFreeId,
    /// The store failed.
    Store(anyhow::Error),
}

/// `wanted` with the first free numeric suffix (`desk_lamp_2`, …), shortened
/// if needed to stay a valid id.
fn free_id(wanted: &DeviceId, taken: impl Fn(&DeviceId) -> bool) -> Option<DeviceId> {
    (2..1000).find_map(|n| {
        let suffix = format!("_{n}");
        let room = vesta_core::id::MAX_ID_LEN.saturating_sub(suffix.len());
        // Ids are ASCII, so any byte index is a character boundary.
        let base = wanted.as_str().get(..room).unwrap_or(wanted.as_str());
        let candidate = DeviceId::new(format!("{}{suffix}", base.trim_end_matches('_'))).ok()?;
        (!taken(&candidate)).then_some(candidate)
    })
}

/// Durable storage for the devices of the home (`config.json`).
pub trait ConfigStore: Send + Sync + 'static {
    /// Adds `devices` to the saved config so they survive a restart,
    /// leaving everything else in it as it is. Called on a blocking thread,
    /// one save at a time. On error nothing may have changed. The entries
    /// hold device secrets: never log them.
    fn add_devices(&self, devices: &[DeviceConfig]) -> anyhow::Result<()>;

    /// Whether what is added survives a restart. Apps that bring in real
    /// devices are only offered when it does: otherwise the household would
    /// be told "done" and find the devices gone the next day.
    fn is_durable(&self) -> bool {
        true
    }
}

/// Keeps added devices in memory only: a restart brings back the home the
/// Hub started with (`vesta-hubd --dev`, tests).
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryConfigStore;

impl ConfigStore for MemoryConfigStore {
    fn add_devices(&self, _devices: &[DeviceConfig]) -> anyhow::Result<()> {
        Ok(())
    }

    fn is_durable(&self) -> bool {
        false
    }
}

/// Appends to the `devices` list of a `config.json` and rewrites the file
/// atomically (a temporary file in the same directory, flushed, renamed):
/// a crash leaves the old or the new file, never half of one. Everything
/// else in the file is kept, including settings this build does not know;
/// a file laid out the usual way (one device per line or more) keeps its
/// text byte for byte, with the new entries after the last device.
/// On unix the file becomes readable by its owner only, since it holds
/// device keys: the temporary file is created that way (and created new,
/// never opened through something left in its place), so the keys are at
/// no point readable by others.
#[derive(Debug, Clone)]
pub struct JsonConfigStore {
    path: PathBuf,
}

impl JsonConfigStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl ConfigStore for JsonConfigStore {
    fn add_devices(&self, devices: &[DeviceConfig]) -> anyhow::Result<()> {
        let shown = self.path.display();
        let text =
            fs::read_to_string(&self.path).with_context(|| format!("could not read {shown}"))?;
        let mut document: serde_json::Value =
            serde_json::from_str(&text).with_context(|| format!("{shown} is not valid JSON"))?;
        let list = document
            .as_object_mut()
            .with_context(|| format!("{shown} is not a JSON object"))?
            .entry("devices")
            .or_insert_with(|| serde_json::Value::Array(Vec::new()))
            .as_array_mut()
            .with_context(|| format!("`devices` in {shown} is not a list"))?;
        for device in devices {
            let id = device.id.as_str();
            if list
                .iter()
                .any(|known| known.get("id").and_then(serde_json::Value::as_str) == Some(id))
            {
                bail!("device `{id}` is already in {shown}");
            }
            list.push(serde_json::to_value(device).context("could not encode a device")?);
        }
        let entries = devices
            .iter()
            .map(serde_json::to_string_pretty)
            .collect::<Result<Vec<_>, _>>()
            .context("could not encode a device")?;
        // Only trusted when it reads back as exactly the intended document.
        let spliced = splice_devices(&text, &entries).filter(|spliced| {
            serde_json::from_str::<serde_json::Value>(spliced).is_ok_and(|read| read == document)
        });
        let json = match spliced {
            Some(spliced) => spliced.into_bytes(),
            None => {
                let mut json =
                    serde_json::to_vec_pretty(&document).context("could not encode config")?;
                json.push(b'\n');
                json
            }
        };
        write_private(&self.path, &json).with_context(|| format!("could not write {shown}"))
    }
}

/// `text` (a JSON object) with `entries` (JSON, already encoded) appended to
/// its `devices` list, every other byte left as it is. `None` when the list
/// is missing, empty or on a single line: the caller then writes the whole
/// document again.
fn splice_devices(text: &str, entries: &[String]) -> Option<String> {
    let (open, close) = root_list(text, "devices")?;
    let inside = text.get(open + 1..close)?;
    let elements = inside.trim_end();
    // New entries are indented like the first one.
    let lead = &inside[..inside.len() - inside.trim_start().len()];
    let (_, indent) = lead.rsplit_once('\n')?;
    if elements.trim_start().is_empty() {
        return None;
    }
    let end = open + 1 + elements.len();
    let mut spliced =
        String::with_capacity(text.len() + entries.iter().map(String::len).sum::<usize>());
    spliced.push_str(text.get(..end)?);
    for entry in entries {
        spliced.push(',');
        for line in entry.lines() {
            spliced.push('\n');
            spliced.push_str(indent);
            spliced.push_str(line);
        }
    }
    spliced.push_str(text.get(end..)?);
    Some(spliced)
}

/// Where the list under `key` of the root object opens and closes (byte
/// indexes of `[` and its `]`).
fn root_list(text: &str, key: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut depth = 0_usize;
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'"' => {
                let end = string_end(bytes, at)?;
                if depth == 1 && text.get(at + 1..end) == Some(key) {
                    // A key (a value is never followed by a colon).
                    let colon = skip_space(bytes, end + 1);
                    if bytes.get(colon) == Some(&b':') {
                        let open = skip_space(bytes, colon + 1);
                        return (bytes.get(open) == Some(&b'['))
                            .then(|| list_end(bytes, open))
                            .flatten()
                            .map(|close| (open, close));
                    }
                }
                at = end;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.checked_sub(1)?,
            _ => {}
        }
        at += 1;
    }
    None
}

fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    at
}

/// The closing quote of the string that opens at `open`.
fn string_end(bytes: &[u8], open: usize) -> Option<usize> {
    let mut at = open + 1;
    loop {
        match bytes.get(at)? {
            b'\\' => at += 2,
            b'"' => return Some(at),
            _ => at += 1,
        }
    }
}

/// The `]` that closes the list opening at `open`.
fn list_end(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0_usize;
    let mut at = open;
    loop {
        match bytes.get(at)? {
            b'"' => at = string_end(bytes, at)?,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
        at += 1;
    }
}

/// Combines the driver's description with the device's config: id, name,
/// room and presentation overrides. Devices start offline until their
/// driver reports otherwise.
fn assemble(config: &DeviceConfig, descriptor: DeviceDescriptor) -> vesta_core::Device {
    let mut endpoints: Vec<Endpoint> = Vec::with_capacity(descriptor.endpoints.len());
    for endpoint in descriptor.endpoints {
        if endpoints.iter().any(|known| known.id == endpoint.id) {
            tracing::warn!(device = %config.id, endpoint = %endpoint.id, "duplicate endpoint ignored");
            continue;
        }
        endpoints.push(endpoint);
    }
    // A single-function device *is* its endpoint: show the name the user
    // gave the device ("Living room light"), not the driver's default.
    if let [only] = endpoints.as_mut_slice() {
        only.name.clone_from(&config.name);
    }
    for (id, presentation) in &config.endpoints {
        match endpoints.iter_mut().find(|endpoint| &endpoint.id == id) {
            Some(endpoint) => presentation.apply_to(endpoint),
            None => tracing::warn!(
                device = %config.id,
                endpoint = %id,
                "override for an endpoint the device does not have"
            ),
        }
    }
    vesta_core::Device {
        id: config.id.clone(),
        name: config.name.clone(),
        room: config.room.clone(),
        online: false,
        last_seen: None,
        endpoints,
    }
}

/// Keeps one device loop running, restarting it with exponential backoff
/// and reporting the device offline while it is down.
async fn supervise(id: DeviceId, driver: Arc<dyn DeviceDriver>, tx: mpsc::Sender<BusEvent>) {
    let mut backoff = RESTART_MIN;
    loop {
        let started = Instant::now();
        let result = driver.run(EventSink::new(id.clone(), tx.clone())).await;
        if tx.is_closed() {
            return;
        }
        match result {
            Err(DriverError::SinkClosed) => return,
            Ok(()) => tracing::warn!(device = %id, "device loop ended; restarting"),
            Err(error) => tracing::warn!(device = %id, %error, "device loop failed; restarting"),
        }
        let offline = BusEvent::Availability(AvailabilityChange {
            device_id: id.clone(),
            online: false,
        });
        if tx.send(offline).await.is_err() {
            return;
        }
        if started.elapsed() >= HEALTHY_RUN {
            backoff = RESTART_MIN;
        }
        sleep(backoff).await;
        backoff = (backoff * 2).min(RESTART_MAX);
    }
}

async fn record_updates(runtime: Arc<Runtime>, mut rx: mpsc::Receiver<BusEvent>) {
    while let Some(update) = rx.recv().await {
        if runtime.record(&update) {
            runtime.bus.publish(update);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vesta_core::{
        Capabilities, EndpointId, EndpointType, MeterRole, PowerMeterCapability, PowerMeterFeatures,
    };

    use super::*;

    fn endpoint(id: &str, endpoint_type: EndpointType) -> Endpoint {
        Endpoint {
            id: EndpointId::new(id).unwrap(),
            name: id.to_owned(),
            endpoint_type,
            room: None,
            capabilities: Capabilities::default(),
        }
    }

    fn config(value: serde_json::Value) -> DeviceConfig {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn assemble_applies_presentation_overrides() {
        let mut meter = endpoint("meter", EndpointType::Meter);
        meter.capabilities.power_meter = Some(PowerMeterCapability {
            features: PowerMeterFeatures {
                role: MeterRole::Load,
                bidirectional: false,
            },
            state: None,
        });
        let descriptor = DeviceDescriptor {
            endpoints: vec![
                endpoint("relay", EndpointType::Switch),
                meter,
                endpoint("relay", EndpointType::Light),
            ],
        };
        let device = assemble(
            &config(json!({
                "id": "garden_box",
                "name": "Garden box",
                "room": "garden",
                "driver": "anything",
                "config": { "host": "192.0.2.1" },
                "endpoints": {
                    "relay": { "type": "light", "name": "Garden lights", "room": "patio" },
                    "meter": { "role": "solar" },
                    "missing": { "name": "Ignored" }
                }
            })),
            descriptor,
        );
        assert_eq!(device.id, "garden_box");
        assert_eq!(device.room.as_ref().map(|r| r.as_str()), Some("garden"));
        assert!(!device.online);
        assert_eq!(device.endpoints.len(), 2, "duplicate endpoint dropped");

        let relay = &device.endpoints[0];
        assert_eq!(relay.endpoint_type, EndpointType::Light);
        assert_eq!(relay.name, "Garden lights");
        assert_eq!(relay.room.as_ref().map(|r| r.as_str()), Some("patio"));

        let meter = &device.endpoints[1];
        assert_eq!(meter.name, "meter", "multi-endpoint names stay");
        assert_eq!(
            meter
                .capabilities
                .power_meter
                .as_ref()
                .unwrap()
                .features
                .role,
            MeterRole::Solar
        );
    }

    fn sim(id: &str, model: &str) -> DeviceConfig {
        config(json!({ "id": id, "name": id, "driver": "sim", "config": { "model": model } }))
    }

    /// A simulated light that differs from every other by its `seed`.
    fn seeded(id: &str, seed: u64) -> DeviceConfig {
        config(json!({
            "id": id, "name": id, "driver": "sim",
            "config": { "model": "light", "seed": seed }
        }))
    }

    fn ids(runtime: &Runtime) -> Vec<String> {
        runtime
            .snapshot()
            .devices
            .iter()
            .map(|device| device.id.to_string())
            .collect()
    }

    /// Remembers the ids it was asked to save.
    #[derive(Default)]
    struct Recording(Mutex<Vec<String>>);

    impl ConfigStore for Arc<Recording> {
        fn add_devices(&self, devices: &[DeviceConfig]) -> anyhow::Result<()> {
            let mut saved = self.0.lock().unwrap();
            saved.extend(devices.iter().map(|device| device.id.to_string()));
            Ok(())
        }
    }

    #[tokio::test]
    async fn devices_are_added_all_or_nothing() {
        let home: HubConfig = serde_json::from_value(json!({
            "schema_version": 1,
            "home_name": "Test Home",
            "devices": [
                { "id": "desk_lamp", "name": "Desk lamp", "driver": "sim",
                  "config": { "model": "light" } },
                // Cannot be built, but its id is taken all the same.
                { "id": "old_plug", "name": "Old plug", "driver": "gone" }
            ]
        }))
        .unwrap();
        let mut tasks = JoinSet::new();
        let runtime = Runtime::start(
            &home,
            &Registry::builtin(),
            &HubOptions::default(),
            &mut tasks,
        );
        assert!(!runtime.saves_durably(), "in memory until a store is set");
        let saved = Arc::new(Recording::default());
        runtime.set_store(Arc::new(Arc::clone(&saved)));
        assert!(runtime.saves_durably());
        let mut updates = runtime.subscribe();
        assert_eq!(ids(&runtime), ["desk_lamp"]);

        // One entry that cannot be built: nothing is added, saved or
        // announced.
        for bad in [
            sim("toaster", "toaster"),
            config(json!({ "id": "x", "name": "X", "driver": "nope" })),
        ] {
            let error = runtime
                .add_devices(vec![sim("hall_plug", "smart_plug"), bad])
                .await
                .unwrap_err();
            assert!(matches!(error, AddError::Build(_)), "{error:?}");
        }
        assert_eq!(ids(&runtime), ["desk_lamp"]);
        assert_eq!(runtime.device_configs().len(), 2);
        assert!(saved.0.lock().unwrap().is_empty());
        assert!(!updates.devices.has_changed().unwrap());

        // Taken ids get a free one; an entry identical to a device that is
        // already here (or earlier in the list) is the same device and is
        // left out; the store sees the final ids.
        let added = runtime
            .add_devices(vec![
                seeded("desk_lamp", 1),
                seeded("desk_lamp", 2),
                sim("another_name", "light"),
                seeded("yet_another", 1),
                sim("old_plug", "smart_plug"),
                sim("study_blind", "blind"),
            ])
            .await
            .unwrap();
        assert_eq!(added, 4);
        let expected = [
            "desk_lamp",
            "desk_lamp_2",
            "desk_lamp_3",
            "old_plug_2",
            "study_blind",
        ];
        assert_eq!(ids(&runtime), expected);
        assert_eq!(*saved.0.lock().unwrap(), expected[1..]);
        assert_eq!(runtime.device_configs().len(), 6);

        // Nothing new: nothing is saved, built or announced.
        let quiet = runtime.subscribe();
        let again = runtime
            .add_devices(vec![
                seeded("desk_lamp", 2),
                sim("study_blind_copy", "blind"),
            ])
            .await
            .unwrap();
        assert_eq!(again, 0);
        assert_eq!(ids(&runtime), expected);
        assert_eq!(saved.0.lock().unwrap().len(), 4);
        assert!(!quiet.devices.has_changed().unwrap());

        // Sessions resync before anything else, then see the new devices
        // come online: their loops run and their commands are routed.
        assert!(matches!(updates.recv().await, Some(BusRecv::Resync)));
        let new_lamp = DeviceId::new("desk_lamp_3").unwrap();
        loop {
            match updates.recv().await {
                Some(BusRecv::Event(BusEvent::Availability(change)))
                    if change.device_id == new_lamp && change.online =>
                {
                    break;
                }
                Some(_) => {}
                None => panic!("the bus closed"),
            }
        }
        let request: CommandRequest = serde_json::from_value(json!({
            "request_id": "c-1",
            "target": "desk_lamp_3/main",
            "command": { "capability": "on_off", "action": "on" }
        }))
        .unwrap();
        runtime.execute(&request, CommandRights::All).await.unwrap();

        runtime.stop().await;
        tasks.shutdown().await;
    }

    #[test]
    fn splicing_keeps_the_rest_of_the_text() {
        let entries = [
            "{\n  \"id\": \"b\"\n}".to_owned(),
            "{\n  \"id\": \"c\"\n}".to_owned(),
        ];
        let text = "{\n\t\"note\": \"devices: [not \\\"this\\\" ]\",\n\t\"nested\": { \"devices\": [1] },\n\t\"devices\": [\n\t\t{ \"id\": \"a\", \"name\": \"]\" }\n\t],\n\t\"after\": [ ]\n}\n";
        let spliced = splice_devices(text, &entries).unwrap();
        assert_eq!(
            spliced,
            "{\n\t\"note\": \"devices: [not \\\"this\\\" ]\",\n\t\"nested\": { \"devices\": [1] },\n\t\"devices\": [\n\t\t{ \"id\": \"a\", \"name\": \"]\" },\n\t\t{\n\t\t  \"id\": \"b\"\n\t\t},\n\t\t{\n\t\t  \"id\": \"c\"\n\t\t}\n\t],\n\t\"after\": [ ]\n}\n"
        );
        let read: serde_json::Value = serde_json::from_str(&spliced).unwrap();
        assert_eq!(read["devices"].as_array().unwrap().len(), 3);
        assert_eq!(read["nested"]["devices"], json!([1]));

        // Layouts it does not take on: the caller rewrites the document.
        for text in [
            r#"{ "devices": [ { "id": "a" } ] }"#,
            "{ \"devices\": [\n] }",
            "{ \"devices\": {\n} }",
            "{ \"other\": [\n1\n] }",
            "{ \"nested\": { \"devices\": [\n1\n] } }",
            "{ \"devices\": [\n1\n",
            "",
        ] {
            assert_eq!(splice_devices(text, &entries), None, "{text}");
        }
    }

    #[test]
    fn the_config_file_store_appends_devices() {
        let dir =
            std::env::temp_dir().join(format!("vesta-hub-config-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let store = JsonConfigStore::new(&path);
        assert_eq!(store.path(), path);

        // No list yet, a list on one line: the document is written again.
        for (start, expected) in [
            (
                r#"{ "schema_version": 1, "home_name": "Test Home" }"#,
                vec!["a"],
            ),
            (
                r#"{ "schema_version": 1, "home_name": "Test Home", "devices": [{ "id": "z", "name": "Z", "driver": "sim" }] }"#,
                vec!["z", "a"],
            ),
        ] {
            fs::write(&path, start).unwrap();
            store.add_devices(&[sim("a", "light")]).unwrap();
            let saved = HubConfig::from_json(&fs::read_to_string(&path).unwrap()).unwrap();
            let ids: Vec<&str> = saved
                .devices
                .iter()
                .map(|device| device.id.as_str())
                .collect();
            assert_eq!(ids, expected);
            assert_eq!(saved.devices.last().unwrap(), &sim("a", "light"));
        }

        // An id that is already in the file, or a file that is not a
        // config: an error, and the file stays as it was.
        let before = fs::read_to_string(&path).unwrap();
        let error = store
            .add_devices(&[sim("b", "light"), sim("a", "light")])
            .unwrap_err();
        assert!(error.to_string().contains("already"), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        for broken in ["[]", "{ \"devices\": 3 }", "not json"] {
            fs::write(&path, broken).unwrap();
            assert!(store.add_devices(&[sim("a", "light")]).is_err(), "{broken}");
            assert_eq!(fs::read_to_string(&path).unwrap(), broken);
        }

        // The file holds device keys: whatever it allowed before, and
        // whatever was left where the temporary file goes, the new file is
        // private and nothing else is written to.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            let temp = dir.join(format!(".config.json.tmp-{}", std::process::id()));
            let other = dir.join("other.json");

            fs::write(
                &path,
                r#"{ "schema_version": 1, "home_name": "Test Home" }"#,
            )
            .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            fs::write(&other, "untouched").unwrap();
            std::os::unix::fs::symlink(&other, &temp).unwrap();
            store.add_devices(&[sim("a", "light")]).unwrap();
            assert_eq!(mode(&path), 0o600);
            assert_eq!(fs::read_to_string(&other).unwrap(), "untouched");
            assert!(
                fs::symlink_metadata(&temp).is_err(),
                "no temporary file left"
            );

            // A leftover that anyone may read is not reused either.
            fs::write(&temp, "left over").unwrap();
            fs::set_permissions(&temp, fs::Permissions::from_mode(0o666)).unwrap();
            store.add_devices(&[sim("b", "blind")]).unwrap();
            assert_eq!(mode(&path), 0o600);
            assert!(fs::symlink_metadata(&temp).is_err());
            let saved = HubConfig::from_json(&fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(saved.devices.len(), 2);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn free_ids_are_valid_and_free() {
        let lamp = DeviceId::new("lamp").unwrap();
        let taken = ["lamp", "lamp_2", "lamp_3"];
        let free = free_id(&lamp, |id| taken.contains(&id.as_str())).unwrap();
        assert_eq!(free, "lamp_4");

        let long = DeviceId::new("a".repeat(vesta_core::id::MAX_ID_LEN)).unwrap();
        let free = free_id(&long, |id| id == &long).unwrap();
        assert_eq!(free.as_str().len(), vesta_core::id::MAX_ID_LEN);
        assert!(free.as_str().ends_with("a_2"));

        assert!(free_id(&lamp, |_| true).is_none());
    }

    #[test]
    fn single_endpoint_devices_take_the_device_name() {
        let descriptor = DeviceDescriptor {
            endpoints: vec![endpoint("main", EndpointType::Light)],
        };
        let device = assemble(
            &config(json!({ "id": "desk_lamp", "name": "Desk lamp", "driver": "x" })),
            descriptor.clone(),
        );
        assert_eq!(device.endpoints[0].name, "Desk lamp");

        let renamed = assemble(
            &config(json!({
                "id": "desk_lamp", "name": "Desk lamp", "driver": "x",
                "endpoints": { "main": { "name": "Reading light" } }
            })),
            descriptor,
        );
        assert_eq!(renamed.endpoints[0].name, "Reading light");
    }
}
