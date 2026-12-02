//! WebSocket messages between the frontend and the Hub, tagged by `"type"`.
//!
//! On connect, reconnect, or when the Hub's subscription lags, the client
//! receives a fresh [`Snapshot`].

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::Timestamp;
use crate::activity::ActivityUpdate;
use crate::capability::CapabilityState;
use crate::command::{CommandRequest, CommandResult};
use crate::device::Device;
use crate::event::EndpointEvent;
use crate::id::{DeviceId, Target};
use crate::pairing::{PairingAlert, PhonesChanged};
use crate::room::Room;

/// Hub → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Snapshot(Snapshot),
    State(StateChange),
    Event(EndpointEvent),
    Availability(AvailabilityChange),
    CommandResult(CommandResult),
    DashboardChanged(DashboardChanged),
    /// Admins only: the list of paired phones changed.
    PhonesChanged(PhonesChanged),
    /// Admins only: something about pairing the panel must show.
    PairingAlert(PairingAlert),
    /// Something was added to the home's activity, or changed, as this
    /// viewer sees it (`docs/architecture/activity.md`). Never to guests.
    Activity(ActivityUpdate),
}

/// Client → Hub.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Command(CommandRequest),
}

/// Every device with its full current state, and the rooms they are in.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
pub struct Snapshot {
    pub devices: Vec<Device>,
    /// Every room a device or endpoint is in, with its name, in the order
    /// they first appear in `devices`. Absent when no device has a room
    /// (and from a Hub older than rooms with names).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<Room>>", optional)]
    pub rooms: Vec<Room>,
}

/// New full state of one capability of one endpoint:
/// `{ "target": "living_room_fan/light", "capability": "level", "state": { "level": 80 } }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct StateChange {
    pub target: Target,
    #[serde(flatten)]
    pub state: CapabilityState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AvailabilityChange {
    pub device_id: DeviceId,
    pub online: bool,
    /// When the device was last heard, by its driver's own account (RFC
    /// 3339): for a device that speaks only now and then, heard through
    /// another one (a battery sensor). The Hub keeps it as the device's
    /// `last_seen` instead of the time its messages arrive, and sends it
    /// again whenever it changes, also while the device is not responding
    /// ("Not responding · last heard 13 h ago"). Absent: the Hub's own
    /// clock, as for every other device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_seen: Option<Timestamp>,
}

/// The dashboard was saved (from this or another screen or phone):
/// `{ "type": "dashboard_changed", "revision": "..." }`. Screens that are not
/// being edited reload `GET /api/v1/dashboard`; `revision` is that
/// response's `ETag` without the quotes, so a screen that already shows it
/// (e.g. the one that saved) can skip the reload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DashboardChanged {
    pub revision: String,
}

impl From<Snapshot> for ServerMessage {
    fn from(value: Snapshot) -> Self {
        Self::Snapshot(value)
    }
}

impl From<StateChange> for ServerMessage {
    fn from(value: StateChange) -> Self {
        Self::State(value)
    }
}

impl From<EndpointEvent> for ServerMessage {
    fn from(value: EndpointEvent) -> Self {
        Self::Event(value)
    }
}

impl From<AvailabilityChange> for ServerMessage {
    fn from(value: AvailabilityChange) -> Self {
        Self::Availability(value)
    }
}

impl From<CommandResult> for ServerMessage {
    fn from(value: CommandResult) -> Self {
        Self::CommandResult(value)
    }
}

impl From<DashboardChanged> for ServerMessage {
    fn from(value: DashboardChanged) -> Self {
        Self::DashboardChanged(value)
    }
}

impl From<PhonesChanged> for ServerMessage {
    fn from(value: PhonesChanged) -> Self {
        Self::PhonesChanged(value)
    }
}

impl From<PairingAlert> for ServerMessage {
    fn from(value: PairingAlert) -> Self {
        Self::PairingAlert(value)
    }
}

impl From<ActivityUpdate> for ServerMessage {
    fn from(value: ActivityUpdate) -> Self {
        Self::Activity(value)
    }
}
