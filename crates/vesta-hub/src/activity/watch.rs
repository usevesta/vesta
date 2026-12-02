//! What the record hears from the things (`docs/architecture/activity.md`,
//! section 2): the runtime's bus, read by one task of the Hub's.
//!
//! - **A ring** (`doorbell.pressed`) is kept at once ([`Record::ring`]).
//! - **A thing that stopped responding** ([`keeps_history`]) is kept when
//!   it has not answered
//!   for [`GRACE`], or stopped [`DROPS`] times within [`AGAIN_WITHIN`]; at
//!   start, when it has not answered [`START_GRACE`] after the Hub started.
//!   Stopping again within [`AGAIN_WITHIN`] of answering counts on the same
//!   item; a blip before any item records nothing. Not answering for
//!   [`LONG`] straight makes the item worth knowing. A thing that has
//!   never answered is kept [`START_GRACE`] after the watcher first heard
//!   of it (at start, or when it was added).
//! - **What a thing says about itself** ([`States`]): a battery turning
//!   low, a lock jammed, a robot or a charger in error (each until it no
//!   longer is; again within [`BATTERY_AGAIN`] or [`NEEDS_AGAIN`] counts on
//!   the same item), the car finished charging (`charging` then
//!   `connected`, not locked, once per plug-in), the robot back on its base after
//!   cleaning. Read from the bus, and from the snapshot at start and after
//!   falling behind.
//! - **VESTA not running** ([`Alive`]): a heartbeat file beside the
//!   record's, written every minute. At start, a gap of
//!   [`NOT_RUNNING_AFTER`] or more is kept, unless the clock is behind the
//!   heartbeat (then it is only logged: the clock is not sure).
//! - **Falling behind the bus** is said ([`Record::missed`]); the things'
//!   states are then read again from the snapshot.
//! - **The clock**: every [`TICK`] the record looks at it
//!   ([`Record::look_at_clock`]).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio::sync::watch as tokio_watch;
use tokio::time::{Instant, MissedTickBehavior, interval};
use vesta_core::{
    ActivityKind, ActivityNeed, ActivityThing, BusEvent, BusRecv, CapabilityState, Device,
    DeviceId, EndpointId, EndpointType, EvChargerStatus, EventKind, LockStatus,
    MAX_DEVICE_NAME_CHARS, RobotVacuumStatus, Target, Timestamp, clean_name,
};

use super::Record;
use crate::dashboard::write_private;
use crate::runtime::Runtime;

/// How often the watcher looks at the clock and at things not answering.
pub(super) const TICK: Duration = Duration::from_secs(15);
/// Not answering this long is kept.
pub(super) const GRACE: Duration = Duration::from_secs(2 * 60);
/// Stopping this many times within [`AGAIN_WITHIN`] is kept, however short.
pub(super) const DROPS: usize = 3;
/// Stopping again within this of answering counts on the same item.
pub(super) const AGAIN_WITHIN: Duration = Duration::from_secs(60 * 60);
/// A thing that has never answered this long after the watcher first
/// heard of it is kept.
pub(super) const START_GRACE: Duration = Duration::from_secs(5 * 60);
/// Not answering this long straight is worth knowing.
pub(super) const LONG: Duration = Duration::from_secs(30 * 60);
/// A battery low again within this of recovering counts on the same item.
pub(super) const BATTERY_AGAIN: Duration = Duration::from_secs(24 * 60 * 60);
/// A thing that needs help again within this of recovering: the same item.
pub(super) const NEEDS_AGAIN: Duration = Duration::from_secs(60 * 60);
/// The heartbeat is written every this many ticks (a minute).
const ALIVE_EVERY_TICKS: u32 = 4;
/// Not running this long is kept.
pub(super) const NOT_RUNNING_AFTER: Duration = Duration::from_secs(5 * 60);

/// Runs until `stop`: one of the Hub's tasks.
pub(crate) async fn watch(
    record: Arc<Record>,
    runtime: Arc<Runtime>,
    mut stop: tokio_watch::Receiver<bool>,
) {
    // Listen before looking, so nothing falls in between.
    let mut bus = runtime.subscribe_bus();
    let mut alive = record.alive_path().map(Alive::new);
    if let Some(alive) = &alive {
        alive.check(&record, Timestamp::now());
    }
    let mut things = Things::default();
    things.look(
        &watched(&runtime),
        &record,
        &names(&runtime),
        Timestamp::now(),
        Instant::now(),
    );
    let mut states = States::default();
    states.look(
        &runtime.snapshot().devices,
        &record,
        &names(&runtime),
        Timestamp::now(),
    );
    let mut ticks: u32 = 0;
    let mut tick = interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            update = bus.recv() => match update {
                Some(BusRecv::Event(BusEvent::Event(event))) if event.event == EventKind::DoorbellPressed => {
                    if let Some(thing) = thing_of(&runtime, &event.target) {
                        record.ring(thing, Timestamp::now());
                    }
                }
                Some(BusRecv::Event(BusEvent::Availability(change))) => {
                    things.availability(
                        &record,
                        &names(&runtime),
                        &change.device_id,
                        change.online,
                        Timestamp::now(),
                        Instant::now(),
                    );
                }
                Some(BusRecv::Event(BusEvent::State(change))) => {
                    states.observe(&record, &names(&runtime), &change.target, &change.state, Timestamp::now());
                }
                Some(BusRecv::Event(_)) => {}
                Some(BusRecv::Resync) => {
                    tracing::warn!("the activity fell behind the things; some of it may be missing");
                    record.missed(Timestamp::now());
                    things.look(&watched(&runtime), &record, &names(&runtime), Timestamp::now(), Instant::now());
                    states.look(&runtime.snapshot().devices, &record, &names(&runtime), Timestamp::now());
                }
                None => return,
            },
            _ = tick.tick() => {
                let (now, steady) = (Timestamp::now(), Instant::now());
                record.look_at_clock(now, steady.into_std());
                let present = watched(&runtime);
                things.tick(&record, &names(&runtime), &present, now, steady);
                if ticks.is_multiple_of(ALIVE_EVERY_TICKS)
                    && let Some(alive) = &mut alive
                {
                    alive.beat(now).await;
                }
                ticks = ticks.wrapping_add(1);
            }
            _ = stop.changed() => return,
        }
    }
}

/// Whether a thing's not responding is kept: not when every part of it is
/// a light, a plug, a switch or a fan. Those a wall switch turns off
/// (rule 7 keeps wall switches working), so "not responding since 23:10"
/// would be a record of when the household goes to bed, every night, for
/// everyone who may see the list. Whether one answers now is in the
/// snapshot (`online`), as for every thing.
pub(super) fn keeps_history(parts: &[EndpointType]) -> bool {
    !parts
        .iter()
        .all(|part| part.is_plain_on_off() || *part == EndpointType::Fan)
}

/// The things whose not responding is kept, and whether each is online.
fn watched(runtime: &Runtime) -> Vec<(DeviceId, bool)> {
    runtime
        .availability()
        .into_iter()
        .filter(|(_, _, parts)| keeps_history(parts))
        .map(|(device, online, _)| (device, online))
        .collect()
}

/// Names things as the record keeps them.
fn names(runtime: &Runtime) -> impl Fn(&DeviceId, Option<&EndpointId>) -> ActivityThing + '_ {
    |device, endpoint| ActivityThing {
        device: device.clone(),
        endpoint: endpoint.cloned(),
        name: runtime
            .name_of(device, endpoint)
            .and_then(|name| clean_name(&name, MAX_DEVICE_NAME_CHARS))
            .unwrap_or_default(),
    }
}

/// The doorbell that rang, as the record keeps it. `None` when it is no
/// longer in the home.
fn thing_of(runtime: &Runtime, target: &Target) -> Option<ActivityThing> {
    runtime.name_of(target.device(), Some(target.endpoint()))?;
    Some(names(runtime)(target.device(), Some(target.endpoint())))
}

/// What the watcher remembers of one thing.
#[derive(Debug)]
struct Thing {
    /// When the watcher first heard of it.
    heard: (Timestamp, Instant),
    online: bool,
    /// It answered since the watcher first heard of it.
    answered: bool,
    /// When it last stopped answering, if it has not answered since.
    down: Option<(Timestamp, Instant)>,
    /// When it stopped, within the last [`AGAIN_WITHIN`].
    drops: VecDeque<(Timestamp, Instant)>,
}

impl Thing {
    fn new(now: Timestamp, steady: Instant) -> Self {
        Self {
            heard: (now, steady),
            online: false,
            answered: false,
            down: None,
            drops: VecDeque::new(),
        }
    }
}

/// Every thing the watcher follows.
#[derive(Default)]
pub(super) struct Things {
    things: HashMap<DeviceId, Thing>,
    /// The things whose not responding is kept, as of the last look.
    watched: Vec<DeviceId>,
}

impl Things {
    /// Reads every thing's state (at start, and after falling behind).
    pub(super) fn look(
        &mut self,
        present: &[(DeviceId, bool)],
        record: &Record,
        name: &impl Fn(&DeviceId, Option<&EndpointId>) -> ActivityThing,
        now: Timestamp,
        steady: Instant,
    ) {
        self.watched = present.iter().map(|(device, _)| device.clone()).collect();
        for (device, online) in present {
            let known = self.things.contains_key(device);
            let was_online = self.things.get(device).is_some_and(|thing| thing.online);
            // A thing never heard of and not online yet is waiting for its
            // first answer; only what changed is news.
            if (known && was_online != *online) || (!known && *online) {
                self.availability(record, name, device, *online, now, steady);
            }
        }
    }

    /// A thing answered, or stopped answering.
    pub(super) fn availability(
        &mut self,
        record: &Record,
        name: &impl Fn(&DeviceId, Option<&EndpointId>) -> ActivityThing,
        device: &DeviceId,
        online: bool,
        now: Timestamp,
        steady: Instant,
    ) {
        if !self.watched.contains(device) {
            return;
        }
        let thing = self
            .things
            .entry(device.clone())
            .or_insert_with(|| Thing::new(now, steady));
        if online {
            if !thing.online {
                thing.online = true;
                thing.answered = true;
                thing.down = None;
                record.answered(device, now);
            }
            return;
        }
        if !thing.online {
            // Said again, or never answered: nothing new.
            return;
        }
        thing.online = false;
        thing.down = Some((now, steady));
        thing.drops.push_back((now, steady));
        while thing
            .drops
            .front()
            .is_some_and(|(_, at)| steady.duration_since(*at) > AGAIN_WITHIN)
        {
            thing.drops.pop_front();
        }
        if record.not_responding_now(device) || record.stopped_again(device, AGAIN_WITHIN, now) {
            return;
        }
        if thing.drops.len() >= DROPS
            && let Some((first, _)) = thing.drops.front()
        {
            let count = u32::try_from(thing.drops.len()).unwrap_or(u32::MAX);
            record.stopped_responding(name(device, None), *first, count, now);
        }
    }

    /// Every [`TICK`]: what has not answered for long enough, what has
    /// never answered, what left the home.
    pub(super) fn tick(
        &mut self,
        record: &Record,
        name: &impl Fn(&DeviceId, Option<&EndpointId>) -> ActivityThing,
        present: &[(DeviceId, bool)],
        now: Timestamp,
        steady: Instant,
    ) {
        let ids: Vec<DeviceId> = present.iter().map(|(device, _)| device.clone()).collect();
        self.things.retain(|device, _| ids.contains(device));
        record.end_gone(&ids, now);
        self.watched.clone_from(&ids);
        for device in &ids {
            let thing = self
                .things
                .entry(device.clone())
                .or_insert_with(|| Thing::new(now, steady));
            if !thing.answered
                && !thing.online
                && thing.down.is_none()
                && steady.duration_since(thing.heard.1) >= START_GRACE
            {
                // Never answered: counted from when it was first heard of.
                thing.down = Some(thing.heard);
                if !record.not_responding_now(device) {
                    record.stopped_responding(name(device, None), thing.heard.0, 1, now);
                }
            }
        }
        for (device, thing) in &self.things {
            let Some((at, since)) = thing.down else {
                continue;
            };
            let down_for = steady.duration_since(since);
            if record.not_responding_now(device) {
                if down_for >= LONG {
                    record.not_responding_for_long(device);
                }
            } else if down_for >= GRACE {
                let count = u32::try_from(thing.drops.len().max(1)).unwrap_or(u32::MAX);
                let first = thing.drops.front().map_or(at, |(first, _)| *first);
                record.stopped_responding(name(device, None), first, count, now);
            }
        }
    }
}

/// What the watcher remembers of one part's state.
#[derive(Debug, Default)]
struct Part {
    charger: Option<EvChargerStatus>,
    /// This plug-in's charge is already kept.
    charge_kept: bool,
    robot: Option<RobotVacuumStatus>,
}

/// The parts whose state says something about the thing itself.
#[derive(Default)]
pub(super) struct States {
    parts: HashMap<Target, Part>,
}

impl States {
    /// Reads every part's state (at start, and after falling behind).
    pub(super) fn look(
        &mut self,
        devices: &[Device],
        record: &Record,
        name: &impl Fn(&DeviceId, Option<&EndpointId>) -> ActivityThing,
        now: Timestamp,
    ) {
        for device in devices {
            for endpoint in &device.endpoints {
                let target = Target::new(device.id.clone(), endpoint.id.clone());
                let caps = &endpoint.capabilities;
                let states = [
                    caps.battery
                        .as_ref()
                        .and_then(|c| c.state)
                        .map(CapabilityState::Battery),
                    caps.lock
                        .as_ref()
                        .and_then(|c| c.state)
                        .map(CapabilityState::Lock),
                    caps.ev_charger
                        .as_ref()
                        .and_then(|c| c.state.clone())
                        .map(CapabilityState::EvCharger),
                    caps.robot_vacuum
                        .as_ref()
                        .and_then(|c| c.state.clone())
                        .map(CapabilityState::RobotVacuum),
                ];
                for state in states.iter().flatten() {
                    self.observe(record, name, &target, state, now);
                }
            }
        }
    }

    /// A part's new state.
    pub(super) fn observe(
        &mut self,
        record: &Record,
        name: &impl Fn(&DeviceId, Option<&EndpointId>) -> ActivityThing,
        target: &Target,
        state: &CapabilityState,
        now: Timestamp,
    ) {
        let (device, endpoint) = (target.device(), target.endpoint());
        let thing = || name(device, Some(endpoint));
        let needs = |need: Option<ActivityNeed>| match need {
            Some(need) => record.began(
                ActivityKind::NeedsAttention,
                thing(),
                NEEDS_AGAIN,
                now,
                |item| item.needs = Some(need),
            ),
            None => record.ended(ActivityKind::NeedsAttention, device, endpoint, now),
        };
        match state {
            CapabilityState::Battery(battery) if battery.low => {
                record.began(
                    ActivityKind::BatteryLow,
                    thing(),
                    BATTERY_AGAIN,
                    now,
                    |item| item.battery = Some(battery.percent),
                );
            }
            CapabilityState::Battery(_) => {
                record.ended(ActivityKind::BatteryLow, device, endpoint, now);
            }
            CapabilityState::Lock(lock) => match lock.lock_state {
                LockStatus::Jammed => needs(Some(ActivityNeed::Jammed)),
                LockStatus::Locked | LockStatus::Unlocked => needs(None),
                LockStatus::Unknown => {}
            },
            CapabilityState::RobotVacuum(robot) => {
                let part = self.parts.entry(target.clone()).or_default();
                let before = part.robot.replace(robot.status);
                needs((robot.status == RobotVacuumStatus::Error).then_some(ActivityNeed::Error));
                let was_cleaning = matches!(
                    before,
                    Some(RobotVacuumStatus::Cleaning | RobotVacuumStatus::Returning)
                );
                let home = matches!(
                    robot.status,
                    RobotVacuumStatus::Docked | RobotVacuumStatus::Charging
                );
                if was_cleaning && home {
                    record.cleaning_finished(
                        thing(),
                        robot.cleaned_area_m2,
                        robot.cleaning_duration_s,
                        now,
                    );
                }
            }
            CapabilityState::EvCharger(charger) => {
                let part = self.parts.entry(target.clone()).or_default();
                let before = part.charger.replace(charger.status);
                needs((charger.status == EvChargerStatus::Error).then_some(ActivityNeed::Error));
                match charger.status {
                    EvChargerStatus::Disconnected => part.charge_kept = false,
                    // Locked mid-charge is not finished: nobody can charge
                    // until it is unlocked.
                    EvChargerStatus::Connected
                        if before == Some(EvChargerStatus::Charging)
                            && !part.charge_kept
                            && charger.locked != Some(true) =>
                    {
                        part.charge_kept = true;
                        record.charge_finished(thing(), charger.session_energy_wh, now);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// `activity-alive.json`: only a time.
#[derive(Debug, Serialize, Deserialize)]
struct AliveFile {
    alive_at: Timestamp,
}

/// The heartbeat beside the record's file.
pub(super) struct Alive {
    path: PathBuf,
    /// A failed write is logged once, until one succeeds.
    failed: bool,
}

impl Alive {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            failed: false,
        }
    }

    /// At start: how long VESTA was not running, from the last heartbeat.
    pub(super) fn check(&self, record: &Record, now: Timestamp) {
        let Ok(bytes) = std::fs::read(&self.path) else {
            return;
        };
        let Ok(file) = serde_json::from_slice::<AliveFile>(&bytes) else {
            return;
        };
        if now < file.alive_at {
            tracing::warn!(
                "the clock is behind the last time VESTA was running: how long it was off is \
                 not kept"
            );
            return;
        }
        if file
            .alive_at
            .checked_add(NOT_RUNNING_AFTER)
            .is_ok_and(|after| now >= after)
        {
            record.not_running(file.alive_at, now, now);
        }
    }

    /// VESTA is running now.
    pub(super) async fn beat(&mut self, now: Timestamp) {
        let Ok(bytes) = serde_json::to_vec(&AliveFile { alive_at: now }) else {
            return;
        };
        let path = self.path.clone();
        let written = tokio::task::spawn_blocking(move || write_private(&path, &bytes)).await;
        match written {
            Ok(Ok(())) => self.failed = false,
            Ok(Err(err)) if !self.failed => {
                self.failed = true;
                tracing::warn!("could not write the activity's heartbeat ({err})");
            }
            _ => {}
        }
    }
}
