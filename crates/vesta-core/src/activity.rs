//! The home's activity: what happened at home, kept by the Hub
//! (`docs/architecture/activity.md`). One record for every screen, every
//! phone and (later) every notification to a closed app.
//!
//! An item is a **kind, a time and its fields, never a sentence** (rule
//! 9: the web writes the words). It says which thing by its id and its
//! name then, never a brand or a driver (rules 1 and 8). Something that
//! repeats is one item that counts (`count`, `until`).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::Timestamp;
use crate::id::{DeviceId, EndpointId};
use crate::invitation::{InvitationAlert, Inviter, NoticePhone};
use crate::pairing::PairingAlertKind;
use crate::units::Percent;

/// What happened. New kinds are additions: an app that meets a kind it
/// does not know shows nothing for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    /// A doorbell rang (`doorbell.pressed`). A ring within a minute of the
    /// last one counts on the same item.
    Ring,
    /// A thing stopped responding: `until` is when it last answered again,
    /// absent while it still does not; `count`, how many times it stopped
    /// in this episode.
    NotResponding,
    /// Something about phones, invitations or the settings PIN: today's
    /// notices (`notice` says which). Admins and the panel only.
    Notice,
    /// The Hub fell behind the things and may have missed something.
    ActivityMissed,
    /// A thing's battery is low (`battery`): `until` is when it was no
    /// longer low, absent while it still is.
    BatteryLow,
    /// A thing needs help (`needs`): a robot or a charger in error, a lock
    /// jammed. `until` is when it recovered, absent while it has not.
    NeedsAttention,
    /// The car finished charging (`charge`): once per plug-in, its time to
    /// the hour.
    ChargeFinished,
    /// The robot finished cleaning and went back to its base (`cleaning`).
    CleaningFinished,
    /// VESTA was not running from `at` to `until`: anything that happened
    /// then is not here.
    NotRunning,
}

impl ActivityKind {
    /// Every kind, in the order of the docs.
    pub const ALL: [Self; 9] = [
        Self::Ring,
        Self::NotResponding,
        Self::Notice,
        Self::ActivityMissed,
        Self::BatteryLow,
        Self::NeedsAttention,
        Self::ChargeFinished,
        Self::CleaningFinished,
        Self::NotRunning,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ring => "ring",
            Self::NotResponding => "not_responding",
            Self::Notice => "notice",
            Self::ActivityMissed => "activity_missed",
            Self::BatteryLow => "battery_low",
            Self::NeedsAttention => "needs_attention",
            Self::ChargeFinished => "charge_finished",
            Self::CleaningFinished => "cleaning_finished",
            Self::NotRunning => "not_running",
        }
    }

    /// The kind named `name` in the API (`"ring"`), if this version knows
    /// it.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }

    /// About running the home (phones, invitations, the settings PIN):
    /// shown to admins and the panel, never to others who live there.
    pub const fn about_running_the_home(self) -> bool {
        matches!(self, Self::Notice)
    }
}

/// How much an item calls for attention, decided by the Hub so every
/// screen and every phone agree. A weight can rise, never fall.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ActivityWeight {
    /// Only in the list: never a banner, never a notification.
    Recorded,
    /// Someone should look when they can: a banner until this viewer has
    /// seen it.
    WorthKnowing,
    /// Needs someone now (a ring). Every screen treats it as
    /// `worth_knowing` once it is 2 minutes old by the Hub's clock
    /// ([`ActivityPage::now`]).
    Now,
}

/// The thing an item is about: its id (as in `GET /api/v1/devices`) and
/// its name when it happened. Screens prefer its name now, from the
/// snapshot, when it is still in the home.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct ActivityThing {
    pub device: DeviceId,
    /// The part of the thing, when the item is about one (a doorbell's
    /// button), not the whole thing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<EndpointId>,
    pub name: String,
}

/// Kind `notice`: one of today's notices about phones and invitations, as
/// `GET /api/v1/notices` has always carried it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct ActivityNotice {
    pub kind: PairingAlertKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation: Option<InvitationAlert>,
    /// The phone it is about (let in, used from away), as it was named
    /// then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<NoticePhone>,
    /// Who made, let in, refused or cancelled an invitation (the panel or
    /// an admin's phone), as the notices have always said to admins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Inviter>,
}

/// Kind `needs_attention`: what the thing needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ActivityNeed {
    /// A robot or a charger reports an error.
    Error,
    /// A lock is jammed.
    Jammed,
}

/// Kind `charge_finished`: what the car took. In whole kWh, so it does not
/// say how long the car was plugged in (the energy over the charger's
/// power would).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ActivityCharge {
    pub energy_kwh: u32,
}

/// Kind `cleaning_finished`: what the robot reported, when it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct ActivityCleaning {
    /// Square metres, whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_m2: Option<u32>,
    /// Whole minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u32>,
}

/// One thing that happened, as this viewer sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct ActivityItem {
    /// Opaque.
    pub id: String,
    pub kind: ActivityKind,
    pub weight: ActivityWeight,
    /// When it happened by the Hub's clock: the first time, for something
    /// counted. Never changes. The list is in the order things were
    /// recorded, not by this: a clock that was wrong cannot reorder it.
    pub at: Timestamp,
    /// When it last happened, or ended (a thing answered again). Absent
    /// while it is still going on, or when it happened once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
    /// How many times. Absent when once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thing: Option<ActivityThing>,
    /// Kind `notice` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<ActivityNotice>,
    /// Kind `battery_low`: the battery's charge when it was found low.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery: Option<Percent>,
    /// Kind `needs_attention` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<ActivityNeed>,
    /// Kind `charge_finished` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charge: Option<ActivityCharge>,
    /// Kind `cleaning_finished` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleaning: Option<ActivityCleaning>,
    /// This viewer (the panel, or this phone) has seen it.
    pub seen: bool,
}

/// `GET /api/v1/activity`: the latest recorded first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ActivityPage {
    pub items: Vec<ActivityItem>,
    /// There are older items this viewer may see: ask again with `before`
    /// set to the last item's id. If that item has gone meanwhile (30 days,
    /// or pushed out), the answer is `404 unknown_item`: read the list again
    /// from the top.
    pub more: bool,
    /// Items worth knowing (or needing someone now) this viewer may see and
    /// has not seen, in the whole record.
    pub unseen: u32,
    /// The Hub's clock, so a phone counts "2 minutes" on the Hub's time.
    pub now: Timestamp,
}

/// `POST /api/v1/activity/seen`: marks seen for this viewer only (the
/// panel, or this phone), of what it may see: these `ids`; or everything
/// recorded up to the item `through` (the newest the screen showed, so
/// what came after it stays new); or, with neither, everything recorded
/// so far. Never both.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct SeenActivity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through: Option<String>,
}

/// What an [`ActivityUpdate`] says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ActivityChange {
    /// A new item (`item`).
    Added,
    /// An item changed (`item`): counted again, ended, its weight rose.
    Changed,
    /// This viewer's marks changed elsewhere: `unseen` is the new count;
    /// a list on screen reloads its first page.
    Seen,
    /// Something a list cannot patch: reload the first page.
    Reload,
}

/// WebSocket: `{ "type": "activity", "change": "added", "item": {...},
/// "unseen": 2 }`, to every session that may see the item, as that viewer
/// sees it. After every (re)connection a client reads
/// `GET /api/v1/activity` instead of waiting for these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct ActivityUpdate {
    pub change: ActivityChange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<ActivityItem>,
    pub unseen: u32,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use serde_json::json;

    use super::*;

    #[test]
    fn kinds_are_named_as_serde_names_them() {
        for kind in ActivityKind::ALL {
            assert_eq!(serde_json::to_value(kind).unwrap(), json!(kind.as_str()));
            assert_eq!(ActivityKind::named(kind.as_str()), Some(kind));
        }
        assert_eq!(ActivityKind::named("opening"), None);
        assert_eq!(ActivityKind::named("Ring"), None);
    }

    #[test]
    fn a_weight_orders_by_how_much_it_calls() {
        assert!(ActivityWeight::Recorded < ActivityWeight::WorthKnowing);
        assert!(ActivityWeight::WorthKnowing < ActivityWeight::Now);
        assert_eq!(
            serde_json::to_value(ActivityWeight::WorthKnowing).unwrap(),
            json!("worth_knowing")
        );
    }

    /// No sentence, no brand: a kind, times and fields; optional ones left
    /// out when absent.
    #[test]
    fn an_item_is_fields() {
        let item = ActivityItem {
            id: "a1".to_owned(),
            kind: ActivityKind::Ring,
            weight: ActivityWeight::Now,
            at: "2026-12-01T10:00:00Z".parse().unwrap(),
            until: None,
            count: None,
            thing: Some(ActivityThing {
                device: DeviceId::new("front_doorbell").unwrap(),
                endpoint: Some(EndpointId::new("main").unwrap()),
                name: "Front door".to_owned(),
            }),
            notice: None,
            battery: None,
            needs: None,
            charge: None,
            cleaning: None,
            seen: false,
        };
        assert_eq!(
            serde_json::to_value(&item).unwrap(),
            json!({
                "id": "a1",
                "kind": "ring",
                "weight": "now",
                "at": "2026-12-01T10:00:00Z",
                "thing": { "device": "front_doorbell", "endpoint": "main", "name": "Front door" },
                "seen": false
            })
        );
    }
}
