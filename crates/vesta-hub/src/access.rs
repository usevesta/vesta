//! Who may do what: the one place that decides, from the caller's
//! [`Identity`] and its role **now** (`docs/architecture/pairing.md`,
//! "Roles").
//!
//! | | Admin | Member | Guest |
//! |---|---|---|---|
//! | See the home: `GET /api/v1/devices`, `GET /api/v1/dashboard`, `GET /api/v1/home` (its name, whether it is set up), the WebSocket's updates | yes | yes | yes |
//! | Everyday commands (lights, blinds, fans, the charger's hours…), on the WebSocket or one at a time with `POST /api/v1/commands` | yes | yes | yes |
//! | Sensitive commands (unlock, open a door, gate or garage; see [`Command::is_sensitive`]) | yes | yes | **no** |
//! | See the scenes: `GET /api/v1/scenes` | yes | yes | yes |
//! | Activate a scene: `POST /api/v1/scenes/{id}/activate` | yes | yes | **no** |
//! | Set up a phone's face or fingerprint check, at home: `POST /api/v1/phone-check` (`phone_check.rs`) | yes | yes | **no** |
//! | Settings: every other route (dashboard edits, saving, renaming and deleting scenes, phones and pairing, the settings PIN, "connect an app", renaming, moving and removing things: `PATCH`/`DELETE /api/v1/devices/{id}`, naming the home and finishing its first run: `PATCH /api/v1/home`) | yes | no | no |
//! | `phones_changed` and `pairing_alert` on the WebSocket | yes | no | no |
//! | The home's activity: `GET /api/v1/activity`, `GET /api/v1/activity/{id}`, `POST /api/v1/activity/seen`, `activity` on the WebSocket (`activity.rs`; members never see the notices about phones and invitations) | yes | yes | **no** |
//!
//! - Sensitive commands also need a confirmation from everyone
//!   (`docs/architecture/capabilities.md`): `"confirmed": true`, or on a
//!   phone's link the phone's own prompt (`commands.rs`); the runtime
//!   checks that after the role.
//! - `pairing.md` says a guest may use "only what the admin allowed".
//!   Choosing that per guest is a later feature; until then a guest gets
//!   every everyday command and **no** sensitive one, the conservative
//!   reading.
//! - Scenes are the household's own shortcuts (`docs/architecture/scenes.md`):
//!   a guest sees them but does not activate them. A scene never holds a
//!   sensitive command, so this is not what keeps doors shut; it keeps a
//!   guest from switching half the home at once.
//! - The route table is an allow-list: a route that is not listed here is
//!   a setting (admins only), so a route added later is closed to members
//!   and guests until someone decides otherwise here.
//! - The panel on this device (and `ApiAuth::Disabled`) is an admin, as
//!   before. A phone's role comes from the link on every request
//!   ([`Roles::current`]); WebSocket commands and admin messages look it up
//!   again each time, so a socket never outlives a change of role.
//!
//! The phone, sign-in, things and scene routes keep their own role check
//! as well (`phones.rs`, `accounts.rs`, `devices.rs`, `scenes.rs`): a second
//! lock on the same door.

use std::sync::Arc;

use axum::extract::{MatchedPath, Request};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use vesta_core::{Command, EndpointType, PhoneLink};

use crate::auth::{Identity, IdentityKind, LOGIN_PATH, Role};
use crate::dashboard::error;

/// Routes anyone may call, signed in or not.
const PUBLIC: [&str; 2] = ["/api/v1/health", LOGIN_PATH];

/// Routes every member of the household (guests included) may read. Only
/// `GET` (and `HEAD`): writing to any of them is a setting.
const HOME: [&str; 5] = [
    "/api/v1/devices",
    "/api/v1/dashboard",
    "/api/v1/ws",
    "/api/v1/scenes",
    "/api/v1/home",
];

/// Routes every member of the household (guests included) may use. Only
/// `POST`: a command, whose rights the runtime checks as on the WebSocket.
const HOME_USE: [&str; 1] = ["/api/v1/commands"];

/// Routes for the household, admins and members but not guests: using
/// what the household set up for itself, and setting up a phone's check
/// before a door. Only `POST`.
const HOUSEHOLD: [&str; 2] = ["/api/v1/scenes/{id}/activate", "/api/v1/phone-check"];

/// What a route needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// Anyone.
    Public,
    /// Anyone of this home: seeing it and using it.
    Home,
    /// Admins and members, not guests: activating a scene.
    Household,
    /// Changing how the home is set up: admins only.
    Settings,
}

/// The route table (see the module docs). `path` is the route as it was
/// declared (axum's `MatchedPath`), e.g. `/api/v1/phones/{id}`.
pub(crate) fn route_access(method: &Method, path: &str) -> Access {
    if crate::activity::for_the_household(method, path) {
        return Access::Household;
    }
    if PUBLIC.contains(&path) {
        Access::Public
    } else if ((method == Method::GET || method == Method::HEAD) && HOME.contains(&path))
        || (method == Method::POST && HOME_USE.contains(&path))
    {
        Access::Home
    } else if method == Method::POST && HOUSEHOLD.contains(&path) {
        Access::Household
    } else {
        Access::Settings
    }
}

pub(crate) fn may(role: Role, access: Access) -> bool {
    match access {
        Access::Public | Access::Home => true,
        Access::Household => matches!(role, Role::Admin | Role::Member),
        Access::Settings => role == Role::Admin,
    }
}

/// Which commands a role may send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommandRights {
    /// Everything, sensitive commands included (still with
    /// `"confirmed": true`).
    All,
    /// Everyday commands only: sensitive ones are `rejected` with
    /// `not_allowed`.
    Everyday,
}

impl CommandRights {
    pub(crate) fn of(role: Role) -> Self {
        match role {
            Role::Admin | Role::Member => Self::All,
            Role::Guest => Self::Everyday,
        }
    }

    /// Whether `command` on an endpoint of `endpoint_type` is allowed.
    pub(crate) fn allow(self, command: &Command, endpoint_type: EndpointType) -> bool {
        self == Self::All || !command.is_sensitive(endpoint_type)
    }
}

/// Who hears about phones being added and removed, and pairing alerts.
pub(crate) fn hears_about_phones(role: Role) -> bool {
    role == Role::Admin
}

/// Route layer for every API route, after the identity layer: applies the
/// route table. `403 not_allowed` when the role does not allow the route
/// (or, which the identity layers never let happen, there is no identity
/// on a route that needs one).
pub(crate) async fn authorize(request: Request, next: Next) -> Response {
    let access = request
        .extensions()
        .get::<MatchedPath>()
        .map_or(Access::Settings, |path| {
            route_access(request.method(), path.as_str())
        });
    let allowed = access == Access::Public
        || request
            .extensions()
            .get::<Identity>()
            .is_some_and(|identity| may(identity.role, access));
    if allowed {
        next.run(request).await
    } else {
        error(StatusCode::FORBIDDEN, "not_allowed", None)
    }
}

/// Looks roles up. Cheap to clone.
#[derive(Clone, Default)]
pub(crate) struct Roles {
    link: Option<Arc<dyn PhoneLink>>,
}

impl Roles {
    pub(crate) fn new(link: Option<Arc<dyn PhoneLink>>) -> Self {
        Self { link }
    }

    /// The role of the phone with this id now; `None` once it was removed
    /// or its time as a guest ended.
    pub(crate) async fn of_phone(&self, id: &str) -> Option<Role> {
        let phone = self.link.as_ref()?.phone(id).await?;
        Some(phone.role.into())
    }

    /// The caller's role now: fixed for the panel's session, looked up
    /// again for a phone. `None`: the phone is no longer part of the home,
    /// and whatever it has open must end.
    pub(crate) async fn current(&self, identity: &Identity) -> Option<Role> {
        match &identity.kind {
            IdentityKind::Phone { id, .. } => self.of_phone(id).await,
            IdentityKind::Dev | IdentityKind::LocalPanel => Some(identity.role),
        }
    }
}

#[cfg(test)]
mod tests {
    use vesta_core::{CoverCommand, LockCommand, OnOffCommand, TriggerCommand};

    use super::*;

    #[test]
    fn the_route_table() {
        let get = Method::GET;
        assert_eq!(route_access(&get, "/api/v1/health"), Access::Public);
        assert_eq!(route_access(&get, LOGIN_PATH), Access::Public);
        for path in HOME {
            assert_eq!(route_access(&get, path), Access::Home, "{path}");
            assert_eq!(route_access(&Method::HEAD, path), Access::Home, "{path}");
            for method in [Method::PUT, Method::POST, Method::PATCH, Method::DELETE] {
                assert_eq!(
                    route_access(&method, path),
                    Access::Settings,
                    "{method} {path}"
                );
            }
        }
        // A command, one at a time: anyone of the home (rights checked by
        // the runtime); any other method is a setting.
        for path in HOME_USE {
            assert_eq!(route_access(&Method::POST, path), Access::Home, "{path}");
            for method in [Method::GET, Method::PUT, Method::PATCH, Method::DELETE] {
                assert_eq!(
                    route_access(&method, path),
                    Access::Settings,
                    "{method} {path}"
                );
            }
        }
        for path in HOUSEHOLD {
            assert_eq!(route_access(&Method::POST, path), Access::Household);
            for method in [Method::GET, Method::PUT, Method::PATCH, Method::DELETE] {
                assert_eq!(
                    route_access(&method, path),
                    Access::Settings,
                    "{method} {path}"
                );
            }
        }
        // Changing scenes is a setting.
        assert_eq!(
            route_access(&Method::POST, "/api/v1/scenes/capture"),
            Access::Settings
        );
        assert_eq!(
            route_access(&Method::POST, "/api/v1/scenes"),
            Access::Settings
        );
        for method in [Method::PATCH, Method::DELETE] {
            assert_eq!(
                route_access(&method, "/api/v1/scenes/{id}"),
                Access::Settings,
                "{method}"
            );
        }
        // Anything not listed is a setting, including routes added later.
        for path in [
            "/api/v1/phones",
            "/api/v1/phones/{id}",
            "/api/v1/pairing",
            "/api/v1/settings-pin",
            "/api/v1/accounts",
            "/api/v1/account-sessions/{id}",
            "/api/v1/devices/{id}",
            "/api/v1/some-route-added-later",
        ] {
            assert_eq!(route_access(&get, path), Access::Settings, "{path}");
        }
        // Changing what is in the home: settings, whoever may see it.
        for method in [Method::PATCH, Method::DELETE] {
            assert_eq!(
                route_access(&method, "/api/v1/devices/{id}"),
                Access::Settings,
                "{method}"
            );
        }
        // Everyone may read the home's name; naming it and finishing its
        // first run are settings, not the household's level that scenes
        // use: a member activates a scene but does not rename the home.
        assert_eq!(route_access(&get, "/api/v1/home"), Access::Home);
        for method in [Method::PATCH, Method::PUT, Method::POST, Method::DELETE] {
            assert_eq!(
                route_access(&method, "/api/v1/home"),
                Access::Settings,
                "{method}"
            );
        }
        for role in [Role::Admin, Role::Member, Role::Guest] {
            assert!(may(role, route_access(&get, "/api/v1/home")), "{role:?}");
            assert_eq!(
                may(role, route_access(&Method::PATCH, "/api/v1/home")),
                role == Role::Admin,
                "{role:?}"
            );
        }
        assert!(may(
            Role::Member,
            route_access(&Method::POST, "/api/v1/scenes/{id}/activate")
        ));
    }

    #[test]
    fn who_may_do_what() {
        for role in [Role::Admin, Role::Member, Role::Guest] {
            assert!(may(role, Access::Public));
            assert!(may(role, Access::Home));
            assert_eq!(may(role, Access::Household), role != Role::Guest);
            assert_eq!(may(role, Access::Settings), role == Role::Admin);
            assert_eq!(hears_about_phones(role), role == Role::Admin);
        }

        let unlock = Command::Lock(LockCommand::Unlock);
        let open = Command::Cover(CoverCommand::Open);
        let fire = Command::Trigger(TriggerCommand::Fire);
        let light = Command::OnOff(OnOffCommand::On);
        for role in [Role::Admin, Role::Member] {
            let rights = CommandRights::of(role);
            assert!(rights.allow(&unlock, EndpointType::Lock), "{role:?}");
            assert!(rights.allow(&open, EndpointType::GarageDoor), "{role:?}");
            assert!(rights.allow(&fire, EndpointType::Door), "{role:?}");
            assert!(rights.allow(&light, EndpointType::Light), "{role:?}");
        }
        let guest = CommandRights::of(Role::Guest);
        assert!(!guest.allow(&unlock, EndpointType::Lock));
        assert!(!guest.allow(&open, EndpointType::GarageDoor));
        assert!(!guest.allow(&open, EndpointType::Gate));
        assert!(!guest.allow(&fire, EndpointType::Door));
        assert!(guest.allow(&open, EndpointType::WindowCovering), "a blind");
        assert!(guest.allow(&light, EndpointType::Light));
    }
}
