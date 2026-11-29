//! What a household changes about the things of its home from the panel:
//! names, the room, and for plain on/off things the kind they are shown
//! as. Everything else (endpoints, capabilities, features, state) is
//! reported by the driver and is not the household's to change
//! (`docs/architecture/capabilities.md`, "What the household can change").

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::device::EndpointType;
use crate::id::{EndpointId, RoomId};

/// Longest name of a device or of one of its parts, in characters.
pub const MAX_DEVICE_NAME_CHARS: usize = 64;

/// `PATCH /api/v1/devices/{id}`: what changes about one device. What is
/// absent stays as it is.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct DeviceUpdate {
    /// The device's name. A device with a single part is that part, so
    /// this is also the name of its one endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Where the device is: the device and all of its parts move there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<RoomChoice>,
    /// The parts of a device, by endpoint id (the fan and its light).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoints: Option<BTreeMap<EndpointId, EndpointUpdate>>,
}

/// What changes about one part of a device.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct EndpointUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The kind it is shown as. Only between plain on/off kinds
    /// ([`EndpointType::is_plain_on_off`]): "this plug powers a lamp".
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub endpoint_type: Option<EndpointType>,
}

/// Which room a device is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RoomChoice {
    /// In no room.
    None,
    /// A room the home already has (one of the snapshot's `rooms`).
    Existing { id: RoomId },
    /// A room typed by the person. If the home has a room by that name, it
    /// is that one; otherwise the Hub makes a new one.
    New { name: String },
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::text::typed_name;

    #[test]
    fn updates_read_the_panel_json() {
        let update: DeviceUpdate = serde_json::from_value(json!({
            "name": "Desk lamp",
            "room": { "kind": "new", "name": "Estudio" },
            "endpoints": { "light": { "name": "Lamp", "type": "outlet" } }
        }))
        .unwrap();
        assert_eq!(update.name.as_deref(), Some("Desk lamp"));
        assert_eq!(
            update.room,
            Some(RoomChoice::New {
                name: "Estudio".to_owned()
            })
        );
        let light = &update.endpoints.as_ref().unwrap()[&EndpointId::new("light").unwrap()];
        assert_eq!(light.endpoint_type, Some(EndpointType::Outlet));

        for room in [
            json!({ "kind": "none" }),
            json!({ "kind": "existing", "id": "living_room" }),
        ] {
            let update: DeviceUpdate = serde_json::from_value(json!({ "room": room })).unwrap();
            assert!(update.room.is_some());
        }
        assert_eq!(
            serde_json::from_value::<DeviceUpdate>(json!({})).unwrap(),
            DeviceUpdate::default()
        );
        // Fields it does not have are ignored: they change nothing.
        assert_eq!(
            serde_json::from_value::<DeviceUpdate>(json!({ "driver": "x" })).unwrap(),
            DeviceUpdate::default()
        );
        for refused in [
            json!({ "room": "living_room" }),
            json!({ "room": { "kind": "existing", "id": "Living Room" } }),
            json!({ "room": { "kind": "somewhere" } }),
            json!({ "name": 3 }),
            json!({ "endpoints": { "Main": { "name": "x" } } }),
            json!({ "endpoints": { "main": { "type": "toaster" } } }),
        ] {
            assert!(
                serde_json::from_value::<DeviceUpdate>(refused.clone()).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn typed_names_follow_the_shared_rule() {
        // The names of things and rooms are typed like a phone's: kept as
        // typed, or refused (`crate::text::typed_name`).
        assert_eq!(
            typed_name("  Luz del salón ", MAX_DEVICE_NAME_CHARS).as_deref(),
            Some("Luz del salón")
        );
        let longest = "ñ".repeat(MAX_DEVICE_NAME_CHARS);
        assert_eq!(typed_name(&longest, MAX_DEVICE_NAME_CHARS), Some(longest));
        for refused in [
            "",
            "   ",
            "a\nb",
            "tab\there",
            // Looks like "Hall lamp" in the list, is something else.
            "Hall lamp\u{200B}",
            "\u{202E}pmal llaH",
            "Hall\u{2066} lamp",
            &"x".repeat(MAX_DEVICE_NAME_CHARS + 1),
        ] {
            assert_eq!(
                typed_name(refused, MAX_DEVICE_NAME_CHARS),
                None,
                "{refused:?}"
            );
        }
    }
}
