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
//! - **Falling behind the bus** is said ([`Record::missed`]); the things'
//!   states are then read again from the snapshot.
//! - **The clock**: every [`TICK`] the record looks at it
//!   ([`Record::look_at_clock`]).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch as tokio_watch;
use tokio::time::{Instant, MissedTickBehavior, interval};
use vesta_core::{
    ActivityThing, BusEvent, BusRecv, DeviceId, EndpointId, EndpointType, EventKind,
    MAX_DEVICE_NAME_CHARS, Target, Timestamp, clean_name,
};

use super::Record;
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

/// Runs until `stop`: one of the Hub's tasks.
pub(crate) async fn watch(
    record: Arc<Record>,
    runtime: Arc<Runtime>,
    mut stop: tokio_watch::Receiver<bool>,
) {
    // Listen before looking, so nothing falls in between.
    let mut bus = runtime.subscribe_bus();
    let mut things = Things::default();
    things.look(
        &watched(&runtime),
        &record,
        &names(&runtime),
        Timestamp::now(),
        Instant::now(),
    );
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
                Some(BusRecv::Event(_)) => {}
                Some(BusRecv::Resync) => {
                    tracing::warn!("the activity fell behind the things; some of it may be missing");
                    record.missed(Timestamp::now());
                    things.look(&watched(&runtime), &record, &names(&runtime), Timestamp::now(), Instant::now());
                }
                None => return,
            },
            _ = tick.tick() => {
                let (now, steady) = (Timestamp::now(), Instant::now());
                record.look_at_clock(now, steady.into_std());
                let present = watched(&runtime);
                things.tick(&record, &names(&runtime), &present, now, steady);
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
