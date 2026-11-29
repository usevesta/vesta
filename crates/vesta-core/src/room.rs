//! Rooms: where the things of a home are.
//!
//! A room is an id on devices and endpoints (`"room": "living_room"`, see
//! `docs/architecture/capabilities.md`) and, optionally, a name of its own
//! in `config.json`:
//!
//! ```json
//! "rooms": { "guest_room": { "name": "Habitación de invitados" } }
//! ```
//!
//! so a household can call a room anything, in any language. A room
//! without a name of its own is named after its id ("Living room"). People
//! never see or type an id: picking a room by its name, or typing a new
//! one, is enough ([`id_for_name`] makes the id).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::id::{MAX_ID_LEN, RoomId};

/// Longest room name, in characters ("Habitación de invitados").
pub const MAX_ROOM_NAME_CHARS: usize = 40;

/// A room that has something in it, as the panel shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Room {
    pub id: RoomId,
    /// What the household calls it.
    pub name: String,
}

/// The name of a room that has none of its own: its id in words,
/// `living_room` → "Living room".
pub fn name_from_id(id: &RoomId) -> String {
    let words = id.as_str().replace('_', " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => words,
    }
}

/// Whether two room names name the same room: the same words, whatever
/// the case or the spaces around them ("salón" and "Salón ").
pub fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// A new room id for `name`: its letters and digits in lowercase
/// `snake_case`, accents dropped from the letters that have an obvious
/// plain one ("Habitación de invitados" → `habitacion_de_invitados`), with
/// the first free numeric suffix when `taken`. Names with nothing to keep
/// (another script, only symbols) get `room`, `room_2`, …
pub fn id_for_name(name: &str, taken: impl Fn(&RoomId) -> bool) -> Option<RoomId> {
    let mut base = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        let plain = plain_letter(c);
        if plain.is_ascii_lowercase() || plain.is_ascii_digit() {
            base.push(plain);
        } else if !base.is_empty() && !base.ends_with('_') {
            base.push('_');
        }
    }
    // Room for a suffix; ids are ASCII, so any byte index is a boundary.
    base.truncate(MAX_ID_LEN - 4);
    let base = base.trim_end_matches('_');
    let base = if base.is_empty() { "room" } else { base };
    let first = RoomId::new(base).ok()?;
    if !taken(&first) {
        return Some(first);
    }
    (2..1000).find_map(|n| {
        let candidate = RoomId::new(format!("{base}_{n}")).ok()?;
        (!taken(&candidate)).then_some(candidate)
    })
}

/// `c` without its accent, for the Latin letters that have an obvious plain
/// one; any other character as it is.
fn plain_letter(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' | 'ě' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'ī' => 'i',
        'ł' | 'ĺ' | 'ľ' => 'l',
        'ñ' | 'ń' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => 'o',
        'ŕ' | 'ř' => 'r',
        'ś' | 'š' | 'ş' => 's',
        'ť' | 'ţ' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => 'u',
        'ý' | 'ÿ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(raw: &str) -> RoomId {
        RoomId::new(raw).unwrap()
    }

    #[test]
    fn names_come_from_ids() {
        assert_eq!(name_from_id(&id("living_room")), "Living room");
        assert_eq!(name_from_id(&id("garage")), "Garage");
        assert_eq!(name_from_id(&id("2nd_floor")), "2nd floor");
    }

    #[test]
    fn same_name_ignores_case_and_spaces() {
        assert!(same_name("Salón", " salón "));
        assert!(same_name("KITCHEN", "kitchen"));
        assert!(!same_name("Salón", "Salon"));
    }

    #[test]
    fn ids_follow_the_name() {
        let free = |_: &RoomId| false;
        for (name, expected) in [
            ("Habitación de invitados", "habitacion_de_invitados"),
            ("Kitchen", "kitchen"),
            ("  Baño  ", "bano"),
            ("Kid's room #2", "kid_s_room_2"),
            ("Øverste etage", "overste_etage"),
            ("Гостиная", "room"),
            ("!!!", "room"),
            ("客厅 2", "2"),
        ] {
            assert_eq!(id_for_name(name, free).unwrap(), expected, "{name}");
        }
        let long = id_for_name(&"a".repeat(200), free).unwrap();
        assert!(long.as_str().len() <= MAX_ID_LEN - 4);
    }

    #[test]
    fn taken_ids_get_a_suffix() {
        let taken = ["kitchen", "kitchen_2", "room"];
        let is_taken = |candidate: &RoomId| taken.contains(&candidate.as_str());
        assert_eq!(id_for_name("Kitchen", is_taken).unwrap(), "kitchen_3");
        assert_eq!(id_for_name("Гостиная", is_taken).unwrap(), "room_2");
        assert!(id_for_name("Kitchen", |_| true).is_none());
    }
}
