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
//!
//! The household can also rename a device, move it to another room or
//! show a plain on/off part as another kind ([`Runtime::update_device`]),
//! and remove it from the home ([`Runtime::remove_device`]). The same
//! rule holds: saved first, then live, and a failed save changes nothing.
//! Removing stops the device's loop; nothing is ever sent to the device.
//! The home's own name and whether it is set up (the first run) are kept
//! here too ([`Runtime::update_home`]), because they live in the same
//! `config.json`. One change of any kind at a time.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use anyhow::{Context, bail};
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{Instant, sleep, timeout};
use vesta_core::config::room_name;
use vesta_core::{
    AvailabilityChange, BusEvent, BusRecv, CommandError, CommandRequest, Confirmation,
    DeviceConfig, DeviceDescriptor, DeviceDriver, DeviceId, DeviceUpdate, DriverContext,
    DriverError, Endpoint, EndpointOverride, EventBus, EventSink, HomeInfo, HubConfig,
    MAX_DEVICE_NAME_CHARS, MAX_ROOM_NAME_CHARS, PhoneLink, RejectReason, Room, RoomChoice,
    RoomConfig, RoomId, SettingChange, SettingRefusal, SetupState, Snapshot, Subscription, Target,
    Timestamp, typed_home_name, typed_name,
};
use vesta_drivers::{BuildError, Registry};

use crate::HubOptions;
use crate::access::CommandRights;
use crate::dashboard::write_private;
use crate::json_text::{self, Place, Splice, root_list};

/// Updates buffered between drivers and the cache. Bounded so a runaway
/// driver applies backpressure instead of growing memory; never lossy.
const UPDATE_BUFFER: usize = 1024;
const RESTART_MIN: Duration = Duration::from_secs(1);
const RESTART_MAX: Duration = Duration::from_secs(60);
/// A device loop that ran at least this long resets the restart backoff.
const HEALTHY_RUN: Duration = Duration::from_secs(60);
/// Checking a device's new settings (a key, with the vendor's service).
const SETTINGS_CHECK_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) struct Runtime {
    /// In config order; devices added later come last. Never held across an
    /// `.await`.
    devices: RwLock<Vec<vesta_core::Device>>,
    /// Devices whose driver says when they were last heard
    /// (`EventSink::availability_heard`): their `last_seen` is only ever
    /// what the driver says, never the time a state arrived. Never held
    /// across an `.await`.
    dated: Mutex<HashSet<DeviceId>>,
    /// Grows when devices are added. Never held across an `.await`.
    drivers: RwLock<HashMap<DeviceId, Arc<dyn DeviceDriver>>>,
    /// Every configured device, including those whose driver could not be
    /// built (their ids are taken too). Hub-side only: these hold device
    /// secrets and never reach a client or a log. Never held across an
    /// `.await`.
    configs: RwLock<Vec<DeviceConfig>>,
    /// Names the household gave its rooms (`config.json`'s `rooms`). Never
    /// held across an `.await`.
    rooms: RwLock<BTreeMap<RoomId, RoomConfig>>,
    /// The home's name and whether it is set up (`config.json`'s
    /// `home_name` and `setup`). Never held across an `.await`.
    home: RwLock<HomeSettings>,
    /// The link to the home's phones, told the home's name as it changes
    /// ([`PhoneLink::set_home_name`]): what a phone that joins hears.
    phone_link: Option<Arc<dyn PhoneLink>>,
    /// Builds the drivers of devices added later.
    registry: Registry,
    /// Where added, changed and removed devices are saved.
    store: RwLock<Arc<dyn ConfigStore>>,
    /// Where each device keeps its own durable state, for the devices
    /// added after start too.
    driver_state: crate::StateStorage,
    /// One change at a time (adding, changing, removing): checking,
    /// saving and going live are one step.
    changing: tokio::sync::Mutex<()>,
    /// The loops of devices added after start.
    added: Mutex<JoinSet<()>>,
    /// Every device loop, by device, wherever it was spawned: removing a
    /// device stops its loop.
    loops: Mutex<HashMap<DeviceId, AbortHandle>>,
    /// Feeds `record_updates`.
    updates: mpsc::Sender<BusEvent>,
    /// Bumped when the set of devices changes: every session resyncs.
    changed: watch::Sender<u64>,
    bus: EventBus,
    command_timeout: Duration,
    slow_command_timeout: Duration,
    /// "Open doors only at home" (`away.rs`): sensitive commands from away
    /// are refused.
    doors_only_at_home: AtomicBool,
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
            devices.push(assemble_from(device_config, driver.as_ref()));
            drivers.insert(device_config.id.clone(), driver);
        }
        tracing::info!(devices = devices.len(), "device runtime starting");

        let (tx, rx) = mpsc::channel(UPDATE_BUFFER);
        let mut loops = HashMap::new();
        for (id, driver) in &drivers {
            let handle = tasks.spawn(supervise(id.clone(), Arc::clone(driver), tx.clone()));
            loops.insert(id.clone(), handle);
        }
        let (changed, _) = watch::channel(0);
        let runtime = Arc::new(Self {
            devices: RwLock::new(devices),
            dated: Mutex::new(HashSet::new()),
            drivers: RwLock::new(drivers),
            configs: RwLock::new(config.devices.clone()),
            rooms: RwLock::new(config.rooms.clone()),
            home: RwLock::new(HomeSettings {
                name: config.home_name.trim().to_owned(),
                setup: config.setup,
            }),
            phone_link: options.phone_link.clone(),
            registry: registry.clone(),
            store: RwLock::new(Arc::new(MemoryConfigStore)),
            driver_state: options.driver_state.clone(),
            changing: tokio::sync::Mutex::new(()),
            added: Mutex::new(JoinSet::new()),
            loops: Mutex::new(loops),
            updates: tx,
            changed,
            bus: EventBus::new(options.bus_capacity),
            command_timeout: options.command_timeout,
            slow_command_timeout: options.slow_command_timeout,
            doors_only_at_home: AtomicBool::new(false),
        });
        tasks.spawn(record_updates(Arc::clone(&runtime), rx));
        // The link may have been started with another name (a new home is
        // named later, on the panel).
        runtime.tell_link(&runtime.home.read().unwrap_or_else(PoisonError::into_inner));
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

    /// The link to the home's phones, if it has one: who is still an admin,
    /// for a sign-in that only one phone may hold.
    pub(crate) fn phone_link(&self) -> Option<&Arc<dyn PhoneLink>> {
        self.phone_link.as_ref()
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
    #[cfg(test)]
    pub(crate) async fn add_devices(&self, new: Vec<DeviceConfig>) -> Result<usize, AddError> {
        self.add_devices_named(new).await.map(|added| added.len())
    }

    /// [`Runtime::add_devices`], answering which devices were added: the id
    /// each was handed with, and the one it has in the home (another when
    /// that one was taken).
    pub(crate) async fn add_devices_named(
        &self,
        mut new: Vec<DeviceConfig>,
    ) -> Result<Vec<(DeviceId, DeviceId)>, AddError> {
        let _changing = self.changing.lock().await;
        let asked: Vec<DeviceId>;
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
            asked = new.iter().map(|device| device.id.clone()).collect();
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
            return Ok(Vec::new());
        }
        let named: Vec<(DeviceId, DeviceId)> = asked
            .into_iter()
            .zip(new.iter().map(|device| device.id.clone()))
            .collect();
        let mut built = Vec::with_capacity(new.len());
        for config in &new {
            // Like a device configured from the start: its own durable state.
            let context = DriverContext::new(self.driver_state.open(&config.id));
            let driver = self
                .registry
                .build(config, &context)
                .map_err(AddError::Build)?;
            built.push((assemble_from(config, driver.as_ref()), driver));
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
        let mut handles = self.loops.lock().unwrap_or_else(PoisonError::into_inner);
        for (device, driver) in built {
            let handle = loops.spawn(supervise(device.id.clone(), driver, self.updates.clone()));
            handles.insert(device.id, handle);
        }
        tracing::info!(devices = added, "devices added");
        Ok(named)
    }

    /// Changes what the household sees of one device: its name, its room,
    /// the names of its parts and, for plain on/off parts, the kind they
    /// are shown as. Checked, saved, then live (the cache changes in place,
    /// keeping the device's state, and every session resyncs). A device
    /// with one part *is* that part: its name and room are the part's too.
    /// Choosing a room moves the device and all its parts there. Returns
    /// the device as clients now see it; nothing is saved when nothing
    /// changes.
    ///
    /// Not cancel safe between saving and going live: callers run it in a
    /// task of its own.
    pub(crate) async fn update_device(
        &self,
        id: &DeviceId,
        update: DeviceUpdate,
    ) -> Result<vesta_core::Device, ChangeError> {
        let _changing = self.changing.lock().await;
        let config = self
            .configs
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|config| &config.id == id)
            .cloned()
            .ok_or(ChangeError::UnknownDevice)?;
        let current = self
            .read()
            .iter()
            .find(|device| &device.id == id)
            .cloned()
            .ok_or(ChangeError::UnknownDevice)?;
        let driver = self
            .drivers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
            .ok_or(ChangeError::UnknownDevice)?;
        // What the driver itself says, before any of the household's names.
        let reported = driver.describe();
        let single = match current.endpoints.as_slice() {
            [only] => Some(only.id.clone()),
            _ => None,
        };

        let mut next = config.clone();
        let mut new_rooms = BTreeMap::new();
        if let Some(name) = update.name {
            next.name = typed_name(&name, MAX_DEVICE_NAME_CHARS).ok_or(ChangeError::InvalidName)?;
            // Otherwise an older name on the one part would still show.
            if let Some(only) = &single
                && let Some(presentation) = next.endpoints.get_mut(only)
            {
                presentation.name = None;
            }
        }
        if let Some(choice) = update.room {
            next.room = self.choose_room(choice, &mut new_rooms)?;
            for presentation in next.endpoints.values_mut() {
                presentation.room = None;
            }
        }
        for (endpoint_id, change) in update.endpoints.unwrap_or_default() {
            let live = current
                .endpoint(&endpoint_id)
                .ok_or(ChangeError::UnknownEndpoint)?;
            let presentation = next.endpoints.entry(endpoint_id.clone()).or_default();
            if let Some(name) = change.name {
                presentation.name =
                    Some(typed_name(&name, MAX_DEVICE_NAME_CHARS).ok_or(ChangeError::InvalidName)?);
            }
            if let Some(kind) = change.endpoint_type {
                let default = reported
                    .endpoints
                    .iter()
                    .find(|endpoint| endpoint.id == endpoint_id)
                    .map(|endpoint| endpoint.endpoint_type);
                // Only between plain on/off kinds, as shown and as the
                // driver reports it: never into or out of a door, gate or
                // lock (an installer's choice), never for a fan or a cover.
                let allowed = kind == live.endpoint_type
                    || (kind.is_plain_on_off()
                        && live.endpoint_type.is_plain_on_off()
                        && default.is_some_and(|default| default.is_plain_on_off()));
                if !allowed {
                    return Err(ChangeError::KindNotAllowed);
                }
                presentation.endpoint_type = (Some(kind) != default).then_some(kind);
            }
        }
        next.endpoints
            .retain(|_, presentation| *presentation != EndpointOverride::default());
        if next == config && new_rooms.is_empty() {
            return Ok(current);
        }

        let store = Arc::clone(&*self.store.read().unwrap_or_else(PoisonError::into_inner));
        let (to_store, rooms_to_store) = (next.clone(), new_rooms.clone());
        tokio::task::spawn_blocking(move || store.update_device(&to_store, &rooms_to_store))
            .await
            .context("config store task failed")
            .and_then(|stored| stored)
            .map_err(ChangeError::Store)?;

        // Saved: from here on nothing can fail and nothing awaits.
        let presented = assemble_from(&next, driver.as_ref());
        let device = {
            let mut devices = self.write();
            let Some(device) = devices.iter_mut().find(|device| &device.id == id) else {
                // Only `changing` removes devices, and it is held.
                return Err(ChangeError::UnknownDevice);
            };
            device.name.clone_from(&presented.name);
            device.room.clone_from(&presented.room);
            for endpoint in &mut device.endpoints {
                if let Some(shown) = presented.endpoint(&endpoint.id) {
                    endpoint.name.clone_from(&shown.name);
                    endpoint.endpoint_type = shown.endpoint_type;
                    endpoint.room.clone_from(&shown.room);
                }
            }
            device.clone()
        };
        if let Some(config) = self
            .configs
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .iter_mut()
            .find(|config| &config.id == id)
        {
            *config = next;
        }
        self.rooms
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(new_rooms);
        self.changed
            .send_modify(|generation| *generation = generation.wrapping_add(1));
        tracing::info!(device = %id, "device changed");
        Ok(device)
    }

    /// The room `choice` names. A new room whose name the home already has
    /// is that room; a really new one is added to `new_rooms`.
    fn choose_room(
        &self,
        choice: RoomChoice,
        new_rooms: &mut BTreeMap<RoomId, RoomConfig>,
    ) -> Result<Option<RoomId>, ChangeError> {
        let named = self.rooms.read().unwrap_or_else(PoisonError::into_inner);
        let shown = rooms_of(&self.read(), &named);
        match choice {
            RoomChoice::None => Ok(None),
            RoomChoice::Existing { id } => {
                let known = named.contains_key(&id) || shown.iter().any(|room| room.id == id);
                known.then_some(Some(id)).ok_or(ChangeError::UnknownRoom)
            }
            RoomChoice::New { name } => {
                let name =
                    typed_name(&name, MAX_ROOM_NAME_CHARS).ok_or(ChangeError::InvalidRoom)?;
                let same = |other: &str| vesta_core::room::same_name(other, &name);
                if let Some(room) = shown.iter().find(|room| same(&room.name)) {
                    return Ok(Some(room.id.clone()));
                }
                if let Some((id, _)) = named.iter().find(|(id, _)| same(&room_name(&named, id))) {
                    return Ok(Some(id.clone()));
                }
                let configs = self.configs.read().unwrap_or_else(PoisonError::into_inner);
                let taken = |id: &RoomId| {
                    named.contains_key(id)
                        || shown.iter().any(|room| &room.id == id)
                        || configs.iter().any(|config| {
                            config.room.as_ref() == Some(id)
                                || config
                                    .endpoints
                                    .values()
                                    .any(|o| o.room.as_ref() == Some(id))
                        })
                };
                let id =
                    vesta_core::room::id_for_name(&name, taken).ok_or(ChangeError::InvalidRoom)?;
                new_rooms.insert(id.clone(), RoomConfig { name });
                Ok(Some(id))
            }
        }
    }

    /// Removes a device from the home, everywhere: saved first, then its
    /// loop stops and it leaves the cache (every session resyncs). Nothing
    /// is sent to the device: it keeps working on its own. Screens that
    /// show it are left as they are; their tiles show it as missing.
    ///
    /// Not cancel safe between saving and going live: callers run it in a
    /// task of its own.
    pub(crate) async fn remove_device(&self, id: &DeviceId) -> Result<(), ChangeError> {
        let _changing = self.changing.lock().await;
        let known = self
            .configs
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|config| &config.id == id);
        if !known {
            return Err(ChangeError::UnknownDevice);
        }
        let store = Arc::clone(&*self.store.read().unwrap_or_else(PoisonError::into_inner));
        let to_remove = id.clone();
        tokio::task::spawn_blocking(move || store.remove_device(&to_remove))
            .await
            .context("config store task failed")
            .and_then(|stored| stored)
            .map_err(ChangeError::Store)?;

        // Saved: from here on nothing can fail and nothing awaits.
        if let Some(handle) = self
            .loops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id)
        {
            handle.abort();
        }
        self.drivers
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
        self.write().retain(|device| &device.id != id);
        self.dated
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
        self.configs
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|config| &config.id != id);
        self.changed
            .send_modify(|generation| *generation = generation.wrapping_add(1));
        tracing::info!(device = %id, "device removed from the home");
        Ok(())
    }

    /// A device's entry, when its driver runs (a device whose driver could
    /// not be built is not in the home the screens see).
    fn running_config(&self, id: &DeviceId) -> Option<DeviceConfig> {
        let running = self
            .drivers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(id);
        if !running {
            return None;
        }
        self.configs
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|config| &config.id == id)
            .cloned()
    }

    /// What the household may change on a device from the screen, as its
    /// driver declares it (`vesta_core::settings`). Empty when the driver
    /// declares nothing. Never a secret: only whether it is set.
    pub(crate) fn device_settings(
        &self,
        id: &DeviceId,
    ) -> Result<vesta_core::DeviceSettings, SettingsError> {
        let config = self
            .running_config(id)
            .ok_or(SettingsError::UnknownDevice)?;
        Ok(vesta_core::DeviceSettings {
            settings: self
                .registry
                .settings(&config.driver)
                .map(|household| household.settings(&config.config))
                .unwrap_or_default(),
        })
    }

    /// Changes some of a device's settings, as its driver allows. Applied
    /// and checked by the driver's own rules (a new key with the vendor's
    /// service), the driver is built with them, saved, and only then does
    /// the device start again with its new settings: its loop stops, the
    /// new driver takes its place, and every session resyncs (the device's
    /// new description, such as a meter more or less, reaches every
    /// screen). Its name, room and parts' names stay. A request that
    /// changes nothing saves nothing. Returns the settings as they are now.
    ///
    /// Not cancel safe between saving and going live: callers run it in a
    /// task of its own.
    pub(crate) async fn change_settings(
        &self,
        id: &DeviceId,
        changes: &[SettingChange],
    ) -> Result<vesta_core::DeviceSettings, SettingsError> {
        let _changing = self.changing.lock().await;
        let config = self
            .running_config(id)
            .ok_or(SettingsError::UnknownDevice)?;
        let household = self
            .registry
            .settings(&config.driver)
            .ok_or(SettingsError::Refused(SettingRefusal::UnknownSetting))?;
        let wanted = household
            .apply(&config.config, changes)
            .map_err(SettingsError::Refused)?;
        if wanted == config.config {
            return Ok(vesta_core::DeviceSettings {
                settings: household.settings(&config.config),
            });
        }
        let checked = timeout(
            SETTINGS_CHECK_TIMEOUT,
            household.check(&config.config, wanted),
        )
        .await
        .map_err(|_| SettingsError::Refused(SettingRefusal::Offline))?
        .map_err(SettingsError::Refused)?;
        let mut next = config;
        next.config = checked;
        let settings = household.settings(&next.config);
        self.swap_config(id, next).await.map_err(|failure| match failure {
            SwapError::Invalid => {
                // The message may name a field; the value is never in it.
                tracing::warn!(device = %id, "new settings the driver cannot run with: not saved");
                SettingsError::Refused(SettingRefusal::Invalid)
            }
            SwapError::Store(error) => SettingsError::Store(error),
        })?;
        tracing::info!(device = %id, "device settings changed; the device started again with them");
        Ok(vesta_core::DeviceSettings { settings })
    }

    /// Replaces the driver settings of `id` with `config` (work a sign-in
    /// left after saving: a device's password marked set, say): built,
    /// saved, then live, as [`Runtime::change_settings`]. Its name, room
    /// and parts stay.
    ///
    /// Not cancel safe between saving and going live: callers run it in a
    /// task of its own.
    pub(crate) async fn replace_driver_config(
        &self,
        id: &DeviceId,
        config: serde_json::Value,
    ) -> Result<(), SwapError> {
        let _changing = self.changing.lock().await;
        let Some(mut next) = self.running_config(id) else {
            return Err(SwapError::Invalid);
        };
        if next.config == config {
            return Ok(());
        }
        next.config = config;
        self.swap_config(id, next).await?;
        tracing::info!(device = %id, "a device's settings were replaced; it started again with them");
        Ok(())
    }

    /// Builds the driver for `next`, saves it, and only then puts it in
    /// place of the running one. Holds `changing`.
    async fn swap_config(&self, id: &DeviceId, next: DeviceConfig) -> Result<(), SwapError> {
        // Built before it is saved: settings the driver cannot run with are
        // never saved. Its own durable state, as before.
        let context = DriverContext::new(self.driver_state.open(id));
        let driver = self
            .registry
            .build(&next, &context)
            .map_err(|_| SwapError::Invalid)?;

        let store = Arc::clone(&*self.store.read().unwrap_or_else(PoisonError::into_inner));
        let to_store = next.clone();
        tokio::task::spawn_blocking(move || store.set_device_config(&to_store))
            .await
            .context("config store task failed")
            .and_then(|stored| stored)
            .map_err(SwapError::Store)?;

        // Saved: from here on nothing can fail and nothing awaits.
        if let Some(handle) = self
            .loops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id)
        {
            handle.abort();
        }
        self.drivers
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.clone(), Arc::clone(&driver));
        {
            let mut devices = self.write();
            if let Some(device) = devices.iter_mut().find(|device| &device.id == id) {
                let mut fresh = assemble_from(&next, driver.as_ref());
                // It answered a moment ago; its readings come with the
                // first one of the new loop.
                fresh.online = device.online;
                fresh.last_seen = device.last_seen;
                *device = fresh;
            }
        }
        if let Some(config) = self
            .configs
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .iter_mut()
            .find(|config| &config.id == id)
        {
            *config = next;
        }
        self.changed
            .send_modify(|generation| *generation = generation.wrapping_add(1));
        let handle = self
            .added
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .spawn(supervise(id.clone(), driver, self.updates.clone()));
        self.loops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.clone(), handle);
        Ok(())
    }

    /// The home's name and whether it is set up, as anyone of it may see
    /// them.
    pub(crate) fn home(&self) -> HomeInfo {
        self.home
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .info()
    }

    /// Renames the home and, with `finish`, ends the first run: saved
    /// first, then live, and every session resyncs (so every screen asks
    /// again what to show). A request that changes nothing saves nothing.
    /// Whether the first run may end (the settings PIN) is the caller's to
    /// check.
    ///
    /// Not cancel safe between saving and going live: callers run it in a
    /// task of its own.
    pub(crate) async fn update_home(
        &self,
        name: Option<String>,
        finish: bool,
    ) -> Result<HomeInfo, ChangeError> {
        let _changing = self.changing.lock().await;
        let current = self
            .home
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut next = current.clone();
        if let Some(name) = name {
            next.name = typed_home_name(&name).ok_or(ChangeError::InvalidName)?;
        }
        if finish {
            next.setup = SetupState::Done;
        }
        if next == current {
            return Ok(current.info());
        }
        let store = Arc::clone(&*self.store.read().unwrap_or_else(PoisonError::into_inner));
        let saved = next.clone();
        tokio::task::spawn_blocking(move || store.set_home(&saved.name, saved.setup))
            .await
            .context("config store task failed")
            .and_then(|stored| stored)
            .map_err(ChangeError::Store)?;

        // Saved: from here on nothing can fail and nothing awaits.
        *self.home.write().unwrap_or_else(PoisonError::into_inner) = next.clone();
        self.changed
            .send_modify(|generation| *generation = generation.wrapping_add(1));
        if next.name != current.name {
            self.tell_link(&next);
        }
        if next.setup != current.setup {
            tracing::info!("the home is set up: the panel shows it from now on");
        }
        Ok(next.info())
    }

    /// Tells the link what the home is called now, for the phones that join
    /// from here on. Nothing while the home has no name: the link keeps the
    /// one it was started with.
    fn tell_link(&self, home: &HomeSettings) {
        if let Some(link) = &self.phone_link
            && !home.name.is_empty()
        {
            link.set_home_name(&home.name);
        }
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

    /// Every device with its current state, and the rooms they are in.
    pub(crate) fn snapshot(&self) -> Snapshot {
        let devices = self.read().clone();
        let rooms = rooms_of(
            &devices,
            &self.rooms.read().unwrap_or_else(PoisonError::into_inner),
        );
        Snapshot { devices, rooms }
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

    /// Looks at one endpoint and its device as they are right now. `None`
    /// when the target does not exist.
    pub(crate) fn endpoint<T>(
        &self,
        target: &Target,
        look: impl FnOnce(&vesta_core::Device, &Endpoint) -> T,
    ) -> Option<T> {
        let devices = self.read();
        let device = devices
            .iter()
            .find(|device| &device.id == target.device())?;
        let endpoint = device.endpoint(target.endpoint())?;
        Some(look(device, endpoint))
    }

    /// "Open doors only at home": sensitive commands from away are refused.
    pub(crate) fn set_doors_only_at_home(&self, on: bool) {
        self.doors_only_at_home.store(on, Ordering::SeqCst);
    }

    pub(crate) fn doors_only_at_home(&self) -> bool {
        self.doors_only_at_home.load(Ordering::SeqCst)
    }

    /// Runs one command for a caller with `rights` (`access.rs`), confirmed
    /// as `confirmation` says, sent from away or not (`from_away`: a
    /// phone's connection through the home's endpoint for away). Checks, in
    /// order: the target exists and supports the command (`unsupported`),
    /// the caller may send it (`rejected` / `not_allowed`), a sensitive
    /// command was confirmed (`rejected` / `confirmation_required`); from
    /// away, that sensitive commands are not kept for use at home
    /// (`at_home_only`) and were confirmed by the phone's own prompt
    /// (`phone_prompt_required`); the device is online (`offline`); then the
    /// driver gets `command_timeout` (`slow_command_timeout` for a slow
    /// command) to accept it (`timeout`).
    pub(crate) async fn execute(
        &self,
        request: &CommandRequest,
        rights: CommandRights,
        confirmation: Confirmation,
        from_away: bool,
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
        if request.command.is_sensitive(endpoint_type) {
            if !confirmation.is_given() {
                return Err(CommandError::Rejected {
                    reason: RejectReason::ConfirmationRequired,
                });
            }
            if from_away {
                if self.doors_only_at_home() {
                    return Err(CommandError::Rejected {
                        reason: RejectReason::AtHomeOnly,
                    });
                }
                // From away, only the phone's own prompt, with a face or a
                // finger: the owner's decision 7, biometrics only, so not
                // the phone's code (still the app's word:
                // `vesta_core::Confirmation`).
                if confirmation != Confirmation::PhoneBiometrics {
                    return Err(CommandError::Rejected {
                        reason: RejectReason::PhonePromptRequired,
                    });
                }
            }
            // Where the confirmation came from, for whoever reads the log:
            // the phone's own prompt, or a "yes" on a screen.
            tracing::info!(target = %request.target, ?confirmation, from_away, "sensitive command confirmed");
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
        let mut dated = self.dated.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(update, BusEvent::Availability(change) if change.last_seen.is_some()) {
            dated.insert(device_id.clone());
        }
        // A device dated by its driver: its `last_seen` is only what the
        // driver says.
        let heard_now = (!dated.contains(device_id)).then_some(now);
        drop(dated);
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
                if heard_now.is_some() {
                    device.last_seen = heard_now;
                }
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
                if heard_now.is_some() {
                    device.last_seen = heard_now;
                }
                true
            }
            BusEvent::Availability(change) => {
                let before = device.last_seen;
                match change.last_seen {
                    Some(at) => device.last_seen = Some(at),
                    None if change.online && heard_now.is_some() => device.last_seen = heard_now,
                    None => {}
                }
                let changed = device.online != change.online;
                device.online = change.online;
                if changed {
                    tracing::info!(device = %device.id, online = change.online, "availability changed");
                }
                // Clients learn a new "last heard" too.
                changed || (change.last_seen.is_some() && device.last_seen != before)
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

/// Every room a device or endpoint is in, named, in the order they first
/// appear.
fn rooms_of(devices: &[vesta_core::Device], named: &BTreeMap<RoomId, RoomConfig>) -> Vec<Room> {
    let mut rooms: Vec<Room> = Vec::new();
    let used = devices.iter().flat_map(|device| {
        device.room.iter().chain(
            device
                .endpoints
                .iter()
                .filter_map(|endpoint| endpoint.room.as_ref()),
        )
    });
    for id in used {
        if !rooms.iter().any(|room| &room.id == id) {
            rooms.push(Room {
                id: id.clone(),
                name: room_name(named, id),
            });
        }
    }
    rooms
}

/// The home's name (empty: not named yet) and whether it is set up.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HomeSettings {
    name: String,
    setup: SetupState,
}

impl HomeSettings {
    fn info(&self) -> HomeInfo {
        HomeInfo {
            name: (!self.name.is_empty()).then(|| self.name.clone()),
            set_up: self.setup == SetupState::Done,
        }
    }
}

/// Why a device (or the home itself) was not changed or removed. Nothing
/// changed.
#[derive(Debug)]
pub(crate) enum ChangeError {
    /// No such device in the home.
    UnknownDevice,
    /// The device has no such part.
    UnknownEndpoint,
    /// A name that is empty, too long or has control characters.
    InvalidName,
    /// The same for a new room's name.
    InvalidRoom,
    /// The home has no such room.
    UnknownRoom,
    /// That part cannot be shown as that kind.
    KindNotAllowed,
    /// The store failed. Hub-side only: the message may name paths.
    Store(anyhow::Error),
}

/// Why a device's driver settings were not replaced.
#[derive(Debug)]
pub(crate) enum SwapError {
    /// No such running device, or a driver that cannot run with them.
    Invalid,
    /// The store failed. Hub-side only: the message may name paths.
    Store(anyhow::Error),
}

/// Why a device's settings were not changed. Nothing changed.
#[derive(Debug)]
pub(crate) enum SettingsError {
    /// No such device in the home (or its driver does not run).
    UnknownDevice,
    /// The driver, or the vendor's service it asked, did not take them.
    Refused(SettingRefusal),
    /// The store failed. Hub-side only: the message may name paths.
    Store(anyhow::Error),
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

/// Durable storage for the devices of the home (`config.json`). Every
/// method is called on a blocking thread, one at a time; on error nothing
/// may have changed. Entries hold device secrets: never log them.
pub trait ConfigStore: Send + Sync + 'static {
    /// Adds `devices` to the saved config so they survive a restart,
    /// leaving everything else in it as it is.
    fn add_devices(&self, devices: &[DeviceConfig]) -> anyhow::Result<()>;

    /// Saves what the household sees of a device that is already saved:
    /// its `name`, `room` and the names, kinds and rooms of its parts
    /// (`endpoints`). Its driver, its settings and anything else in its
    /// entry stay as they are. `rooms` are room names to add (or replace)
    /// in `config.json`'s `rooms`; the other rooms stay. A store that only
    /// adds devices refuses, so nothing changes.
    fn update_device(
        &self,
        _device: &DeviceConfig,
        _rooms: &BTreeMap<RoomId, RoomConfig>,
    ) -> anyhow::Result<()> {
        bail!("this config store cannot change devices")
    }

    /// Removes a device's entry from the saved config, leaving everything
    /// else in it as it is. A device that is not there is already removed.
    /// A store that only adds devices refuses, so nothing changes.
    fn remove_device(&self, _id: &DeviceId) -> anyhow::Result<()> {
        bail!("this config store cannot remove devices")
    }

    /// Saves the home's name (`home_name`) and whether it is set up
    /// (`setup`, written only while the first run is not over), leaving
    /// everything else as it is. A store that only adds devices refuses,
    /// so nothing changes.
    fn set_home(&self, _name: &str, _setup: SetupState) -> anyhow::Result<()> {
        bail!("this config store cannot change the home")
    }

    /// Saves a device's driver settings (its `config`) after the household
    /// changed some of them from the screen. Everything else in its entry,
    /// and in the file, stays as it is. A store that only adds devices
    /// refuses, so nothing changes.
    fn set_device_config(&self, _device: &DeviceConfig) -> anyhow::Result<()> {
        bail!("this config store cannot change a device's settings")
    }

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

    fn update_device(
        &self,
        _device: &DeviceConfig,
        _rooms: &BTreeMap<RoomId, RoomConfig>,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    fn remove_device(&self, _id: &DeviceId) -> anyhow::Result<()> {
        Ok(())
    }

    fn set_home(&self, _name: &str, _setup: SetupState) -> anyhow::Result<()> {
        Ok(())
    }

    fn set_device_config(&self, _device: &DeviceConfig) -> anyhow::Result<()> {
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
///
/// For a home that has no `config.json` yet (a new home), [`Self::or_new`]
/// says what the file holds until it is first written: the first save
/// creates it.
#[derive(Debug, Clone)]
pub struct JsonConfigStore {
    path: PathBuf,
    /// The text to start from while the file does not exist.
    missing: Option<String>,
}

impl JsonConfigStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            missing: None,
        }
    }

    /// While the file does not exist, starts from `config` (the home the
    /// Hub was started with), so the first save creates it with everything
    /// else in `config`. Without this, a missing file is an error.
    pub fn or_new(mut self, config: &HubConfig) -> anyhow::Result<Self> {
        let mut text = serde_json::to_string_pretty(config).context("could not encode config")?;
        text.push('\n');
        self.missing = Some(text);
        Ok(self)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl JsonConfigStore {
    /// The file's text and what it says, checked to be a config object
    /// with a `devices` list.
    fn load(&self) -> anyhow::Result<(String, serde_json::Value)> {
        let shown = self.path.display();
        let text = match (fs::read_to_string(&self.path), &self.missing) {
            (Ok(text), _) => text,
            (Err(error), Some(missing)) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.clone()
            }
            (Err(error), _) => {
                return Err(error).with_context(|| format!("could not read {shown}"));
            }
        };
        let document: serde_json::Value =
            serde_json::from_str(&text).with_context(|| format!("{shown} is not valid JSON"))?;
        if !document.is_object() {
            bail!("{shown} is not a JSON object");
        }
        if document.get("devices").is_some_and(|list| !list.is_array()) {
            bail!("`devices` in {shown} is not a list");
        }
        Ok((text, document))
    }

    /// Where device `id` is in the file's `devices` list. `None` when it is
    /// not there; an error when it is there twice (the file was changed by
    /// hand and is no longer a valid config).
    fn position(
        &self,
        document: &serde_json::Value,
        id: &DeviceId,
    ) -> anyhow::Result<Option<usize>> {
        let list = document
            .get("devices")
            .and_then(serde_json::Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let mut found = list.iter().enumerate().filter(|(_, entry)| {
            entry.get("id").and_then(serde_json::Value::as_str) == Some(id.as_str())
        });
        let first = found.next().map(|(index, _)| index);
        if found.next().is_some() {
            bail!("device `{id}` is in {} more than once", self.path.display());
        }
        Ok(first)
    }

    /// Writes `spliced` if it reads back as exactly `document`, else the
    /// whole document again.
    fn save(&self, spliced: Option<String>, document: &serde_json::Value) -> anyhow::Result<()> {
        let spliced = spliced.filter(|spliced| {
            serde_json::from_str::<serde_json::Value>(spliced).is_ok_and(|read| &read == document)
        });
        let json = match spliced {
            Some(spliced) => spliced.into_bytes(),
            None => {
                let mut json =
                    serde_json::to_vec_pretty(document).context("could not encode config")?;
                json.push(b'\n');
                json
            }
        };
        write_private(&self.path, &json)
            .with_context(|| format!("could not write {}", self.path.display()))
    }
}

impl ConfigStore for JsonConfigStore {
    fn add_devices(&self, devices: &[DeviceConfig]) -> anyhow::Result<()> {
        let shown = self.path.display();
        let (text, mut document) = self.load()?;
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
        self.save(splice_devices(&text, &entries), &document)
    }

    /// Edits the device's entry in place: `name`, `room` and, per part,
    /// `name`, `type` and `room` under `endpoints` (an endpoint's other
    /// settings, such as a meter's `role`, stay). Room names go into
    /// `rooms`. Every other byte of the file stays as it is when the file
    /// is laid out the usual way (one device per line or more).
    fn update_device(
        &self,
        device: &DeviceConfig,
        rooms: &BTreeMap<RoomId, RoomConfig>,
    ) -> anyhow::Result<()> {
        let shown = self.path.display();
        let (text, mut document) = self.load()?;
        let index = self
            .position(&document, &device.id)?
            .with_context(|| format!("device `{}` is not in {shown}", device.id))?;
        let entry = document
            .get_mut("devices")
            .and_then(|list| list.get_mut(index))
            .and_then(serde_json::Value::as_object_mut)
            .with_context(|| format!("device `{}` in {shown} is not an object", device.id))?;
        let edits = presentation_of(entry, device)?;
        let mut named_rooms = None;
        if !rooms.is_empty() {
            let root = document
                .as_object_mut()
                .with_context(|| format!("{shown} is not a JSON object"))?;
            let list = root
                .entry("rooms")
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
                .as_object_mut()
                .with_context(|| format!("`rooms` in {shown} is not an object"))?;
            for (id, room) in rooms {
                let entry = list
                    .entry(id.as_str())
                    .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
                match entry.as_object_mut() {
                    Some(entry) => {
                        entry.insert("name".to_owned(), room.name.clone().into());
                    }
                    None => {
                        *entry = serde_json::to_value(room).context("could not encode a room")?
                    }
                }
            }
            named_rooms = Some(serde_json::Value::Object(list.clone()));
        }
        let spliced = splice_entry(&text, index, &edits).and_then(|text| match &named_rooms {
            Some(rooms) => {
                let root = json_text::skip_space(text.as_bytes(), 0);
                let splices = json_text::set_member(
                    &text,
                    root,
                    "rooms",
                    Some(rooms),
                    Place::Before("devices"),
                )?;
                json_text::apply(&text, splices)
            }
            None => Some(text),
        });
        self.save(spliced, &document)
    }

    /// Replaces the device's `config` in its entry. Every other byte of the
    /// file stays as it is when the file is laid out the usual way. The
    /// file stays `0600`: the settings may hold a key.
    fn set_device_config(&self, device: &DeviceConfig) -> anyhow::Result<()> {
        let shown = self.path.display();
        let (text, mut document) = self.load()?;
        let index = self
            .position(&document, &device.id)?
            .with_context(|| format!("device `{}` is not in {shown}", device.id))?;
        let entry = document
            .get_mut("devices")
            .and_then(|list| list.get_mut(index))
            .and_then(serde_json::Value::as_object_mut)
            .with_context(|| format!("device `{}` in {shown} is not an object", device.id))?;
        entry.insert("config".to_owned(), device.config.clone());
        let edits: Vec<Edit> = vec![(
            "config",
            Some(device.config.clone()),
            Place::After("driver"),
        )];
        self.save(splice_entry(&text, index, &edits), &document)
    }

    fn remove_device(&self, id: &DeviceId) -> anyhow::Result<()> {
        let (text, mut document) = self.load()?;
        let Some(index) = self.position(&document, id)? else {
            return Ok(());
        };
        if let Some(list) = document
            .get_mut("devices")
            .and_then(serde_json::Value::as_array_mut)
        {
            list.remove(index);
        }
        let spliced = root_list(&text, "devices")
            .and_then(|(open, _)| json_text::remove_element(&text, open, index))
            .and_then(|splice| json_text::apply(&text, vec![splice]));
        self.save(spliced, &document)
    }

    /// Sets `home_name`, and `setup` while the first run is not over
    /// (removed once it is). Every other byte stays as it is when the
    /// file is laid out the usual way.
    fn set_home(&self, name: &str, setup: SetupState) -> anyhow::Result<()> {
        let shown = self.path.display();
        let (text, mut document) = self.load()?;
        let root = document
            .as_object_mut()
            .with_context(|| format!("{shown} is not a JSON object"))?;
        let name = serde_json::Value::String(name.to_owned());
        let setup = (!setup.is_done())
            .then(|| serde_json::to_value(setup))
            .transpose()
            .context("could not encode the setup state")?;
        root.insert("home_name".to_owned(), name.clone());
        match &setup {
            Some(setup) => root.insert("setup".to_owned(), setup.clone()),
            None => root.remove("setup"),
        };
        let start = json_text::skip_space(text.as_bytes(), 0);
        let spliced = json_text::set_member(
            &text,
            start,
            "home_name",
            Some(&name),
            Place::After("schema_version"),
        )
        .and_then(|splices| json_text::apply(&text, splices))
        .and_then(|text| {
            let start = json_text::skip_space(text.as_bytes(), 0);
            let splices = json_text::set_member(
                &text,
                start,
                "setup",
                setup.as_ref(),
                Place::After("home_name"),
            )?;
            json_text::apply(&text, splices)
        });
        self.save(spliced, &document)
    }
}

/// One edit of a device entry's member: its new value, or `None` to drop it.
type Edit = (&'static str, Option<serde_json::Value>, Place<'static>);

/// Applies `device`'s presentation to its entry from the file (`entry`,
/// changed in place) and returns the member edits that do the same to the
/// file's text. Only `name`, `room` and `endpoints` change; within
/// `endpoints`, only each part's `name`, `type` and `room`.
fn presentation_of(
    entry: &mut serde_json::Map<String, serde_json::Value>,
    device: &DeviceConfig,
) -> anyhow::Result<Vec<Edit>> {
    let name = serde_json::Value::from(device.name.clone());
    let room = device
        .room
        .as_ref()
        .map(|room| serde_json::Value::from(room.as_str()));
    let mut endpoints = entry
        .get("endpoints")
        .and_then(serde_json::Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut ids: Vec<String> = endpoints.keys().cloned().collect();
    ids.extend(device.endpoints.keys().map(|id| id.as_str().to_owned()));
    for id in ids {
        let presentation = vesta_core::EndpointId::new(id.as_str())
            .ok()
            .and_then(|endpoint| device.endpoints.get(&endpoint));
        let part = endpoints
            .entry(id.clone())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        let Some(part) = part.as_object_mut() else {
            bail!("endpoint `{id}` of device `{}` is not an object", device.id);
        };
        let set = |part: &mut serde_json::Map<String, serde_json::Value>,
                   key: &str,
                   value: Option<serde_json::Value>| {
            match value {
                Some(value) => {
                    part.insert(key.to_owned(), value);
                }
                None => {
                    part.remove(key);
                }
            }
        };
        set(
            part,
            "name",
            presentation.and_then(|p| p.name.clone()).map(Into::into),
        );
        set(
            part,
            "type",
            presentation
                .and_then(|p| p.endpoint_type)
                .map(serde_json::to_value)
                .transpose()
                .context("could not encode an endpoint type")?,
        );
        set(
            part,
            "room",
            presentation
                .and_then(|p| p.room.as_ref())
                .map(|room| room.as_str().into()),
        );
        if part.is_empty() {
            endpoints.remove(&id);
        }
    }
    let endpoints = (!endpoints.is_empty()).then_some(serde_json::Value::Object(endpoints));

    let mut edits: Vec<Edit> = Vec::new();
    for (key, value, place) in [
        ("name", Some(name), Place::After("id")),
        ("room", room, Place::After("name")),
        ("endpoints", endpoints, Place::Last),
    ] {
        if entry.get(key) == value.as_ref() {
            continue;
        }
        match &value {
            Some(value) => {
                entry.insert(key.to_owned(), value.clone());
            }
            None => {
                entry.remove(key);
            }
        }
        edits.push((key, value, place));
    }
    Ok(edits)
}

/// `text` with `edits` applied to element `index` of its root `devices`
/// list, every other byte left as it is.
fn splice_entry(text: &str, index: usize, edits: &[Edit]) -> Option<String> {
    let (open, _) = root_list(text, "devices")?;
    let entry = json_text::elements(text, open)?.get(index)?.start;
    let mut splices: Vec<Splice> = Vec::new();
    for (key, value, place) in edits {
        splices.extend(json_text::set_member(
            text,
            entry,
            key,
            value.as_ref(),
            *place,
        )?);
    }
    json_text::apply(text, splices)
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

/// [`assemble`] from the driver itself. A device that could not prove who
/// made it ([`DeviceDriver::unverified`], `matter.md`, D3) never shows an
/// endpoint as a kind that guards access, whatever its config says, and
/// never offers what would open a door: no lock and no trigger on any
/// endpoint, no cover on one that the driver or the config calls a door,
/// gate, garage door or lock. Commands are checked against what is shown,
/// so the Hub refuses them before they reach the driver.
fn assemble_from(config: &DeviceConfig, driver: &dyn DeviceDriver) -> vesta_core::Device {
    let descriptor = driver.describe();
    let reported: Vec<(vesta_core::EndpointId, vesta_core::EndpointType)> = descriptor
        .endpoints
        .iter()
        .map(|endpoint| (endpoint.id.clone(), endpoint.endpoint_type))
        .collect();
    let mut device = assemble(config, descriptor);
    if driver.unverified() {
        for endpoint in &mut device.endpoints {
            endpoint.capabilities.lock = None;
            endpoint.capabilities.trigger = None;
            let reported_kind = reported
                .iter()
                .find(|(id, _)| id == &endpoint.id)
                .map(|(_, kind)| *kind);
            if !endpoint.endpoint_type.guards_access()
                && !reported_kind.is_some_and(|kind| kind.guards_access())
            {
                continue;
            }
            tracing::warn!(
                device = %config.id,
                endpoint = %endpoint.id,
                "a device that could not prove who made it is never a door, gate or lock"
            );
            endpoint.capabilities.cover = None;
            endpoint.endpoint_type = reported_kind
                .filter(|kind| !kind.guards_access())
                .unwrap_or(vesta_core::EndpointType::Switch);
        }
    }
    device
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
            last_seen: None,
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

    /// A driver whose device could not prove who made it.
    struct Unproven;

    #[vesta_core::async_trait]
    impl DeviceDriver for Unproven {
        fn describe(&self) -> DeviceDescriptor {
            let mut relay = endpoint("relay", EndpointType::Switch);
            relay.capabilities.on_off = Some(vesta_core::OnOffCapability::default());
            relay.capabilities.cover = Some(vesta_core::CoverCapability {
                features: vesta_core::CoverFeatures {
                    kind: vesta_core::CoverKind::Garage,
                    position: false,
                    stop: true,
                },
                state: None,
            });
            let mut strike = endpoint("strike", EndpointType::Lock);
            strike.capabilities.lock = Some(vesta_core::LockCapability {
                features: vesta_core::LockFeatures { unlatch: true },
                state: None,
            });
            strike.capabilities.trigger = Some(vesta_core::TriggerCapability {});
            DeviceDescriptor {
                endpoints: vec![relay, strike],
            }
        }

        async fn execute(
            &self,
            _endpoint: &EndpointId,
            _cmd: vesta_core::Command,
        ) -> Result<(), DriverError> {
            Err(DriverError::Unsupported)
        }

        async fn run(&self, _sink: EventSink) -> Result<(), DriverError> {
            Ok(())
        }

        fn unverified(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_device_that_could_not_prove_its_maker_never_guards_a_door() {
        let device = assemble_from(
            &config(json!({
                "id": "relay_box",
                "name": "Relay box",
                "driver": "anything",
                "config": {},
                "endpoints": { "relay": { "type": "garage_door" } }
            })),
            &Unproven,
        );
        let kinds: Vec<EndpointType> = device.endpoints.iter().map(|e| e.endpoint_type).collect();
        // The installer's door is refused (back to what the driver says),
        // and so is a lock the driver itself reports.
        assert_eq!(kinds, [EndpointType::Switch, EndpointType::Switch]);
        // Nothing that opens a door is left, so the Hub refuses those
        // commands; the plain switch still switches.
        let (relay, strike) = (&device.endpoints[0], &device.endpoints[1]);
        assert!(relay.capabilities.on_off.is_some());
        assert!(relay.capabilities.cover.is_none());
        assert!(strike.capabilities.lock.is_none() && strike.capabilities.trigger.is_none());
        let unlock = vesta_core::Command::Lock(vesta_core::LockCommand::Unlock);
        let open = vesta_core::Command::Cover(vesta_core::CoverCommand::Open);
        assert!(!strike.capabilities.supports(&unlock));
        assert!(!relay.capabilities.supports(&open));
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
        runtime
            .execute(&request, CommandRights::All, Confirmation::None, false)
            .await
            .unwrap();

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

    /// Remembers what it was asked to save, and fails when told to.
    #[derive(Default)]
    struct Saved {
        fail: std::sync::atomic::AtomicBool,
        updated: Mutex<Vec<(DeviceConfig, BTreeMap<RoomId, RoomConfig>)>>,
        removed: Mutex<Vec<String>>,
    }

    impl Saved {
        fn check(&self) -> anyhow::Result<()> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                bail!("the disk is full");
            }
            Ok(())
        }
    }

    impl ConfigStore for Arc<Saved> {
        fn add_devices(&self, _devices: &[DeviceConfig]) -> anyhow::Result<()> {
            self.check()
        }

        fn update_device(
            &self,
            device: &DeviceConfig,
            rooms: &BTreeMap<RoomId, RoomConfig>,
        ) -> anyhow::Result<()> {
            self.check()?;
            self.updated
                .lock()
                .unwrap()
                .push((device.clone(), rooms.clone()));
            Ok(())
        }

        fn remove_device(&self, id: &DeviceId) -> anyhow::Result<()> {
            self.check()?;
            self.removed.lock().unwrap().push(id.to_string());
            Ok(())
        }
    }

    const THINGS: &str = r#"{
        "schema_version": 1,
        "home_name": "Test Home",
        "rooms": { "salon": { "name": "Salón" } },
        "devices": [
            { "id": "desk_lamp", "name": "Desk lamp", "room": "study", "driver": "sim",
              "config": { "model": "light", "latency_ms": 0 },
              "endpoints": { "main": { "name": "Old name" } } },
            { "id": "ceiling_fan", "name": "Ceiling fan", "room": "salon", "driver": "sim",
              "config": { "model": "ceiling_fan", "latency_ms": 0 },
              "endpoints": { "light": { "name": "Fan light", "room": "study" } } },
            { "id": "hall_plug", "name": "Hall plug", "driver": "sim",
              "config": { "model": "smart_plug", "latency_ms": 0 } },
            { "id": "bedroom_blind", "name": "Blind", "driver": "sim",
              "config": { "model": "blind", "latency_ms": 0 } }
        ]
    }"#;

    fn things(tasks: &mut JoinSet<()>) -> (Arc<Runtime>, Arc<Saved>) {
        let runtime = Runtime::start(
            &HubConfig::from_json(THINGS).unwrap(),
            &Registry::builtin(),
            &HubOptions::default(),
            tasks,
        );
        let saved = Arc::new(Saved::default());
        runtime.set_store(Arc::new(Arc::clone(&saved)));
        (runtime, saved)
    }

    fn update(value: serde_json::Value) -> DeviceUpdate {
        serde_json::from_value(value).unwrap()
    }

    fn device_id(raw: &str) -> DeviceId {
        DeviceId::new(raw).unwrap()
    }

    fn rooms(runtime: &Runtime) -> Vec<(String, String)> {
        runtime
            .snapshot()
            .rooms
            .into_iter()
            .map(|room| (room.id.to_string(), room.name))
            .collect()
    }

    /// What the household sees of the home: names, kinds and rooms (not
    /// whether things are online, which changes by itself).
    fn shown(runtime: &Runtime) -> serde_json::Value {
        let mut snapshot = serde_json::to_value(runtime.snapshot()).unwrap();
        for device in snapshot["devices"].as_array_mut().unwrap() {
            let device = device.as_object_mut().unwrap();
            device.remove("online");
            device.remove("last_seen");
            for endpoint in device["endpoints"].as_array_mut().unwrap() {
                endpoint.as_object_mut().unwrap().remove("capabilities");
            }
        }
        snapshot
    }

    fn device(runtime: &Runtime, id: &str) -> vesta_core::Device {
        runtime
            .snapshot()
            .devices
            .into_iter()
            .find(|device| device.id == id)
            .unwrap()
    }

    #[tokio::test]
    async fn rooms_have_names_in_the_snapshot() {
        let mut tasks = JoinSet::new();
        let (runtime, _) = things(&mut tasks);
        assert_eq!(
            rooms(&runtime),
            [
                ("study".to_owned(), "Study".to_owned()),
                ("salon".to_owned(), "Salón".to_owned()),
            ]
        );
        let json = serde_json::to_value(runtime.snapshot()).unwrap();
        assert_eq!(json["rooms"][1], json!({ "id": "salon", "name": "Salón" }));
        tasks.shutdown().await;
    }

    #[tokio::test]
    async fn a_thing_is_renamed_and_moved_saved_first() {
        let mut tasks = JoinSet::new();
        let (runtime, saved) = things(&mut tasks);
        let updates = runtime.subscribe();
        let lamp = device_id("desk_lamp");

        // A single-part thing *is* its part: the new name shows on it,
        // also over the older name the part had.
        let changed = runtime
            .update_device(
                &lamp,
                update(json!({
                    "name": "  Reading lamp ",
                    "room": { "kind": "new", "name": "Habitación de invitados" }
                })),
            )
            .await
            .unwrap();
        assert_eq!(changed.name, "Reading lamp");
        assert_eq!(changed.endpoints[0].name, "Reading lamp");
        assert_eq!(changed.room.as_ref().unwrap(), "habitacion_de_invitados");
        assert_eq!(device(&runtime, "desk_lamp"), changed);
        assert!(
            rooms(&runtime).contains(&(
                "habitacion_de_invitados".to_owned(),
                "Habitación de invitados".to_owned()
            )),
            "{:?}",
            rooms(&runtime)
        );
        assert!(updates.devices.has_changed().unwrap(), "sessions resync");
        {
            let updated = saved.updated.lock().unwrap();
            let (config, new_rooms) = &updated[0];
            assert_eq!(config.name, "Reading lamp");
            assert!(config.endpoints.is_empty(), "the old part name is dropped");
            assert_eq!(config.driver, "sim", "the rest of the entry is the same");
            assert_eq!(
                new_rooms[&RoomId::new("habitacion_de_invitados").unwrap()].name,
                "Habitación de invitados"
            );
        }

        // Typing a room the home has (in other words of case) is that room;
        // so is picking one. Choosing a room moves every part.
        let fan = device_id("ceiling_fan");
        let moved = runtime
            .update_device(
                &fan,
                update(json!({ "room": { "kind": "new", "name": "habitación de INVITADOS" } })),
            )
            .await
            .unwrap();
        assert_eq!(moved.room.as_ref().unwrap(), "habitacion_de_invitados");
        assert!(
            moved
                .endpoints
                .iter()
                .all(|endpoint| endpoint.room.is_none())
        );
        assert!(saved.updated.lock().unwrap()[1].1.is_empty(), "no new room");
        let moved = runtime
            .update_device(
                &fan,
                update(json!({ "room": { "kind": "existing", "id": "salon" } })),
            )
            .await
            .unwrap();
        assert_eq!(moved.room.as_ref().unwrap(), "salon");
        let unplaced = runtime
            .update_device(&fan, update(json!({ "room": { "kind": "none" } })))
            .await
            .unwrap();
        assert_eq!(unplaced.room, None);
        // A room nothing is in any more keeps its name: typed again, it is
        // the same room.
        let back = runtime
            .update_device(
                &fan,
                update(json!({ "room": { "kind": "new", "name": "Salón" } })),
            )
            .await
            .unwrap();
        assert_eq!(back.room.as_ref().unwrap(), "salon");

        // Parts are renamed one by one; the fan keeps its state.
        let renamed = runtime
            .update_device(
                &fan,
                update(json!({ "endpoints": { "light": { "name": "Luz del ventilador" } } })),
            )
            .await
            .unwrap();
        assert_eq!(
            renamed.endpoint(&"light".parse().unwrap()).unwrap().name,
            "Luz del ventilador"
        );
        assert_eq!(renamed.name, "Ceiling fan");
        assert_eq!(saved.updated.lock().unwrap().len(), 6);

        // Nothing new: nothing saved, nobody resyncs.
        let quiet = runtime.subscribe();
        runtime
            .update_device(&fan, update(json!({ "name": "Ceiling fan" })))
            .await
            .unwrap();
        runtime
            .update_device(&fan, DeviceUpdate::default())
            .await
            .unwrap();
        assert_eq!(saved.updated.lock().unwrap().len(), 6);
        assert!(!quiet.devices.has_changed().unwrap());
        tasks.shutdown().await;
    }

    #[tokio::test]
    async fn only_plain_on_off_parts_change_kind() {
        let mut tasks = JoinSet::new();
        let (runtime, saved) = things(&mut tasks);
        let plug = device_id("hall_plug");
        let shown = runtime
            .update_device(
                &plug,
                update(json!({ "endpoints": { "main": { "type": "light" } } })),
            )
            .await
            .unwrap();
        assert_eq!(shown.endpoints[0].endpoint_type, EndpointType::Light);
        assert_eq!(
            saved.updated.lock().unwrap()[0].0.endpoints[&EndpointId::main()].endpoint_type,
            Some(EndpointType::Light)
        );
        // Back to what the plug says it is: no override left.
        let shown = runtime
            .update_device(
                &plug,
                update(json!({ "endpoints": { "main": { "type": "outlet" } } })),
            )
            .await
            .unwrap();
        assert_eq!(shown.endpoints[0].endpoint_type, EndpointType::Outlet);
        assert!(saved.updated.lock().unwrap()[1].0.endpoints.is_empty());

        // Never into or out of anything else: a door, a lock, a blind.
        let blind = device_id("bedroom_blind");
        for (id, kind) in [
            (&plug, "door"),
            (&plug, "lock"),
            (&plug, "fan"),
            (&blind, "light"),
            (&blind, "garage_door"),
        ] {
            let refused = runtime
                .update_device(
                    id,
                    update(json!({ "endpoints": { "main": { "type": kind } } })),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(refused, ChangeError::KindNotAllowed),
                "{id} {kind}"
            );
        }
        // Saying what it already is, is fine.
        runtime
            .update_device(
                &blind,
                update(json!({ "endpoints": { "main": { "type": "window_covering" } } })),
            )
            .await
            .unwrap();
        assert_eq!(saved.updated.lock().unwrap().len(), 2);
        tasks.shutdown().await;
    }

    #[tokio::test]
    async fn refused_changes_change_nothing() {
        let mut tasks = JoinSet::new();
        let (runtime, saved) = things(&mut tasks);
        let quiet = runtime.subscribe();
        let before = shown(&runtime);
        let lamp = device_id("desk_lamp");
        let long = "x".repeat(MAX_DEVICE_NAME_CHARS + 1);
        let long_room = "x".repeat(MAX_ROOM_NAME_CHARS + 1);
        for (id, change) in [
            ("nope", json!({ "name": "X" })),
            ("desk_lamp", json!({ "name": "" })),
            ("desk_lamp", json!({ "name": long })),
            ("desk_lamp", json!({ "name": "two\nlines" })),
            // What nobody can see is refused, not cleaned (the rule
            // phones follow too: `vesta_core::text`).
            ("desk_lamp", json!({ "name": "Desk lamp\u{200B}" })),
            (
                "desk_lamp",
                json!({ "room": { "kind": "new", "name": "\u{202E}cittA" } }),
            ),
            (
                "ceiling_fan",
                json!({ "endpoints": { "light": { "name": "Fan\u{2066} light" } } }),
            ),
            (
                "desk_lamp",
                json!({ "room": { "kind": "new", "name": " " } }),
            ),
            (
                "desk_lamp",
                json!({ "room": { "kind": "new", "name": long_room } }),
            ),
            (
                "desk_lamp",
                json!({ "room": { "kind": "existing", "id": "attic" } }),
            ),
            (
                "desk_lamp",
                json!({ "endpoints": { "light": { "name": "X" } } }),
            ),
            (
                "ceiling_fan",
                json!({ "endpoints": { "light": { "name": "" } } }),
            ),
            // Valid first, refused after: nothing of it happens.
            (
                "ceiling_fan",
                json!({ "name": "Fan", "endpoints": { "motor": { "name": "X" } } }),
            ),
        ] {
            let error = runtime
                .update_device(&device_id(id), update(change.clone()))
                .await
                .unwrap_err();
            assert!(!matches!(error, ChangeError::Store(_)), "{change}");
        }
        assert!(matches!(
            runtime.remove_device(&device_id("nope")).await,
            Err(ChangeError::UnknownDevice)
        ));

        // A store that fails: nothing is changed, removed or announced.
        saved.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        let failed = runtime
            .update_device(
                &lamp,
                update(
                    json!({ "name": "Reading lamp", "room": { "kind": "new", "name": "Attic" } }),
                ),
            )
            .await
            .unwrap_err();
        assert!(matches!(failed, ChangeError::Store(_)));
        assert!(matches!(
            runtime.remove_device(&lamp).await,
            Err(ChangeError::Store(_))
        ));
        assert_eq!(shown(&runtime), before);
        assert_eq!(runtime.device_configs().len(), 4);
        assert!(saved.updated.lock().unwrap().is_empty());
        assert!(saved.removed.lock().unwrap().is_empty());
        assert!(!quiet.devices.has_changed().unwrap());

        // And the room it would have made is still free.
        saved.fail.store(false, std::sync::atomic::Ordering::SeqCst);
        let changed = runtime
            .update_device(
                &lamp,
                update(json!({ "room": { "kind": "new", "name": "Attic" } })),
            )
            .await
            .unwrap();
        assert_eq!(changed.room.as_ref().unwrap(), "attic");
        tasks.shutdown().await;
    }

    /// A driver whose loop says whether it is running.
    struct Probe {
        running: Arc<std::sync::atomic::AtomicBool>,
    }

    /// Clears the flag when the loop's future is dropped (stopped).
    struct Running(Arc<std::sync::atomic::AtomicBool>);

    impl Drop for Running {
        fn drop(&mut self) {
            self.0.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[vesta_core::async_trait]
    impl DeviceDriver for Probe {
        fn describe(&self) -> DeviceDescriptor {
            DeviceDescriptor {
                endpoints: vec![endpoint("main", EndpointType::Switch)],
            }
        }

        async fn execute(
            &self,
            _endpoint: &EndpointId,
            _command: vesta_core::Command,
        ) -> Result<(), DriverError> {
            Ok(())
        }

        async fn run(&self, sink: EventSink) -> Result<(), DriverError> {
            self.running
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let _running = Running(Arc::clone(&self.running));
            sink.availability(true).await?;
            std::future::pending().await
        }
    }

    async fn until(what: &str, check: impl Fn() -> bool) {
        timeout(Duration::from_secs(5), async {
            while !check() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what}"));
    }

    /// A device whose driver says when it was last heard (a battery
    /// sensor heard through another device): its `last_seen` is only what
    /// the driver says, kept while it is not responding, and clients are
    /// told when it changes.
    #[tokio::test]
    async fn a_device_dated_by_its_driver_keeps_its_last_heard() {
        let home: HubConfig = serde_json::from_value(json!({
            "schema_version": 1,
            "home_name": "Test Home",
            "devices": [{ "id": "desk_lamp", "name": "Desk lamp", "driver": "sim",
                          "config": { "model": "light", "latency_ms": 0 } }]
        }))
        .unwrap();
        let mut tasks = JoinSet::new();
        let runtime = Runtime::start(
            &home,
            &Registry::builtin(),
            &HubOptions::default(),
            &mut tasks,
        );
        // Only what this test records.
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        let id = device_id("desk_lamp");
        let last_seen = || {
            runtime
                .read()
                .iter()
                .find(|device| device.id == id)
                .and_then(|device| device.last_seen)
        };
        let state = || {
            BusEvent::State(vesta_core::StateChange {
                target: vesta_core::Target::new(id.clone(), vesta_core::EndpointId::main()),
                state: vesta_core::OnOffState { on: true }.into(),
            })
        };
        let heard = |online: bool, at: Option<&str>| {
            BusEvent::Availability(AvailabilityChange {
                device_id: id.clone(),
                online,
                last_seen: at.map(|at| at.parse().unwrap()),
            })
        };
        let at = |text: &str| Some(text.parse::<Timestamp>().unwrap());

        // An ordinary device: the time its state arrived.
        assert!(runtime.record(&state()));
        let before = Timestamp::now();
        assert!(last_seen().is_some_and(|seen| seen <= before));

        // Its driver says when it was heard: that is kept, whatever arrives.
        assert!(runtime.record(&heard(true, Some("2026-12-01T03:15:00Z"))));
        assert_eq!(last_seen(), at("2026-12-01T03:15:00Z"));
        assert!(runtime.record(&state()));
        assert_eq!(
            last_seen(),
            at("2026-12-01T03:15:00Z"),
            "not the state's time"
        );
        // The same again: nothing to tell.
        assert!(!runtime.record(&heard(true, Some("2026-12-01T03:15:00Z"))));
        // Heard anew: clients are told.
        assert!(runtime.record(&heard(true, Some("2026-12-01T03:20:00Z"))));
        assert_eq!(last_seen(), at("2026-12-01T03:20:00Z"));
        // Not responding (its loop restarted, or its driver says so): the
        // last time it was heard stays.
        assert!(runtime.record(&heard(false, None)));
        assert_eq!(last_seen(), at("2026-12-01T03:20:00Z"));
        assert!(runtime.record(&heard(true, None)));
        assert_eq!(last_seen(), at("2026-12-01T03:20:00Z"));
    }

    #[tokio::test]
    async fn a_removed_device_stops_and_is_gone() {
        let probes: Arc<Mutex<HashMap<String, Arc<std::sync::atomic::AtomicBool>>>> =
            Arc::default();
        let mut registry = Registry::builtin();
        let made = Arc::clone(&probes);
        registry.register("probe", move |config, _context| {
            let running = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let name = config["name"].as_str().unwrap_or("").to_owned();
            made.lock().unwrap().insert(name, Arc::clone(&running));
            Ok(Arc::new(Probe { running }) as Arc<dyn DeviceDriver>)
        });
        let home: HubConfig = serde_json::from_value(json!({
            "schema_version": 1,
            "home_name": "Test Home",
            "devices": [
                { "id": "old_plug", "name": "Old plug", "driver": "probe", "config": { "name": "old" } },
                { "id": "desk_lamp", "name": "Desk lamp", "driver": "sim",
                  "config": { "model": "light", "latency_ms": 0 } }
            ]
        }))
        .unwrap();
        let mut tasks = JoinSet::new();
        let runtime = Runtime::start(&home, &registry, &HubOptions::default(), &mut tasks);
        let saved = Arc::new(Saved::default());
        runtime.set_store(Arc::new(Arc::clone(&saved)));
        // One more, added while the Hub runs: its loop is elsewhere.
        runtime
            .add_devices(vec![config(json!({
                "id": "new_plug", "name": "New plug", "driver": "probe", "config": { "name": "new" }
            }))])
            .await
            .unwrap();
        let probe = |name: &str| Arc::clone(&probes.lock().unwrap()[name]);
        let (old, new) = (probe("old"), probe("new"));
        until("both loops run", || {
            old.load(std::sync::atomic::Ordering::SeqCst)
                && new.load(std::sync::atomic::Ordering::SeqCst)
        })
        .await;

        // A failed save: the loop keeps running.
        saved.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(runtime.remove_device(&device_id("old_plug")).await.is_err());
        sleep(Duration::from_millis(20)).await;
        assert!(old.load(std::sync::atomic::Ordering::SeqCst));
        saved.fail.store(false, std::sync::atomic::Ordering::SeqCst);

        let mut updates = runtime.subscribe();
        for (id, running) in [("old_plug", &old), ("new_plug", &new)] {
            runtime.remove_device(&device_id(id)).await.unwrap();
            until("the loop stops", || {
                !running.load(std::sync::atomic::Ordering::SeqCst)
            })
            .await;
        }
        assert_eq!(*saved.removed.lock().unwrap(), ["old_plug", "new_plug"]);
        assert_eq!(ids(&runtime), ["desk_lamp"]);
        assert_eq!(runtime.device_configs().len(), 1);
        assert!(matches!(updates.recv().await, Some(BusRecv::Resync)));
        // Its commands are not routed any more, and its id is free again.
        let request: CommandRequest = serde_json::from_value(json!({
            "request_id": "c-1",
            "target": "old_plug/main",
            "command": { "capability": "on_off", "action": "on" }
        }))
        .unwrap();
        assert_eq!(
            runtime
                .execute(&request, CommandRights::All, Confirmation::None, false)
                .await,
            Err(CommandError::Unsupported)
        );
        assert!(!runtime.has_target(&"old_plug/main".parse().unwrap()));
        assert!(matches!(
            runtime.remove_device(&device_id("old_plug")).await,
            Err(ChangeError::UnknownDevice)
        ));
        let added = runtime
            .add_devices(vec![config(json!({
                "id": "old_plug", "name": "Old plug", "driver": "probe", "config": { "name": "old" }
            }))])
            .await
            .unwrap();
        assert_eq!(added, 1, "a removed thing can be brought back");
        assert_eq!(ids(&runtime), ["desk_lamp", "old_plug"]);

        runtime.stop().await;
        tasks.shutdown().await;
    }

    const FILE: &str = r#"{
  "schema_version": 1,
  "home_name": "Test Home",
  "installer_note": "kept as it is",
  "devices": [
    {
      "id": "desk_lamp",
      "name": "Desk lamp",
      "driver": "sim",
      "config": { "model": "light", "latency_ms": 10 }
    },
    {
      "id": "car_charger",
      "name": "Car charger",
      "room": "garage",
      "driver": "sim",
      "config": { "model": "ev_charger" },
      "wiring": "circuit 4",
      "endpoints": {
        "charger": { "name": "Charger" },
        "grid": { "role": "grid", "name": "Grid", "note": "kept" }
      }
    },
    {
      "id": "hall_plug",
      "name": "Hall plug",
      "driver": "sim",
      "config": { "model": "smart_plug" }
    }
  ]
}
"#;

    struct TempFile(PathBuf);

    impl TempFile {
        fn new(name: &str, contents: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "vesta-hub-things-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join(name);
            fs::write(&path, contents).unwrap();
            Self(path)
        }

        fn text(&self) -> String {
            fs::read_to_string(&self.0).unwrap()
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }

    /// `FILE`'s entry for `id`, exactly as written.
    fn entry_text(text: &str, id: &str) -> String {
        let (open, _) = root_list(text, "devices").unwrap();
        json_text::elements(text, open)
            .unwrap()
            .into_iter()
            .map(|range| text[range].to_owned())
            .find(|entry| entry.contains(&format!("\"id\": \"{id}\"")))
            .unwrap()
    }

    fn saved_config(file: &TempFile) -> HubConfig {
        HubConfig::from_json(&file.text()).unwrap()
    }

    #[test]
    fn the_config_file_store_changes_one_entry_in_place() {
        let file = TempFile::new("config.json", FILE);
        let store = JsonConfigStore::new(&file.0);
        let before = saved_config(&file);

        // Renamed and moved to a new room: that entry changes, and `rooms`
        // appears before `devices`; every other byte stays.
        let mut lamp = before.device(&device_id("desk_lamp")).unwrap().clone();
        lamp.name = "Lámpara de lectura".to_owned();
        lamp.room = Some(RoomId::new("estudio").unwrap());
        let new_room = BTreeMap::from([(
            RoomId::new("estudio").unwrap(),
            RoomConfig {
                name: "Estudio".to_owned(),
            },
        )]);
        store.update_device(&lamp, &new_room).unwrap();
        let text = file.text();
        assert_eq!(
            text,
            FILE.replace(
                "  \"devices\": [",
                "  \"rooms\": {\n    \"estudio\": {\n      \"name\": \"Estudio\"\n    }\n  },\n  \"devices\": ["
            )
            .replace(
                "\"name\": \"Desk lamp\",",
                "\"name\": \"Lámpara de lectura\",\n      \"room\": \"estudio\","
            )
        );
        let saved = saved_config(&file);
        assert_eq!(saved.device(&lamp.id), Some(&lamp));
        assert_eq!(saved.room_name(&RoomId::new("estudio").unwrap()), "Estudio");

        // Parts: only their names, kinds and rooms change; a meter's role,
        // a field this build does not know, the other entries: as they were.
        let mut charger = saved.device(&device_id("car_charger")).unwrap().clone();
        charger.room = None;
        charger
            .endpoints
            .remove(&EndpointId::new("charger").unwrap());
        let grid = charger
            .endpoints
            .get_mut(&EndpointId::new("grid").unwrap())
            .unwrap();
        grid.name = Some("Red".to_owned());
        grid.room = Some(RoomId::new("garage").unwrap());
        let other_rooms = BTreeMap::from([(
            RoomId::new("garage").unwrap(),
            RoomConfig {
                name: "Garaje".to_owned(),
            },
        )]);
        let others = [
            entry_text(&text, "desk_lamp"),
            entry_text(&text, "hall_plug"),
        ];
        store.update_device(&charger, &other_rooms).unwrap();
        let text = file.text();
        assert_eq!(
            entry_text(&text, "car_charger"),
            "{\n      \"id\": \"car_charger\",\n      \"name\": \"Car charger\",\n      \"driver\": \"sim\",\n      \"config\": { \"model\": \"ev_charger\" },\n      \"wiring\": \"circuit 4\",\n      \"endpoints\": {\n        \"grid\": {\n          \"name\": \"Red\",\n          \"note\": \"kept\",\n          \"role\": \"grid\",\n          \"room\": \"garage\"\n        }\n      }\n    }"
        );
        assert_eq!(
            [
                entry_text(&text, "desk_lamp"),
                entry_text(&text, "hall_plug")
            ],
            others
        );
        assert!(text.contains("  \"installer_note\": \"kept as it is\",\n"));
        assert!(text.contains("\"rooms\": {\n    \"estudio\": {\n      \"name\": \"Estudio\"\n    },\n    \"garage\": {\n      \"name\": \"Garaje\"\n    }\n  },"));
        let saved = saved_config(&file);
        assert_eq!(saved.device(&charger.id), Some(&charger));
        assert_eq!(saved.rooms.len(), 2);

        // Removing: the entry and its comma go, nothing else.
        for (id, left) in [
            ("car_charger", vec!["desk_lamp", "hall_plug"]),
            ("desk_lamp", vec!["hall_plug"]),
            ("hall_plug", vec![]),
        ] {
            let before = file.text();
            let kept: Vec<String> = left
                .iter()
                .map(|other| entry_text(&before, other))
                .collect();
            store.remove_device(&device_id(id)).unwrap();
            let text = file.text();
            let saved = saved_config(&file);
            let ids: Vec<&str> = saved
                .devices
                .iter()
                .map(|device| device.id.as_str())
                .collect();
            assert_eq!(ids, left);
            let now: Vec<String> = left.iter().map(|other| entry_text(&text, other)).collect();
            assert_eq!(now, kept);
            assert!(text.starts_with(&before[..before.find("\"devices\"").unwrap()]));
        }
        assert!(
            file.text().ends_with("\"devices\": []\n}\n"),
            "{}",
            file.text()
        );

        // Already gone: nothing to do, the file is not touched.
        let before = file.text();
        store.remove_device(&device_id("hall_plug")).unwrap();
        assert_eq!(file.text(), before);
        // Not there to change, or there twice: an error, and the file stays.
        assert!(store.update_device(&lamp, &BTreeMap::new()).is_err());
        assert_eq!(file.text(), before);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&file.0).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn the_config_file_store_refuses_what_it_cannot_read() {
        let twice = r#"{ "schema_version": 1, "home_name": "T", "devices": [
            { "id": "a", "name": "A", "driver": "sim" },
            { "id": "a", "name": "A again", "driver": "sim" }
        ] }"#;
        let lamp = sim("a", "light");
        for broken in [twice, "[]", "{ \"devices\": 3 }", "not json"] {
            let file = TempFile::new("config.json", broken);
            let store = JsonConfigStore::new(&file.0);
            assert!(
                store.update_device(&lamp, &BTreeMap::new()).is_err(),
                "{broken}"
            );
            if broken != twice {
                assert!(store.remove_device(&lamp.id).is_err(), "{broken}");
            }
            assert_eq!(file.text(), broken);
        }
        let file = TempFile::new("config.json", twice);
        assert!(
            JsonConfigStore::new(&file.0)
                .remove_device(&lamp.id)
                .is_err()
        );
        assert_eq!(file.text(), twice);

        // A layout it does not take on (one line): the document is written
        // again, with the same content.
        let line = r#"{ "schema_version": 1, "home_name": "T", "devices": [{ "id": "a", "name": "A", "driver": "sim" }, { "id": "b", "name": "B", "driver": "sim" }] }"#;
        let file = TempFile::new("config.json", line);
        let store = JsonConfigStore::new(&file.0);
        let mut renamed = config(json!({ "id": "a", "name": "Lamp", "driver": "sim" }));
        store.update_device(&renamed, &BTreeMap::new()).unwrap();
        assert_eq!(saved_config(&file).devices[0], renamed);
        renamed.room = Some(RoomId::new("hall").unwrap());
        store.update_device(&renamed, &BTreeMap::new()).unwrap();
        store.remove_device(&device_id("b")).unwrap();
        let saved = saved_config(&file);
        assert_eq!(saved.devices, [renamed]);
    }

    #[test]
    fn a_new_home_s_config_is_created_by_its_first_save() {
        let file = TempFile::new("placeholder", "");
        let path = file.0.with_file_name("config.json");
        let new = HubConfig::new_home();
        let store = JsonConfigStore::new(&path).or_new(&new).unwrap();
        assert!(!path.exists(), "nothing is written before a save");

        store.set_home("Casa", SetupState::Pending).unwrap();
        let saved = HubConfig::from_json(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved.name(), Some("Casa"));
        assert_eq!(saved.setup, SetupState::Pending);
        assert!(saved.devices.is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "it will hold device keys");
        }

        // The file is there now: what it says counts, not the template.
        store.add_devices(&[sim("lamp", "light")]).unwrap();
        store.set_home("Casa", SetupState::Done).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let saved = HubConfig::from_json(&text).unwrap();
        assert_eq!(saved.setup, SetupState::Done);
        assert!(
            !text.contains("setup"),
            "a home that is set up says nothing: {text}"
        );
        assert_eq!(saved.devices.len(), 1);

        // Without a template a missing file is an error, as before.
        let elsewhere = path.with_file_name("other.json");
        assert!(
            JsonConfigStore::new(&elsewhere)
                .set_home("X", SetupState::Done)
                .is_err()
        );
        assert!(!elsewhere.exists());
    }

    #[test]
    fn naming_the_home_keeps_the_rest_of_the_text() {
        let text = "{\n  \"schema_version\": 1,\n  \"home_name\": \"Home\",\n  \"devices\": [\n    { \"id\": \"a\", \"name\": \"A\", \"driver\": \"sim\" }\n  ],\n  \"installer_note\": \"kept\"\n}\n";
        let file = TempFile::new("config.json", text);
        let store = JsonConfigStore::new(&file.0);
        store.set_home("Casa", SetupState::Done).unwrap();
        assert_eq!(file.text(), text.replace("\"Home\"", "\"Casa\""));
        store.set_home("Casa", SetupState::Pending).unwrap();
        assert!(
            file.text()
                .contains("\"home_name\": \"Casa\",\n  \"setup\": \"pending\",\n  \"devices\""),
            "{}",
            file.text()
        );
        store.set_home("Casa", SetupState::Done).unwrap();
        assert_eq!(file.text(), text.replace("\"Home\"", "\"Casa\""));
    }

    #[tokio::test]
    async fn the_home_is_renamed_and_set_up_saved_first() {
        let mut tasks = JoinSet::new();
        let runtime = Runtime::start(
            &HubConfig::new_home(),
            &Registry::builtin(),
            &HubOptions::default(),
            &mut tasks,
        );
        assert_eq!(
            runtime.home(),
            HomeInfo {
                name: None,
                set_up: false
            }
        );
        let resyncs = runtime.subscribe();
        let named = runtime
            .update_home(Some("  Casa ".to_owned()), false)
            .await
            .unwrap();
        assert_eq!(named.name.as_deref(), Some("Casa"));
        assert!(!named.set_up);
        assert!(
            resyncs.devices.has_changed().unwrap(),
            "every screen asks again"
        );

        for refused in ["", "   ", "Ca\u{202E}sa", &"x".repeat(41)] {
            assert!(matches!(
                runtime.update_home(Some(refused.to_owned()), true).await,
                Err(ChangeError::InvalidName)
            ));
        }
        assert!(!runtime.home().set_up, "a refused request changes nothing");

        // A store that cannot save: nothing changes.
        struct Broken;
        impl ConfigStore for Broken {
            fn add_devices(&self, _devices: &[DeviceConfig]) -> anyhow::Result<()> {
                bail!("broken")
            }
            fn set_home(&self, _name: &str, _setup: SetupState) -> anyhow::Result<()> {
                bail!("broken")
            }
        }
        runtime.set_store(Arc::new(Broken));
        assert!(matches!(
            runtime.update_home(None, true).await,
            Err(ChangeError::Store(_))
        ));
        assert!(!runtime.home().set_up);

        runtime.set_store(Arc::new(MemoryConfigStore));
        let done = runtime.update_home(None, true).await.unwrap();
        assert!(done.set_up);
        assert_eq!(done.name.as_deref(), Some("Casa"));
        tasks.shutdown().await;
    }
}
