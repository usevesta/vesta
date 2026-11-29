//! The home itself: what the household calls it, and whether it has been
//! set up on the panel yet (the first run, `docs/architecture/first-run.md`).
//!
//! Both live in `config.json`, next to the home's things:
//!
//! ```json
//! { "schema_version": 1, "home_name": "Casa", "setup": "pending", "devices": [] }
//! ```
//!
//! - `home_name` was always there; an empty one means "not named yet".
//! - `setup` is optional (added within `schema_version` 1). `"pending"`: the
//!   panel walks someone through setting the home up instead of showing it.
//!   Absent: the home is set up, which is what every `config.json` written
//!   before the first run existed means. Finishing the first run removes it.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::text::typed_name;

/// Longest home name, in characters ("Casa de la playa de los abuelos").
pub const MAX_HOME_NAME_CHARS: usize = 40;

/// Whether the first run is over (`config.json`'s `setup`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupState {
    /// Set up: the panel shows the home. Also a config without `setup`.
    #[default]
    Done,
    /// Not set up yet: the panel shows the first run.
    Pending,
}

impl SetupState {
    /// For `skip_serializing_if`: a home that is set up writes no `setup`.
    pub fn is_done(&self) -> bool {
        *self == Self::Done
    }
}

/// `GET /api/v1/home`: the home as anyone of it may see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct HomeInfo {
    /// What the household calls the home. Absent until it has been given a
    /// name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The first run is over. While `false` the panel walks the person at
    /// it through setting the home up instead of showing it.
    pub set_up: bool,
}

/// `PATCH /api/v1/home` (admins): what changes. What is absent stays as it
/// is.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct HomeUpdate {
    /// A new name, as typed ([`typed_home_name`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `true` finishes the first run; it needs a settings PIN. `false` is
    /// refused: the first run is not started again from the panel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_up: Option<bool>,
}

/// A home name a person typed, trimmed; `None` when it is empty, too long
/// or holds characters nobody can see (the rule names of phones, things
/// and rooms follow, [`typed_name`]).
pub fn typed_home_name(name: &str) -> Option<String> {
    typed_name(name, MAX_HOME_NAME_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_reads_as_done_unless_pending() {
        assert_eq!(SetupState::default(), SetupState::Done);
        assert!(SetupState::Done.is_done());
        assert!(!SetupState::Pending.is_done());
        assert_eq!(
            serde_json::to_string(&SetupState::Pending).unwrap(),
            r#""pending""#
        );
    }

    #[test]
    fn home_names_follow_the_one_rule() {
        assert_eq!(typed_home_name("  Casa  ").as_deref(), Some("Casa"));
        assert_eq!(typed_home_name(""), None);
        assert_eq!(typed_home_name("Ca\u{200B}sa"), None);
        assert!(typed_home_name(&"a".repeat(MAX_HOME_NAME_CHARS)).is_some());
        assert_eq!(typed_home_name(&"a".repeat(MAX_HOME_NAME_CHARS + 1)), None);
    }

    #[test]
    fn the_wire_shapes() {
        let unnamed = HomeInfo {
            name: None,
            set_up: false,
        };
        assert_eq!(
            serde_json::to_value(&unnamed).unwrap(),
            serde_json::json!({ "set_up": false })
        );
        let update: HomeUpdate = serde_json::from_str(r#"{ "set_up": true }"#).unwrap();
        assert_eq!(update.set_up, Some(true));
        assert_eq!(update.name, None);
        assert_eq!(
            serde_json::from_str::<HomeUpdate>("{}").unwrap(),
            HomeUpdate::default()
        );
    }
}
