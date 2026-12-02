//! The home's activity (`docs/architecture/activity.md`): what happened at
//! home, kept by the Hub. One record, one file, one "seen" mark per viewer.
//! Today's notices about phones and invitations (`notices.rs`) are one
//! kind of it, and their two old routes are views of it.
//!
//! | Route (admins and members; guests `403`) | Answer |
//! |---|---|
//! | `GET /api/v1/activity?before=<id>&limit=<n>&kinds=<k1,k2>` | `ActivityPage`, the latest recorded first, what this viewer may see; `404 unknown_item` when `before` is gone or not this viewer's to see (read the list again from the top) |
//! | `GET /api/v1/activity/{id}` | `ActivityItem`, or `404 unknown_item` (also when this viewer may not see it) |
//! | `POST /api/v1/activity/seen` | `SeenActivity` → `204` (no PIN): these items, everything up to one, or everything |
//!
//! The WebSocket's `activity` message (`ws.rs`) says what was added or
//! changed, to every session that may see it, as that viewer sees it.
//!
//! - **What is kept** (step 2 of the design's plan): a ring (`ring`, a ring
//!   within a minute of the last counting on the same item), a thing that
//!   stopped responding (`not_responding`, one item per episode, counted,
//!   [`watch`]; never for a thing made only of lights, plugs, switches and
//!   fans, which a wall switch turns off: that would be a record of when
//!   the household goes to bed), today's notices (`notice`), and the Hub
//!   falling behind the things (`activity_missed`). Never lights,
//!   switches, blinds, presence, readings or doors opened by hand.
//! - **Who sees what** ([`Audience`]): admins everything; members all but
//!   the notices; guests nothing; the panel (and `ApiAuth::Disabled`) the
//!   last 24 hours, anything still going on, and every notice it has not
//!   seen.
//! - **A "seen" mark per viewer**: the panel, and each phone by its id. A
//!   viewer is whoever the request comes from, never something the request
//!   says (as for the notices): marking on one never clears another.
//! - **30 days** ([`KEEP_FOR`]); **2,000 items** ([`MAX_ITEMS`]); each
//!   source its own share (one kind of one thing [`THING_SHARE`], the
//!   link's notices [`LINK_SHARE`], the Hub's own [`HUB_SHARE`]): past it
//!   only that source's oldest go, and past the 2,000 the largest source's
//!   oldest. Kept kinds (who was let in, a first use from away,
//!   invitations lost, notices or activity missed) are never pushed out by
//!   others, and not removed for their age while the panel has not marked
//!   them (a mark on the panel covers only what it showed), up to
//!   [`KEPT_AT_MOST`].
//! - **The clock**: listed in the order recorded (a clock that is behind
//!   cannot bury a new ring; paging is exact), each with when it happened
//!   by the clock. Every 15 seconds the watcher
//!   ([`watch`]) compares the wall clock with the steady one
//!   ([`Record::look_at_clock`]); after a jump ahead of more than a day,
//!   nothing is removed for its age for a day, and in between two looks
//!   nothing is removed for its age if the clock moved more than a day
//!   further than the steady one since the last: a clock set wrong cannot
//!   empty the record. At start the clock is compared with when the file
//!   was written: a Hub that was off, or asleep, for more than a day holds
//!   the same way (harmless: removal by age waits a day).
//! - **Kept in `activity.json`** beside `notices.json` (`0600`, written
//!   atomically, compact, off the path that records): within
//!   [`WRITE_EVERY`] of something added, marked or removed, within
//!   [`WRITE_LAZILY`] of a count or an end (a doorbell held down, a thing
//!   that comes and goes, writes once a minute at most). In memory without
//!   a folder. A file this version cannot read is set aside as
//!   `activity.json.damaged` (removed after 30 days); a temporary copy a
//!   power cut left behind is removed at start.

mod watch;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Extension, Path as UrlPath, RawQuery, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router, middleware};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch as tokio_watch};
use vesta_core::{
    ActivityChange, ActivityCharge, ActivityCleaning, ActivityItem, ActivityKind, ActivityNeed,
    ActivityNotice, ActivityPage, ActivityThing, ActivityUpdate, ActivityWeight, DeviceId,
    EndpointId, Notice, NoticeList, PairingAlertKind, Percent, SeenActivity, Timestamp,
};

use crate::auth::{Identity, IdentityKind, Role};
use crate::dashboard::{error, write_private};
use crate::phones::body;

pub(crate) use watch::watch;

/// The file, beside `notices.json` in the home's folder.
pub const ACTIVITY_FILE: &str = "activity.json";
/// The last time VESTA was running, beside it: only a time.
pub const ALIVE_FILE: &str = "activity-alive.json";
/// Version of `activity.json`.
const SCHEMA_VERSION: u32 = 1;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long an item is kept, whatever anyone marks.
pub(crate) const KEEP_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Most items kept in all.
pub(crate) const MAX_ITEMS: usize = 2_000;
/// Most items about one thing: a doorbell that rings ten times a day for
/// 30 days.
pub(crate) const THING_SHARE: usize = 300;
/// Most of the link's notices: `notices.rs`' cap before the record.
pub(crate) const LINK_SHARE: usize = 500;
/// Most of the Hub's own (missed, and later not running, deleted).
pub(crate) const HUB_SHARE: usize = 100;
/// Kept kinds the panel has not marked stay at most this long.
pub(crate) const KEPT_AT_MOST: Duration = Duration::from_secs(90 * 24 * 60 * 60);
/// What the panel shows with nobody signed in.
const PANEL_SHOWS: Duration = DAY;
/// A ring this close to the last one counts on the same item.
const RING_AGAIN_WITHIN: Duration = Duration::from_secs(60);
/// The file is written at most this often.
pub(crate) const WRITE_EVERY: Duration = Duration::from_secs(2);
/// A count or an end alone waits at most this long to be written.
pub(crate) const WRITE_LAZILY: Duration = Duration::from_secs(60);
/// The clock moved ahead by more than this since the record last looked:
/// it jumped.
const JUMP: Duration = DAY;
/// Nothing is removed for its age for this long after the clock jumped.
pub(crate) const HOLD_AFTER_JUMP: Duration = DAY;
/// The clock going back by more than this is logged.
const BACK: Duration = Duration::from_secs(60);
/// Items on one page.
const DEFAULT_PAGE: usize = 50;
const MAX_PAGE: usize = 100;
/// Most ids in one `POST /api/v1/activity/seen`.
const MAX_SEEN_IDS: usize = MAX_ITEMS;
/// Changes a WebSocket session may fall behind before it is told to
/// reload.
const UPDATES_BUFFERED: usize = 256;

/// Who looks: the panel, or a phone. The same as the notices have always
/// had, so their marks carry over.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "viewer", rename_all = "snake_case")]
pub(crate) enum Viewer {
    Panel,
    Phone { id: String },
}

impl Viewer {
    pub(crate) fn of(identity: &Identity) -> Self {
        match &identity.kind {
            IdentityKind::Phone { id, .. } => Self::Phone { id: id.clone() },
            IdentityKind::LocalPanel | IdentityKind::Dev => Self::Panel,
        }
    }
}

/// What a viewer may see ([`Record`]'s module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Audience {
    /// An admin's phone: everything.
    Admin,
    /// A phone of someone who lives here: all but the notices about
    /// running the home.
    Member,
    /// The panel, with nobody signed in: the last 24 hours, what is still
    /// going on, and every notice it has not seen.
    Panel,
}

impl Audience {
    /// `None`: a guest, who sees nothing from the record.
    pub(crate) fn of(identity: &Identity, role: Role) -> Option<Self> {
        match identity.kind {
            IdentityKind::LocalPanel | IdentityKind::Dev => Some(Self::Panel),
            IdentityKind::Phone { .. } => match role {
                Role::Admin => Some(Self::Admin),
                Role::Member => Some(Self::Member),
                Role::Guest => None,
            },
        }
    }
}

/// One item as it is kept.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stored {
    /// The order it was recorded in.
    seq: u64,
    id: String,
    kind: ActivityKind,
    weight: ActivityWeight,
    at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    until: Option<Timestamp>,
    #[serde(default = "once", skip_serializing_if = "is_once")]
    count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thing: Option<ActivityThing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notice: Option<ActivityNotice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    battery: Option<Percent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    needs: Option<ActivityNeed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    charge: Option<ActivityCharge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cleaning: Option<ActivityCleaning>,
    /// Viewers that marked this one item (not through [`SeenThrough`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    seen_by: Vec<Viewer>,
}

fn once() -> u32 {
    1
}

// `serde`'s `skip_serializing_if` passes a reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_once(count: &u32) -> bool {
    *count == 1
}

/// Where an item comes from, for the shares.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Source {
    /// One kind of one thing: a doorbell's rings never push out its not
    /// responding, nor another thing's.
    Thing(DeviceId, ActivityKind),
    Link,
    Hub,
}

impl Source {
    fn share(&self) -> usize {
        match self {
            Self::Thing(..) => THING_SHARE,
            Self::Link => LINK_SHARE,
            Self::Hub => HUB_SHARE,
        }
    }
}

impl Stored {
    fn source(&self) -> Source {
        match (self.kind, &self.thing) {
            (ActivityKind::Notice, _) => Source::Link,
            (_, Some(thing)) => Source::Thing(thing.device.clone(), self.kind),
            _ => Source::Hub,
        }
    }

    /// Never pushed out by others; not removed for its age while the panel
    /// has not marked it, up to [`KEPT_AT_MOST`]. Each happens at most once
    /// per event the household must see.
    fn kept(&self) -> bool {
        match self.kind {
            ActivityKind::ActivityMissed | ActivityKind::NotRunning => true,
            ActivityKind::Notice => self.notice.as_ref().is_some_and(|notice| {
                matches!(
                    notice.kind,
                    PairingAlertKind::InvitationLetIn
                        | PairingAlertKind::UsedAway
                        | PairingAlertKind::InvitationsLost
                        | PairingAlertKind::NoticesMissed
                )
            }),
            ActivityKind::Ring
            | ActivityKind::NotResponding
            | ActivityKind::BatteryLow
            | ActivityKind::NeedsAttention
            | ActivityKind::ChargeFinished
            | ActivityKind::CleaningFinished => false,
        }
    }

    /// Something still going on: a thing that has not answered again, a
    /// battery still low, a thing that still needs help.
    fn ongoing(&self) -> bool {
        lasts(self.kind) && self.until.is_none()
    }

    /// About this part of a thing.
    fn about_part(&self, device: &DeviceId, endpoint: &EndpointId) -> bool {
        self.thing.as_ref().is_some_and(|thing| {
            &thing.device == device && thing.endpoint.as_ref() == Some(endpoint)
        })
    }

    /// When it last happened.
    fn last(&self) -> Timestamp {
        self.until.unwrap_or(self.at)
    }

    fn about(&self, device: &DeviceId) -> bool {
        self.thing
            .as_ref()
            .is_some_and(|thing| &thing.device == device)
    }

    fn view(&self, seen: bool) -> ActivityItem {
        ActivityItem {
            id: self.id.clone(),
            kind: self.kind,
            weight: self.weight,
            at: self.at,
            until: self.until,
            count: (self.count != 1).then_some(self.count),
            thing: self.thing.clone(),
            notice: self.notice.clone(),
            battery: self.battery,
            needs: self.needs,
            charge: self.charge,
            cleaning: self.cleaning,
            seen,
        }
    }
}

/// Kinds that go on until something ends them (`until`).
const fn lasts(kind: ActivityKind) -> bool {
    matches!(
        kind,
        ActivityKind::NotResponding | ActivityKind::BatteryLow | ActivityKind::NeedsAttention
    )
}

/// "Everything up to this one is seen" for one viewer.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SeenThrough {
    #[serde(flatten)]
    viewer: Viewer,
    through: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct ActivityFile<T> {
    schema_version: u32,
    /// When it was written: at start, the clock is compared with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_at: Option<Timestamp>,
    next_seq: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    seen_through: Vec<SeenThrough>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hold_until: Option<Timestamp>,
    items: Vec<T>,
}

/// A notice kept by an earlier version (`notices.json`), moved into the
/// record by [`Record::take_notices`].
pub(crate) struct OldNotice {
    pub(crate) id: String,
    pub(crate) at: Timestamp,
    pub(crate) notice: ActivityNotice,
    pub(crate) seen_by: Vec<Viewer>,
}

#[derive(Default)]
struct Inner {
    path: Option<PathBuf>,
    /// `notices.json`, moved into the record: removed once the record is
    /// written.
    moved_from: Option<PathBuf>,
    /// The next item's `seq` (the first is 1).
    next_seq: u64,
    seen_through: Vec<SeenThrough>,
    /// Nothing is removed for its age before this.
    hold_until: Option<Timestamp>,
    /// The watcher's last look at both clocks.
    looked: Option<(Timestamp, Instant)>,
    /// In the order recorded (`seq`).
    items: Vec<Stored>,
}

impl Inner {
    fn through(&self, viewer: &Viewer) -> u64 {
        self.seen_through
            .iter()
            .find(|seen| &seen.viewer == viewer)
            .map_or(0, |seen| seen.through)
    }

    fn is_seen(&self, item: &Stored, viewer: &Viewer) -> bool {
        item.seq <= self.through(viewer) || item.seen_by.contains(viewer)
    }

    fn visible(&self, item: &Stored, audience: Audience, now: Timestamp) -> bool {
        match audience {
            Audience::Admin => true,
            Audience::Member => !item.kind.about_running_the_home(),
            Audience::Panel => {
                item.ongoing()
                    || now
                        .checked_sub(PANEL_SHOWS)
                        .is_ok_and(|since| item.last() >= since)
                    || (item.kind.about_running_the_home() && !self.is_seen(item, &Viewer::Panel))
            }
        }
    }

    fn unseen(&self, viewer: &Viewer, audience: Audience, now: Timestamp) -> u32 {
        let count = self
            .items
            .iter()
            .filter(|item| {
                item.weight >= ActivityWeight::WorthKnowing
                    && self.visible(item, audience, now)
                    && !self.is_seen(item, viewer)
            })
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    /// Everything up to `through` is seen by `viewer`. A kept kind the
    /// panel marks keeps a mark of its own, and only when the panel showed
    /// it: a mark on what it did not show never lifts its protection.
    fn mark_through(&mut self, viewer: &Viewer, audience: Audience, through: u64, now: Timestamp) {
        // What it showed, before its mark moves: a kept notice it has not
        // seen is shown at any age, and is no longer once marked.
        let shown: Vec<bool> = self
            .items
            .iter()
            .map(|item| self.visible(item, audience, now))
            .collect();
        match self
            .seen_through
            .iter_mut()
            .find(|seen| &seen.viewer == viewer)
        {
            Some(seen) => seen.through = through,
            None => self.seen_through.push(SeenThrough {
                viewer: viewer.clone(),
                through,
            }),
        }
        for (item, shown) in self.items.iter_mut().zip(shown) {
            if item.seq > through {
                continue;
            }
            if viewer == &Viewer::Panel && item.kept() {
                if shown && !item.seen_by.contains(viewer) {
                    item.seen_by.push(viewer.clone());
                }
            } else {
                // Covered by `through`.
                item.seen_by.retain(|other| other != viewer);
            }
        }
    }

    fn by_seq(&self, seq: u64) -> Option<&Stored> {
        self.items.iter().find(|item| item.seq == seq)
    }

    fn take_seq(&mut self) -> u64 {
        let seq = self.next_seq.max(1);
        self.next_seq = seq + 1;
        seq
    }

    /// Puts `item` in its place by `seq`.
    fn insert(&mut self, item: Stored) {
        let at = self.items.partition_point(|other| other.seq <= item.seq);
        self.items.insert(at, item);
    }

    /// The newest item (by `seq`) that `matches`.
    fn latest_mut(&mut self, matches: impl Fn(&Stored) -> bool) -> Option<&mut Stored> {
        self.items
            .iter_mut()
            .filter(|item| matches(item))
            .max_by_key(|item| item.seq)
    }

    /// Holds removal by age until `until`, unless it is held longer
    /// already. Whether the hold changed.
    fn hold(&mut self, until: Timestamp) -> bool {
        if self.hold_until.is_some_and(|held| held >= until) {
            return false;
        }
        self.hold_until = Some(until);
        true
    }

    /// A hold never ends more than [`HOLD_AFTER_JUMP`] after `now`: a
    /// clock that jumped ahead (to 2036) and was put right holds removal
    /// for a day, not for ten years. Whether the hold changed.
    fn bound_hold(&mut self, now: Timestamp) -> bool {
        let Ok(most) = now.checked_add(HOLD_AFTER_JUMP) else {
            return false;
        };
        if self.hold_until.is_some_and(|held| held > most) {
            self.hold_until = Some(most);
            return true;
        }
        false
    }

    /// Whether removal by age waits: held, or the clock moved more than
    /// [`JUMP`] further than the steady one since the watcher's last look
    /// (it will hold at its next).
    fn age_waits(&self, now: Timestamp) -> bool {
        self.hold_until.is_some_and(|until| now < until)
            || self
                .looked
                .is_some_and(|(wall, steady)| drift(wall, steady, now, Instant::now()) > JUMP_MS)
    }

    /// Drops what is too old (unless the clock jumped), then, past each
    /// source's share, that source's oldest that are not kept, then, past
    /// [`MAX_ITEMS`], the largest thing's. Who could see what went.
    fn prune(&mut self, now: Timestamp) -> Removed {
        let mut removed = Removed::default();
        let mut items = std::mem::take(&mut self.items);
        if !self.age_waits(now)
            && let (Ok(oldest), Ok(kept_since)) =
                (now.checked_sub(KEEP_FOR), now.checked_sub(KEPT_AT_MOST))
        {
            items.retain(|item| {
                let stays = item.ongoing()
                    || item.last() >= oldest
                    || (item.kept()
                        && !item.seen_by.contains(&Viewer::Panel)
                        && item.last() >= kept_since);
                if !stays {
                    removed.add(self, item, now);
                }
                stays
            });
        }
        let mut counts: HashMap<Source, usize> = HashMap::new();
        for item in &items {
            *counts.entry(item.source()).or_default() += 1;
        }
        for (source, count) in &mut counts {
            while *count > source.share() {
                let at = oldest_of(&items, source);
                removed.add(self, &items[at], now);
                items.remove(at);
                *count -= 1;
            }
        }
        // Past it, only things give way: the link's and the Hub's own
        // shares (600 in all) are never cut, so a notice is never pushed
        // out by things.
        while items.len() > MAX_ITEMS {
            let Some(source) = counts
                .iter()
                .filter(|(source, _)| matches!(source, Source::Thing(..)))
                .max_by_key(|(_, count)| **count)
                .map(|(source, _)| source.clone())
            else {
                break;
            };
            let at = oldest_of(&items, &source);
            removed.add(self, &items[at], now);
            items.remove(at);
            if let Some(count) = counts.get_mut(&source) {
                *count -= 1;
            }
        }
        self.items = items;
        removed
    }
}

/// The oldest item of `source` that is not kept, or its oldest. `items`
/// holds at least one of `source`.
fn oldest_of(items: &[Stored], source: &Source) -> usize {
    items
        .iter()
        .position(|item| &item.source() == source && !item.kept())
        .or_else(|| items.iter().position(|item| &item.source() == source))
        .unwrap_or(0)
}

/// What pruning removed, by who could have seen it: only they are told to
/// read the list again (a member never learns that a notice went).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Removed {
    any: bool,
    member: bool,
    panel: bool,
}

impl Removed {
    fn add(&mut self, inner: &Inner, item: &Stored, now: Timestamp) {
        self.any = true;
        self.member |= inner.visible(item, Audience::Member, now);
        self.panel |= inner.visible(item, Audience::Panel, now);
    }

    /// A session that fell behind: it reads the list again, whoever it is.
    pub(crate) const LAGGED: Self = Self {
        any: true,
        member: true,
        panel: true,
    };

    fn told(self, audience: Audience) -> bool {
        match audience {
            Audience::Admin => self.any,
            Audience::Member => self.member,
            Audience::Panel => self.panel,
        }
    }
}

/// What a WebSocket session hears from the record, by `seq`: it renders
/// the item for its own viewer when it sends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Update {
    Added(u64),
    Changed(u64),
    /// This viewer's marks changed.
    Seen(Viewer),
    /// Items went in a way a list cannot patch: told only to those who
    /// could see one of them.
    Reload(Removed),
}

/// What `GET /api/v1/activity` asks for.
#[derive(Debug, Clone, Default)]
pub(crate) struct PageQuery {
    pub(crate) before: Option<String>,
    pub(crate) limit: Option<usize>,
    /// `None`: every kind.
    pub(crate) kinds: Option<Vec<ActivityKind>>,
}

/// What `POST /api/v1/activity/seen` marks.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Marks<'a> {
    /// These items.
    Ids(&'a [String]),
    /// Everything recorded up to this item, as the screen showed it: what
    /// came after it stays new.
    Through(&'a str),
    /// Everything recorded so far.
    All,
}

/// The home's activity: kept in memory at once, written to its file by
/// [`Record::keep_saving`], off the path that records.
pub(crate) struct Record {
    inner: Mutex<Inner>,
    /// Counts up with every change, for the writer.
    changes: tokio_watch::Sender<u64>,
    /// Counts up with every change that is written soon.
    urgent: tokio_watch::Sender<u64>,
    /// For WebSocket sessions.
    updates: broadcast::Sender<Update>,
}

impl Default for Record {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner {
                next_seq: 1,
                ..Inner::default()
            }),
            changes: tokio_watch::channel(0).0,
            urgent: tokio_watch::channel(0).0,
            updates: broadcast::channel(UPDATES_BUFFERED).0,
        }
    }
}

impl Record {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells the writer and the sessions. A count or an end alone
    /// ([`Update::Changed`]) is written within [`WRITE_LAZILY`]; anything
    /// else within [`WRITE_EVERY`].
    fn changed(&self, update: Option<Update>) {
        self.changes.send_modify(|n| *n = n.wrapping_add(1));
        if !matches!(update, Some(Update::Changed(_))) {
            self.urgent.send_modify(|n| *n = n.wrapping_add(1));
        }
        if let Some(update) = update {
            // Nobody listening is not an error.
            let _ = self.updates.send(update);
        }
    }

    /// What WebSocket sessions listen to.
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Update> {
        self.updates.subscribe()
    }

    /// Keeps the record in `path` from now on, starting from what it
    /// holds. A file this version cannot read is set aside as
    /// `activity.json.damaged` (never silently lost) and the record starts
    /// empty; one that cannot be read at all (permissions, a disk error)
    /// is left alone, and the record is kept in memory only. An item of a
    /// kind this version does not know (written by a newer one) is
    /// skipped.
    pub(crate) fn load(&self, path: PathBuf) {
        sweep(&path);
        let (file, path) = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<ActivityFile<serde_json::Value>>(&bytes) {
                Ok(file) if file.schema_version <= SCHEMA_VERSION => (Some(file), Some(path)),
                _ => {
                    tracing::warn!(
                        "{ACTIVITY_FILE} could not be read: set aside, starting a new record"
                    );
                    let _ = std::fs::rename(&path, path.with_extension("json.damaged"));
                    (None, Some(path))
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (None, Some(path)),
            Err(err) => {
                tracing::warn!(
                    "could not read {ACTIVITY_FILE} ({err}): it is left as it is, and the \
                     activity is kept in memory only until the hub starts again"
                );
                (None, None)
            }
        };
        let mut inner = self.lock();
        inner.path = path;
        if let Some(file) = file {
            let read = file.items.len();
            let mut items: Vec<Stored> = file
                .items
                .into_iter()
                .filter_map(|item| serde_json::from_value(item).ok())
                .collect();
            if items.len() != read {
                tracing::warn!(
                    skipped = read - items.len(),
                    "{ACTIVITY_FILE}: items this version cannot read were skipped"
                );
            }
            items.sort_by_key(|item| item.seq);
            let highest = items.iter().map(|item| item.seq).max().unwrap_or(0);
            inner.next_seq = file.next_seq.max(highest + 1).max(1);
            inner.seen_through = file.seen_through;
            inner.hold_until = file.hold_until;
            inner.items = items;
            let now = Timestamp::now();
            inner.bound_hold(now);
            // Off (or the clock set wrong) for more than a day since it was
            // written: removal by age waits a day.
            if let Some(saved) = file.saved_at
                && saved.checked_add(JUMP).is_ok_and(|jump| now > jump)
                && let Ok(until) = now.checked_add(HOLD_AFTER_JUMP)
            {
                tracing::warn!(
                    "{ACTIVITY_FILE} was written more than a day ago: nothing in it is removed \
                     for its age for a day"
                );
                inner.hold(until);
            }
        }
    }

    /// Moves notices an earlier version kept (`from`, `notices.json`) into
    /// the record, by id (one already here is not added twice), with their
    /// times, who did them and their marks. `from` is removed once the
    /// record is written.
    pub(crate) fn take_notices(&self, notices: Vec<OldNotice>, from: PathBuf, now: Timestamp) {
        {
            let mut inner = self.lock();
            for old in notices {
                if inner.items.iter().any(|item| item.id == old.id) {
                    continue;
                }
                let seq = inner.take_seq();
                inner.insert(Stored {
                    seq,
                    id: old.id,
                    kind: ActivityKind::Notice,
                    weight: ActivityWeight::WorthKnowing,
                    at: old.at,
                    until: None,
                    count: 1,
                    thing: None,
                    notice: Some(old.notice),
                    battery: None,
                    needs: None,
                    charge: None,
                    cleaning: None,
                    seen_by: old.seen_by,
                });
            }
            inner.moved_from = Some(from);
            // The first start of this version has no earlier look at the
            // clock: what was let in is not removed for its age for a day,
            // in case the clock starts ahead.
            if let Ok(until) = now.checked_add(HOLD_AFTER_JUMP) {
                inner.hold(until);
            }
            inner.prune(now);
        }
        self.changed(None);
    }

    /// Writes the record whenever it changes, until `stop` says the Hub
    /// is going; then once more. Something added, marked or removed is
    /// written within [`WRITE_EVERY`]; a count or an end alone waits up to
    /// [`WRITE_LAZILY`] for company. Runs as one of the Hub's tasks.
    pub(crate) async fn keep_saving(self: Arc<Self>, mut stop: tokio_watch::Receiver<bool>) {
        let mut changes = self.changes.subscribe();
        let mut urgent = self.urgent.subscribe();
        loop {
            tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                _ = stop.changed() => {
                    self.save_now();
                    return;
                }
            }
            if !urgent.has_changed().unwrap_or(true) {
                tokio::select! {
                    () = tokio::time::sleep(WRITE_LAZILY) => {}
                    _ = urgent.changed() => {}
                    _ = stop.changed() => {
                        self.save_now();
                        return;
                    }
                }
            }
            changes.borrow_and_update();
            urgent.borrow_and_update();
            let record = Arc::clone(&self);
            let _ = tokio::task::spawn_blocking(move || record.save_now()).await;
            tokio::select! {
                () = tokio::time::sleep(WRITE_EVERY) => {}
                _ = stop.changed() => {
                    self.save_now();
                    return;
                }
            }
        }
    }

    /// Writes the record now, when there is a file. A failed write is
    /// logged; the record in memory stays as it is and is written with the
    /// next change. Once written, a `notices.json` it was moved from is
    /// removed.
    pub(crate) fn save_now(&self) {
        let (path, moved_from, bytes) = {
            let inner = self.lock();
            let Some(path) = inner.path.clone() else {
                return;
            };
            let file = ActivityFile {
                schema_version: SCHEMA_VERSION,
                saved_at: Some(Timestamp::now()),
                next_seq: inner.next_seq,
                seen_through: inner.seen_through.clone(),
                hold_until: inner.hold_until,
                items: inner.items.clone(),
            };
            (path, inner.moved_from.clone(), serde_json::to_vec(&file))
        };
        let written = bytes
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_private(&path, &bytes));
        if let Err(err) = written {
            tracing::warn!("could not save {}: {err}", file_name(&path));
            return;
        }
        if let Some(from) = moved_from {
            match std::fs::remove_file(&from) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    tracing::warn!("could not remove {} ({err})", file_name(&from));
                    return;
                }
            }
            let mut inner = self.lock();
            if inner.moved_from.as_ref() == Some(&from) {
                inner.moved_from = None;
            }
        }
    }

    /// Adds an item; prunes. Its `seq`.
    fn add(&self, mut item: Stored, now: Timestamp) -> Option<u64> {
        let Some(id) = item_id() else {
            tracing::warn!(kind = item.kind.as_str(), "could not make an id; not kept");
            return None;
        };
        let seq = {
            let mut inner = self.lock();
            let seq = inner.take_seq();
            item.seq = seq;
            item.id = id;
            inner.insert(item);
            (seq, inner.prune(now))
        };
        let (seq, removed) = seq;
        self.changed(Some(Update::Added(seq)));
        if removed.any {
            self.changed(Some(Update::Reload(removed)));
        }
        Some(seq)
    }

    fn new_item(kind: ActivityKind, weight: ActivityWeight, at: Timestamp) -> Stored {
        Stored {
            seq: 0,
            id: String::new(),
            kind,
            weight,
            at,
            until: None,
            count: 1,
            thing: None,
            notice: None,
            battery: None,
            needs: None,
            charge: None,
            cleaning: None,
            seen_by: Vec::new(),
        }
    }

    /// Changes the newest item that `matches` with `change`; whether there
    /// was one.
    fn change(&self, matches: impl Fn(&Stored) -> bool, change: impl FnOnce(&mut Stored)) -> bool {
        let seq = {
            let mut inner = self.lock();
            let Some(item) = inner.latest_mut(matches) else {
                return false;
            };
            change(item);
            item.seq
        };
        self.changed(Some(Update::Changed(seq)));
        true
    }

    /// One of today's notices.
    pub(crate) fn notice(&self, notice: ActivityNotice, now: Timestamp) {
        let mut item = Self::new_item(ActivityKind::Notice, ActivityWeight::WorthKnowing, now);
        item.notice = Some(notice);
        self.add(item, now);
    }

    /// A notice of `kind`, unless the newest notice already is one that
    /// nobody has seen ("said once until someone has seen it").
    pub(crate) fn notice_once(&self, kind: PairingAlertKind, now: Timestamp) {
        let already = {
            let inner = self.lock();
            inner
                .items
                .iter()
                .filter(|item| item.kind == ActivityKind::Notice)
                .max_by_key(|item| item.seq)
                .is_some_and(|last| {
                    last.notice
                        .as_ref()
                        .is_some_and(|notice| notice.kind == kind)
                        && last.seen_by.is_empty()
                        && inner
                            .seen_through
                            .iter()
                            .all(|seen| seen.through < last.seq)
                })
        };
        if !already {
            self.notice(
                ActivityNotice {
                    kind,
                    invitation: None,
                    phone: None,
                    by: None,
                },
                now,
            );
        }
    }

    /// The Hub fell behind the things: said once until someone has seen
    /// it.
    pub(crate) fn missed(&self, now: Timestamp) {
        let already = {
            let inner = self.lock();
            inner
                .items
                .iter()
                .filter(|item| item.kind == ActivityKind::ActivityMissed)
                .max_by_key(|item| item.seq)
                .is_some_and(|last| {
                    last.seen_by.is_empty()
                        && inner
                            .seen_through
                            .iter()
                            .all(|seen| seen.through < last.seq)
                })
        };
        if !already {
            self.add(
                Self::new_item(
                    ActivityKind::ActivityMissed,
                    ActivityWeight::WorthKnowing,
                    now,
                ),
                now,
            );
        }
    }

    /// A doorbell rang. Within a minute of its last ring, the same item
    /// counts it.
    pub(crate) fn ring(&self, thing: ActivityThing, now: Timestamp) {
        let again = |item: &Stored| {
            item.kind == ActivityKind::Ring
                && item.thing.as_ref().is_some_and(|kept| {
                    kept.device == thing.device && kept.endpoint == thing.endpoint
                })
                && within(item.last(), now, RING_AGAIN_WITHIN)
        };
        let counted = self.change(again, |item| {
            item.count = item.count.saturating_add(1);
            item.until = Some(now);
        });
        if !counted {
            let mut item = Self::new_item(ActivityKind::Ring, ActivityWeight::Now, now);
            item.thing = Some(thing);
            self.add(item, now);
        }
    }

    /// Whether `device` has a `not_responding` item still going on.
    pub(crate) fn not_responding_now(&self, device: &DeviceId) -> bool {
        self.lock().items.iter().any(|item| {
            item.kind == ActivityKind::NotResponding && item.ongoing() && item.about(device)
        })
    }

    /// `device` stopped again within `within` of answering: its last
    /// `not_responding` item counts it and is going on again. Whether
    /// there was one.
    pub(crate) fn stopped_again(
        &self,
        device: &DeviceId,
        within: Duration,
        now: Timestamp,
    ) -> bool {
        let recent = |item: &Stored| {
            item.kind == ActivityKind::NotResponding
                && item.about(device)
                && item
                    .until
                    .is_some_and(|until| self::within(until, now, within))
        };
        // Only the newest of its items may go on again.
        let newest = {
            let inner = self.lock();
            inner
                .items
                .iter()
                .filter(|item| item.kind == ActivityKind::NotResponding && item.about(device))
                .max_by_key(|item| item.seq)
                .is_some_and(recent)
        };
        newest
            && self.change(
                |item| item.kind == ActivityKind::NotResponding && item.about(device),
                |item| {
                    item.count = item.count.saturating_add(1);
                    item.until = None;
                },
            )
    }

    /// `thing` has not been responding since `at`, after stopping `count`
    /// times.
    pub(crate) fn stopped_responding(
        &self,
        thing: ActivityThing,
        at: Timestamp,
        count: u32,
        now: Timestamp,
    ) {
        let mut item = Self::new_item(ActivityKind::NotResponding, ActivityWeight::Recorded, at);
        item.thing = Some(thing);
        item.count = count.max(1);
        self.add(item, now);
    }

    /// `device` answered again: its `not_responding` going on ends now.
    pub(crate) fn answered(&self, device: &DeviceId, now: Timestamp) {
        self.change(
            |item| item.kind == ActivityKind::NotResponding && item.ongoing() && item.about(device),
            |item| item.until = Some(now),
        );
    }

    /// `device` has not answered for long: its item going on becomes worth
    /// knowing (a weight rises, never falls).
    pub(crate) fn not_responding_for_long(&self, device: &DeviceId) {
        let rising = |item: &Stored| {
            item.kind == ActivityKind::NotResponding
                && item.ongoing()
                && item.about(device)
                && item.weight < ActivityWeight::WorthKnowing
        };
        self.change(rising, |item| item.weight = ActivityWeight::WorthKnowing);
    }

    /// Ends the items going on about things no longer in the home.
    pub(crate) fn end_gone(&self, present: &[DeviceId], now: Timestamp) {
        let gone: Vec<DeviceId> = self
            .lock()
            .items
            .iter()
            .filter(|item| item.ongoing())
            .filter_map(|item| item.thing.as_ref().map(|thing| thing.device.clone()))
            .filter(|device| !present.contains(device))
            .collect();
        for device in gone {
            while self.change(
                |item| item.ongoing() && item.about(&device),
                |item| item.until = Some(now),
            ) {}
        }
    }

    /// Something that lasts began on a part of a thing (a battery low, a
    /// lock jammed): a new item, unless one is still going on; within
    /// `again_within` of the last one ending, that one counts it and goes
    /// on again.
    fn began(
        &self,
        kind: ActivityKind,
        thing: ActivityThing,
        again_within: Duration,
        now: Timestamp,
        fill: impl FnOnce(&mut Stored),
    ) {
        let Some(endpoint) = thing.endpoint.clone() else {
            return;
        };
        let device = thing.device.clone();
        let mine = |item: &Stored| item.kind == kind && item.about_part(&device, &endpoint);
        let (going_on, recent) = {
            let inner = self.lock();
            let newest = inner
                .items
                .iter()
                .filter(|item| mine(item))
                .max_by_key(|item| item.seq);
            (
                newest.is_some_and(Stored::ongoing),
                newest.is_some_and(|item| {
                    item.until
                        .is_some_and(|until| within(until, now, again_within))
                }),
            )
        };
        if going_on {
            return;
        }
        if recent {
            self.change(mine, |item| {
                item.count = item.count.saturating_add(1);
                item.until = None;
            });
            return;
        }
        let mut item = Self::new_item(kind, ActivityWeight::WorthKnowing, now);
        item.thing = Some(thing);
        fill(&mut item);
        self.add(item, now);
    }

    /// Something that lasts ended on a part of a thing.
    fn ended(&self, kind: ActivityKind, device: &DeviceId, endpoint: &EndpointId, now: Timestamp) {
        self.change(
            |item| item.kind == kind && item.ongoing() && item.about_part(device, endpoint),
            |item| item.until = Some(now),
        );
    }

    /// The car finished charging: its energy in whole kWh, its time to the
    /// hour (with the energy, the minute would say when it was plugged in).
    fn charge_finished(&self, thing: ActivityThing, energy_wh: f64, now: Timestamp) {
        let hour = Timestamp::from_second(now.as_second() - now.as_second().rem_euclid(3600))
            .unwrap_or(now);
        let mut item = Self::new_item(ActivityKind::ChargeFinished, ActivityWeight::Recorded, hour);
        item.thing = Some(thing);
        item.charge = Some(ActivityCharge {
            energy_kwh: whole(energy_wh / 1000.0),
        });
        self.add(item, now);
    }

    /// The robot finished cleaning.
    fn cleaning_finished(
        &self,
        thing: ActivityThing,
        area_m2: Option<f64>,
        duration_s: Option<u64>,
        now: Timestamp,
    ) {
        let mut item = Self::new_item(
            ActivityKind::CleaningFinished,
            ActivityWeight::Recorded,
            now,
        );
        item.thing = Some(thing);
        item.cleaning = Some(ActivityCleaning {
            area_m2: area_m2.map(whole),
            minutes: duration_s.map(|s| u32::try_from((s + 30) / 60).unwrap_or(u32::MAX)),
        });
        self.add(item, now);
    }

    /// VESTA was not running from `from` to `to`.
    fn not_running(&self, from: Timestamp, to: Timestamp, now: Timestamp) {
        let mut item = Self::new_item(ActivityKind::NotRunning, ActivityWeight::WorthKnowing, from);
        item.until = Some(to);
        self.add(item, now);
    }

    /// Where the heartbeat is kept: beside the record's file.
    fn alive_path(&self) -> Option<PathBuf> {
        self.lock()
            .path
            .as_ref()
            .map(|path| path.with_file_name(ALIVE_FILE))
    }

    /// The watcher's look, every 15 seconds: compares the wall clock
    /// with the steady one since the last look; a jump ahead of more than
    /// [`JUMP`] holds removal by age for [`HOLD_AFTER_JUMP`]. Then prunes.
    pub(crate) fn look_at_clock(&self, now: Timestamp, steady: Instant) {
        let held = {
            let mut inner = self.lock();
            let drifted = inner
                .looked
                .map_or(0, |(wall, last)| drift(wall, last, now, steady));
            inner.looked = Some((now, steady));
            let bounded = inner.bound_hold(now);
            let jumped = if drifted > JUMP_MS {
                tracing::warn!(
                    "the clock jumped ahead: nothing in the activity is removed for its age \
                     for a day"
                );
                now.checked_add(HOLD_AFTER_JUMP)
                    .is_ok_and(|until| inner.hold(until))
            } else {
                if drifted < -BACK_MS {
                    tracing::warn!("the clock went back");
                }
                false
            };
            bounded || jumped
        };
        if held {
            self.changed(None);
        }
        self.prune_now(now);
    }

    /// Prunes as of `now`; tells the writer and the sessions when anything
    /// went.
    fn prune_now(&self, now: Timestamp) {
        let removed = self.lock().prune(now);
        if removed.any {
            self.changed(Some(Update::Reload(removed)));
        }
    }

    /// One page of what `audience` may see, for `viewer`, the latest
    /// recorded first. `None` when `before` is gone, or not this viewer's
    /// to see: the same answer, so it tells nothing.
    pub(crate) fn page(
        &self,
        viewer: &Viewer,
        audience: Audience,
        query: &PageQuery,
        now: Timestamp,
    ) -> Option<ActivityPage> {
        self.prune_now(now);
        let inner = self.lock();
        let unseen = inner.unseen(viewer, audience, now);
        let cursor = match &query.before {
            None => None,
            Some(id) => Some(
                inner
                    .items
                    .iter()
                    .find(|item| &item.id == id && inner.visible(item, audience, now))?
                    .seq,
            ),
        };
        let limit = query.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
        let mut items: Vec<ActivityItem> = inner
            .items
            .iter()
            .rev()
            .filter(|item| cursor.is_none_or(|cursor| item.seq < cursor))
            .filter(|item| {
                query
                    .kinds
                    .as_ref()
                    .is_none_or(|kinds| kinds.contains(&item.kind))
            })
            .filter(|item| inner.visible(item, audience, now))
            .take(limit + 1)
            .map(|item| item.view(inner.is_seen(item, viewer)))
            .collect();
        let more = items.len() > limit;
        items.truncate(limit);
        Some(ActivityPage {
            items,
            more,
            unseen,
            now,
        })
    }

    /// One item as `viewer` sees it; `None` when it is not there or this
    /// viewer may not see it.
    pub(crate) fn item(
        &self,
        id: &str,
        viewer: &Viewer,
        audience: Audience,
        now: Timestamp,
    ) -> Option<ActivityItem> {
        self.prune_now(now);
        let inner = self.lock();
        inner
            .items
            .iter()
            .find(|item| item.id == id && inner.visible(item, audience, now))
            .map(|item| item.view(inner.is_seen(item, viewer)))
    }

    /// Marks what `marks` says seen by `viewer` only, of what it may see.
    pub(crate) fn seen(
        &self,
        viewer: &Viewer,
        audience: Audience,
        marks: Marks<'_>,
        now: Timestamp,
    ) {
        let changed = {
            let mut inner = self.lock();
            let through = match marks {
                Marks::Ids(ids) => {
                    let ids: HashSet<&str> = ids.iter().map(String::as_str).collect();
                    let wanted: Vec<usize> = inner
                        .items
                        .iter()
                        .enumerate()
                        .filter(|(_, item)| {
                            ids.contains(item.id.as_str())
                                && inner.visible(item, audience, now)
                                && !inner.is_seen(item, viewer)
                        })
                        .map(|(at, _)| at)
                        .collect();
                    for at in &wanted {
                        inner.items[*at].seen_by.push(viewer.clone());
                    }
                    // Marked or not: no watermark moves.
                    (!wanted.is_empty()).then_some(0)
                }
                Marks::Through(id) => inner
                    .items
                    .iter()
                    .find(|item| item.id == id && inner.visible(item, audience, now))
                    .map(|item| item.seq),
                // Everything this viewer may see: a mark past a newer item
                // it may not see would tell it that one was recorded.
                Marks::All => inner
                    .items
                    .iter()
                    .filter(|item| inner.visible(item, audience, now))
                    .map(|item| item.seq)
                    .max(),
            };
            match (marks, through) {
                (Marks::Ids(_), marked) => marked.is_some(),
                (_, Some(through)) if inner.through(viewer) < through => {
                    inner.mark_through(viewer, audience, through, now);
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.changed(Some(Update::Seen(viewer.clone())));
        }
    }

    /// What a WebSocket session of `viewer` is told about `update`;
    /// `None` when nothing (an item it may not see, another viewer's
    /// marks, an item already gone).
    pub(crate) fn update_for(
        &self,
        viewer: &Viewer,
        audience: Audience,
        update: &Update,
        now: Timestamp,
    ) -> Option<ActivityUpdate> {
        let inner = self.lock();
        let (change, item) = match update {
            Update::Added(seq) | Update::Changed(seq) => {
                let item = inner.by_seq(*seq)?;
                if !inner.visible(item, audience, now) {
                    return None;
                }
                let change = if matches!(update, Update::Added(_)) {
                    ActivityChange::Added
                } else {
                    ActivityChange::Changed
                };
                (change, Some(item.view(inner.is_seen(item, viewer))))
            }
            Update::Seen(who) if who == viewer => (ActivityChange::Seen, None),
            Update::Seen(_) => return None,
            Update::Reload(removed) if removed.told(audience) => (ActivityChange::Reload, None),
            Update::Reload(_) => return None,
        };
        Some(ActivityUpdate {
            change,
            item,
            unseen: inner.unseen(viewer, audience, now),
        })
    }

    /// `GET /api/v1/notices` as it has always answered: every notice,
    /// newest first, `seen` for this viewer.
    pub(crate) fn notices(&self, viewer: &Viewer, now: Timestamp) -> NoticeList {
        self.prune_now(now);
        let inner = self.lock();
        NoticeList {
            notices: inner
                .items
                .iter()
                .rev()
                .filter_map(|item| {
                    let notice = item.notice.as_ref()?;
                    Some(Notice {
                        id: item.id.clone(),
                        kind: notice.kind,
                        at: item.at,
                        invitation: notice.invitation.clone(),
                        phone: notice.phone.clone(),
                        by: notice.by.clone(),
                        seen: inner.is_seen(item, viewer),
                    })
                })
                .collect(),
        }
    }

    /// `POST /api/v1/notices/seen` as it has always worked: marks those
    /// notices (every notice when `None`) seen by `viewer` only.
    pub(crate) fn notices_seen(&self, viewer: &Viewer, ids: Option<&[String]>) {
        let ids: Option<HashSet<&str>> = ids.map(|ids| ids.iter().map(String::as_str).collect());
        let changed = {
            let mut inner = self.lock();
            let wanted: Vec<usize> = inner
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    item.kind == ActivityKind::Notice
                        && ids
                            .as_ref()
                            .is_none_or(|ids| ids.contains(item.id.as_str()))
                        && !inner.is_seen(item, viewer)
                })
                .map(|(at, _)| at)
                .collect();
            for at in &wanted {
                inner.items[*at].seen_by.push(viewer.clone());
            }
            !wanted.is_empty()
        };
        if changed {
            self.changed(Some(Update::Seen(viewer.clone())));
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().items.len()
    }

    #[cfg(test)]
    fn count_of(&self, kind: ActivityKind) -> usize {
        self.lock()
            .items
            .iter()
            .filter(|item| item.kind == kind)
            .count()
    }
}

/// How much further the wall clock moved than the steady one, between
/// two looks, in milliseconds (negative: it went back).
fn drift(wall: Timestamp, steady: Instant, wall_now: Timestamp, steady_now: Instant) -> i128 {
    let wall_ms = i128::from(wall_now.as_millisecond()) - i128::from(wall.as_millisecond());
    let steady_ms = i128::try_from(steady_now.saturating_duration_since(steady).as_millis())
        .unwrap_or(i128::MAX);
    wall_ms - steady_ms
}

#[allow(clippy::cast_possible_wrap)]
const JUMP_MS: i128 = JUMP.as_millis() as i128;
#[allow(clippy::cast_possible_wrap)]
const BACK_MS: i128 = BACK.as_millis() as i128;

/// A reading as a whole number, never negative.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole(value: f64) -> u32 {
    if value.is_finite() && value > 0.0 {
        value.round().min(f64::from(u32::MAX)) as u32
    } else {
        0
    }
}

/// Whether `a` and `b` are at most `span` apart, either way (a clock that
/// went back included).
fn within(a: Timestamp, b: Timestamp, span: Duration) -> bool {
    let apart = (a.as_millisecond() - b.as_millisecond()).unsigned_abs();
    u128::from(apart) <= span.as_millis()
}

/// 96 random bits as text.
fn item_id() -> Option<String> {
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).ok()?;
    Some(URL_SAFE_NO_PAD.encode(bytes))
}

/// What a stop at the wrong moment may leave beside `path`: a temporary
/// copy from a write a power cut interrupted (`.activity.json.tmp-<pid>`),
/// and a damaged file set aside more than [`KEEP_FOR`] ago. Each a full
/// copy of what happened at home, outside the 30 days: removed.
fn sweep(path: &Path) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return;
    };
    let name = name.to_string_lossy();
    let temp = format!(".{name}.tmp-");
    let damaged = format!("{name}.damaged");
    let Ok(entries) = std::fs::read_dir(if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    }) else {
        return;
    };
    for entry in entries.flatten() {
        let file = entry.file_name();
        let file = file.to_string_lossy();
        let old = || {
            entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|age| age > KEEP_FOR)
        };
        let leftover = (file.starts_with(&temp)
            && entry.file_type().is_ok_and(|kind| kind.is_file()))
            || (file == damaged && old());
        if leftover && let Err(err) = std::fs::remove_file(entry.path()) {
            tracing::warn!("could not remove a leftover copy of {name} ({err})");
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || ACTIVITY_FILE.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The routes `access.rs` opens to the household (admins and members):
/// everything else under `/api/v1/activity` is a setting.
pub(crate) fn for_the_household(method: &Method, path: &str) -> bool {
    match path {
        "/api/v1/activity" | "/api/v1/activity/{id}" => {
            method == Method::GET || method == Method::HEAD
        }
        "/api/v1/activity/seen" => method == Method::POST,
        _ => false,
    }
}

/// The routes of the module docs.
pub(crate) fn routes<S>(record: Arc<Record>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/v1/activity", get(list))
        .route("/api/v1/activity/seen", post(seen))
        .route("/api/v1/activity/{id}", get(one))
        .layer(middleware::map_response(no_store))
        .with_state(record)
}

/// A guest: the activity is not for them.
fn not_allowed() -> Response {
    error(StatusCode::FORBIDDEN, "not_allowed", None)
}

/// What happened at home is nobody's cache: every answer of these routes,
/// refusals included.
async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `?before=<id>&limit=<n>&kinds=<k1,k2>`; `None` when it says anything
/// else, or says it twice. A kind this version does not know is skipped.
pub(crate) fn page_query(raw: Option<&str>) -> Option<PageQuery> {
    let mut query = PageQuery::default();
    let (mut before, mut limit, mut kinds) = (false, false, false);
    for pair in raw
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
    {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = percent_decode_str(&value.replace('+', " "))
            .decode_utf8()
            .ok()?
            .into_owned();
        match name {
            "before" if !before => {
                before = true;
                query.before = (!value.is_empty()).then_some(value);
            }
            "limit" if !limit => {
                limit = true;
                match value.parse::<usize>() {
                    Ok(n) if (1..=MAX_PAGE).contains(&n) => query.limit = Some(n),
                    _ => return None,
                }
            }
            "kinds" if !kinds => {
                kinds = true;
                if !value.trim().is_empty() {
                    query.kinds = Some(
                        value
                            .split(',')
                            .filter_map(|kind| ActivityKind::named(kind.trim()))
                            .collect(),
                    );
                }
            }
            _ => return None,
        }
    }
    Some(query)
}

/// `GET /api/v1/activity`.
async fn list(
    State(record): State<Arc<Record>>,
    Extension(identity): Extension<Identity>,
    RawQuery(raw): RawQuery,
) -> Response {
    let Some(audience) = Audience::of(&identity, identity.role) else {
        return not_allowed();
    };
    let Some(query) = page_query(raw.as_deref()) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_activity", None);
    };
    match record.page(&Viewer::of(&identity), audience, &query, Timestamp::now()) {
        Some(page) => Json(page).into_response(),
        None => error(StatusCode::NOT_FOUND, "unknown_item", None),
    }
}

/// `GET /api/v1/activity/{id}`.
async fn one(
    State(record): State<Arc<Record>>,
    Extension(identity): Extension<Identity>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    let Some(audience) = Audience::of(&identity, identity.role) else {
        return not_allowed();
    };
    match record.item(&id, &Viewer::of(&identity), audience, Timestamp::now()) {
        Some(item) => Json(item).into_response(),
        None => error(StatusCode::NOT_FOUND, "unknown_item", None),
    }
}

/// `POST /api/v1/activity/seen`.
async fn seen(
    State(record): State<Arc<Record>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Response {
    let Some(audience) = Audience::of(&identity, identity.role) else {
        return not_allowed();
    };
    let request: SeenActivity = match bytes {
        Ok(bytes) if bytes.is_empty() => SeenActivity::default(),
        bytes => match body(&headers, bytes, "invalid_activity") {
            Ok(request) => request,
            Err(refused) => return refused.into_response(),
        },
    };
    let marks = match (&request.ids, &request.through) {
        (Some(ids), None) if ids.len() <= MAX_SEEN_IDS => Marks::Ids(ids),
        (None, Some(through)) => Marks::Through(through),
        (None, None) => Marks::All,
        _ => return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_activity", None),
    };
    record.seen(&Viewer::of(&identity), audience, marks, Timestamp::now());
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests;
