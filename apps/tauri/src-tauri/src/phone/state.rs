//! What the phone's screens show, as plain data the page reads through the
//! phone commands (`web/src/phone/`), and how it is worked out from the
//! link's own types. Pure: no Tauri, no network. Exported to TypeScript
//! (`web/src/api/generated/phone-shell/`, `cargo test -p vesta-app` without
//! `hub`).

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;

use serde::Serialize;
use vesta_core::pairing::PhoneRole;
use vesta_link::client::PairError;
use vesta_link::homes::HomeEntry;
use vesta_link::proxy::LinkState;
use vesta_link::{EndpointId, PayloadError};

/// Everything the phone's screens need, with a version that changes
/// whenever anything else does (`phone_state` waits on it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(
    test,
    derive(ts_rs::TS),
    ts(export_to = "phone-shell/", optional_fields)
)]
pub struct PhoneState {
    pub version: u64,
    /// The homes this phone was added to, in the order they were added.
    pub homes: Vec<PhoneHome>,
    /// The home on screen ([`PhoneHome::id`]); absent: none yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub showing: Option<String>,
    /// How the home on screen is going.
    pub link: HomeLink,
    /// Joining a home: under way, or how it went until it is shown or
    /// dismissed.
    pub join: JoinStatus,
    /// How this phone reads the code on the wall panel with its camera.
    pub camera: Camera,
    /// A development build that also takes the link from its terminal.
    pub dev_join: bool,
    /// The connection to the home on screen goes through one of its
    /// relays right now ("the long way").
    pub long_way: bool,
    /// Invitations this phone was handed, newest last: one arrived or
    /// being answered, one waiting to be let in, or how one ended until it
    /// is dismissed (`invite.rs`). Absent: none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invitations: Option<Vec<PhoneInvitation>>,
}

/// An invitation this phone was handed (`invitations.md`, section 1, "The
/// invited person").
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export_to = "phone-shell/"))]
pub struct PhoneInvitation {
    /// Opaque, for the invitation commands; never the door's key.
    pub id: String,
    pub step: InvitationStep,
}

/// Where an invitation stands, in the words the page uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
#[cfg_attr(
    test,
    derive(ts_rs::TS),
    ts(export_to = "phone-shell/", optional_fields)
)]
pub enum InvitationStep {
    /// "You have an invitation to use a home with VESTA. Open it?":
    /// nothing has been sent anywhere.
    Arrived,
    /// "One moment…": asking what it is for (nothing is used up).
    Looking,
    /// "Join {{home}}?", as someone who lives there or a guest until when.
    Offer {
        home: String,
        role: PhoneRole,
        #[serde(skip_serializing_if = "Option::is_none")]
        guest_until: Option<String>,
    },
    /// "One moment…" after "Join".
    Joining,
    /// "Waiting to be let in": the number to read out ("481 273"), once
    /// the door gave it. `unreachable`: the last try did not reach the home
    /// (the phone keeps trying while VESTA is on screen).
    Waiting {
        home: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        number: Option<String>,
        unreachable: bool,
    },
    /// "{{name}} is ready", then "Show {{name}}" (`phone_show` with `home`).
    LetIn { home: String, name: String },
    /// "{{home}} didn't let this phone in".
    NotLetIn { home: String },
    /// "Someone else used this invitation".
    Used,
    /// "This invitation didn't work": never answered again.
    Broken,
    /// "This invitation has ended". `until`: when it ended (RFC 3339).
    Ended { until: String },
    /// "Can't reach the home that invited you right now" (before it was
    /// answered: opening or joining again may work).
    Unreachable,
    /// "This phone already uses {{home}}".
    AlreadyHere { home: String },
    /// This phone opened that invitation before (answered, or done with).
    Spent,
    /// "This phone could not keep the invitation" (its key or its answer
    /// could not be kept): nothing was sent for it.
    NotKept,
}

/// What became of an invitation handed over by the person ("I have an
/// invitation", pasted).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export_to = "phone-shell/"))]
pub enum Arrival {
    /// In [`PhoneState::invitations`] under `id` (already there if it was).
    Arrived { id: String },
    /// "This is not a VESTA invitation".
    NotVesta,
    /// "This invitation is damaged. Ask for it to be sent again."
    Damaged,
    /// "Something needs an update": made by a newer VESTA.
    Outdated,
    /// A code from a wall panel, not an invitation: `phone_join` takes it.
    Code,
}

/// How the page reads the code on the wall panel with the camera
/// (`scan.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export_to = "phone-shell/"))]
#[serde(rename_all = "snake_case")]
pub enum Camera {
    /// It cannot (a computer, the iOS simulator): it joins from a link.
    None,
    /// The system's scanner asks for the camera and reads, through its
    /// own commands (iOS).
    System,
    /// The app's commands ask for the camera and pick who reads
    /// (`phone_camera`, `phone_scan`; Android).
    App,
}

/// Whether the page may use the camera to read the code (Android: only
/// the phone plugin says it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export_to = "phone-shell/"))]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[serde(rename_all = "snake_case")]
pub enum CameraAccess {
    Granted,
    /// Not asked yet, or refused once: the phone's own question can be
    /// shown.
    Ask,
    /// Refused for good: only the phone's settings can change it.
    Refused,
}

/// How `phone_scan` went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export_to = "phone-shell/"))]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Scan {
    /// The system's scanner can read right now: the page starts it and
    /// hands what it reads to `phone_join`, as on iOS. If it does not
    /// start, the page asks again with `system_failed`.
    UseSystem,
    /// The app's own scanner read a code, and the phone tried to join its
    /// home: how it went (also in the view until shown or dismissed).
    Read {
        outcome: JoinOutcome,
    },
    Cancelled,
    /// The camera may not be used.
    Refused,
    /// The camera did not start.
    Failed,
}

/// One home as the phone shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(
    test,
    derive(ts_rs::TS),
    ts(export_to = "phone-shell/", optional_fields)
)]
pub struct PhoneHome {
    /// Opaque, for the phone commands. Stable while the app runs; never
    /// the home's key.
    pub id: String,
    /// What to call it ("Casa"). Empty if the home sent no usable name:
    /// the page shows its own word then.
    pub name: String,
    pub role: PhoneRole,
    /// Guests: when their time ends (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_until: Option<String>,
    /// Whether this phone can reach the home away from home, as the home
    /// last told it.
    pub reach: Reach,
}

/// Whether a home can be reached away from home, as it last told this
/// phone (`away-from-home.md`, section 5, "What the person sees").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export_to = "phone-shell/"))]
#[serde(rename_all = "snake_case")]
pub enum Reach {
    /// The home told its relays: from anywhere with internet.
    Anywhere,
    /// An admin switched "Use it away from home" off: at home only.
    SwitchedOff,
    /// The home never told (an older home, or nothing heard since this
    /// phone joined): at home only, as far as this phone knows.
    HomeOnly,
}

impl Reach {
    fn of(relays: Option<&vesta_link::away::RelayList>) -> Self {
        match relays {
            Some(relays) if !relays.is_empty() => Self::Anywhere,
            Some(_) => Self::SwitchedOff,
            None => Self::HomeOnly,
        }
    }
}

/// The link's [`LinkState`], as the page needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export_to = "phone-shell/"))]
pub enum HomeLink {
    /// No home on screen.
    NoHome,
    Connecting,
    Connected,
    /// The home does not answer right now; the phone keeps trying. The
    /// page says so only after a while (moving between Wi-Fi and mobile
    /// data is normal).
    Unreachable {
        attempts: u32,
    },
    /// "This phone was removed from <home name>".
    Removed,
    /// A guest's time is over.
    GuestTimeOver,
    /// This phone's key for the home is gone: it must be added again.
    AddAgain,
}

impl From<LinkState> for HomeLink {
    fn from(state: LinkState) -> Self {
        match state {
            LinkState::NoHome => Self::NoHome,
            LinkState::Connecting => Self::Connecting,
            LinkState::Connected => Self::Connected,
            LinkState::Unreachable { attempts } => Self::Unreachable { attempts },
            LinkState::Removed => Self::Removed,
            LinkState::GuestTimeOver => Self::GuestTimeOver,
            LinkState::AddAgain => Self::AddAgain,
        }
    }
}

/// Joining a home.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export_to = "phone-shell/"))]
pub enum JoinStatus {
    Idle,
    /// A link is being used (from the scanner, the phone's camera app or,
    /// in development, the terminal).
    Joining,
    Done {
        outcome: JoinOutcome,
    },
}

/// How joining a home from the code went, in the words the page uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export_to = "phone-shell/"))]
pub enum JoinOutcome {
    /// "<name> is ready".
    Joined { home: String, name: String },
    /// "Someone else used this code".
    CodeUsed,
    /// "The code is no longer on screen: ask for a new one" (an old code,
    /// or "Add a phone" was closed on the wall panel).
    CodeGone,
    /// "This is not a VESTA code".
    NotVesta,
    /// "You need to be at home, on the same Wi-Fi" (the code points
    /// nowhere on this network, or the home did not answer).
    NotAtHome,
    /// The wall panel is busy: try again in a moment.
    Busy,
    /// The wall panel and this app do not understand each other: one of
    /// them needs an update.
    Outdated,
    /// "This phone could not be added": it could not keep its key for the
    /// home (a keystore that refused). The home was never asked, so nothing
    /// is left on it; scanning again may work.
    NotKept,
    /// "This phone could not be added", after the home had accepted it:
    /// the phone could not keep the home (its list could not be saved).
    /// The home lists a phone that will never connect, which only the
    /// home's side can remove (the protocol has no way for a phone to
    /// withdraw), so the page says to remove it from the panel's list.
    NotKeptListed,
    /// Anything else.
    Failed,
}

/// What the page is told when joining failed.
pub fn outcome_of(error: &PairError) -> JoinOutcome {
    match error {
        PairError::AlreadyUsed => JoinOutcome::CodeUsed,
        PairError::Refused | PairError::WindowClosed => JoinOutcome::CodeGone,
        // A code from a newer wall panel is a VESTA code all the same.
        PairError::Link(PayloadError::UnknownVersion) => JoinOutcome::Outdated,
        PairError::Link(_) => JoinOutcome::NotVesta,
        PairError::NotDirect | PairError::Unreachable => JoinOutcome::NotAtHome,
        PairError::Busy => JoinOutcome::Busy,
        PairError::Protocol => JoinOutcome::Outdated,
        PairError::Random(_) => JoinOutcome::Failed,
    }
}

/// Opaque handles for homes: a keyed hash of the home's key, so the page
/// never holds the key itself, and a home made to look like another (a
/// malicious code) cannot take its handle. New keys each run.
#[derive(Debug, Clone, Default)]
pub struct Handles(RandomState);

impl Handles {
    pub fn of(&self, hub: &EndpointId) -> String {
        format!("{:016x}", self.0.hash_one(hub.as_bytes()))
    }

    /// The one home with this handle; `None` when there is none (or, which
    /// does not happen in practice, more than one).
    pub fn find<'a>(&self, homes: &'a [HomeEntry], id: &str) -> Option<&'a HomeEntry> {
        let mut found = homes.iter().filter(|entry| self.of(&entry.home.hub) == id);
        match (found.next(), found.next()) {
            (Some(entry), None) => Some(entry),
            _ => None,
        }
    }
}

/// The page's view of the homes and the link (without the version).
#[allow(clippy::too_many_arguments)]
pub fn view(
    handles: &Handles,
    homes: &[HomeEntry],
    showing: Option<&EndpointId>,
    link: LinkState,
    long_way: bool,
    join: &JoinStatus,
    camera: Camera,
    dev_join: bool,
) -> PhoneState {
    let homes: Vec<PhoneHome> = homes
        .iter()
        .map(|entry| PhoneHome {
            id: handles.of(&entry.home.hub),
            name: entry.display_name().to_owned(),
            role: entry.home.role,
            guest_until: match entry.home.role {
                PhoneRole::Guest => entry.home.expires_at.map(|at| at.to_string()),
                _ => None,
            },
            reach: Reach::of(entry.home.relays.as_ref()),
        })
        .collect();
    let showing = showing.map(|hub| handles.of(hub));
    PhoneState {
        version: 0,
        homes,
        showing,
        link: link.into(),
        join: join.clone(),
        camera,
        dev_join,
        long_way: long_way && link == LinkState::Connected,
        invitations: None,
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;

    use ts_rs::{Config, TS};
    use vesta_link::client::Home;

    use super::*;

    fn entry(name: &str, role: PhoneRole) -> HomeEntry {
        HomeEntry {
            home: Home {
                hub: vesta_link::SecretKey::from_bytes(&[name.len() as u8; 32]).public(),
                home_id: format!("id-{name}"),
                home_name: name.to_owned(),
                role,
                expires_at: None,
                addrs: Vec::new(),
                lookup: None,
                relays: None,
            },
            name: None,
            added_at: "2026-01-01T00:00:00Z".parse().unwrap(),
            tie: None,
        }
    }

    /// Every way joining can fail has its own plain words on the page.
    #[test]
    fn join_outcomes() {
        let cases = [
            (PairError::AlreadyUsed, JoinOutcome::CodeUsed),
            (PairError::Refused, JoinOutcome::CodeGone),
            (PairError::WindowClosed, JoinOutcome::CodeGone),
            (
                PairError::Link(PayloadError::NotALink),
                JoinOutcome::NotVesta,
            ),
            (
                PairError::Link(PayloadError::Malformed),
                JoinOutcome::NotVesta,
            ),
            (
                PairError::Link(PayloadError::UnknownVersion),
                JoinOutcome::Outdated,
            ),
            (PairError::NotDirect, JoinOutcome::NotAtHome),
            (PairError::Unreachable, JoinOutcome::NotAtHome),
            (PairError::Busy, JoinOutcome::Busy),
            (PairError::Protocol, JoinOutcome::Outdated),
            (
                PairError::Random(vesta_link::RandomError),
                JoinOutcome::Failed,
            ),
        ];
        for (error, outcome) in cases {
            assert_eq!(outcome_of(&error), outcome, "{error:?}");
        }
        assert_eq!(
            serde_json::to_value(JoinStatus::Done {
                outcome: JoinOutcome::Joined {
                    home: "h".to_owned(),
                    name: "Casa".to_owned()
                }
            })
            .unwrap(),
            serde_json::json!({
                "status": "done",
                "outcome": { "outcome": "joined", "home": "h", "name": "Casa" }
            })
        );
        assert_eq!(
            serde_json::to_value(JoinOutcome::CodeUsed).unwrap(),
            serde_json::json!({ "outcome": "code_used" })
        );
        assert_eq!(
            serde_json::to_value(JoinOutcome::NotKeptListed).unwrap(),
            serde_json::json!({ "outcome": "not_kept_listed" })
        );
    }

    /// What `phone_scan` and `phone_camera` answer.
    #[test]
    fn scans_and_camera_access() {
        assert_eq!(
            serde_json::to_value(Scan::Read {
                outcome: JoinOutcome::CodeUsed
            })
            .unwrap(),
            serde_json::json!({ "result": "read", "outcome": { "outcome": "code_used" } })
        );
        for (scan, result) in [
            (Scan::UseSystem, "use_system"),
            (Scan::Cancelled, "cancelled"),
            (Scan::Refused, "refused"),
            (Scan::Failed, "failed"),
        ] {
            assert_eq!(
                serde_json::to_value(scan).unwrap(),
                serde_json::json!({ "result": result })
            );
        }
        for (access, word) in [
            (CameraAccess::Granted, "granted"),
            (CameraAccess::Ask, "ask"),
            (CameraAccess::Refused, "refused"),
        ] {
            assert_eq!(serde_json::to_value(access).unwrap(), word);
        }
        assert_eq!(serde_json::to_value(Camera::System).unwrap(), "system");
    }

    #[test]
    fn handles_are_opaque_stable_and_unambiguous() {
        let handles = Handles::default();
        let homes = [
            entry("Casa", PhoneRole::Member),
            entry("Pueblo", PhoneRole::Guest),
        ];
        let a = handles.of(&homes[0].home.hub);
        assert_eq!(a, handles.of(&homes[0].home.hub));
        assert_ne!(a, handles.of(&homes[1].home.hub));
        assert_eq!(a.len(), 16);
        assert!(!a.contains(&homes[0].home.hub.to_string()[..8]));
        assert_eq!(
            handles.find(&homes, &a).map(|e| e.home.home_name.as_str()),
            Some("Casa")
        );
        assert!(handles.find(&homes, "0000000000000000").is_none());
        // Another run, other handles.
        assert_ne!(Handles::default().of(&homes[0].home.hub), a);
        // The same home twice (never stored so): ambiguous, refused.
        let twice = [homes[0].clone(), homes[0].clone()];
        assert!(handles.find(&twice, &a).is_none());
    }

    /// What the phone says when it cannot reach a home follows what the
    /// home last told it: its relays, none (switched off), or nothing yet.
    #[test]
    fn reach_follows_what_the_home_last_told() {
        let relays = vesta_link::away::RelayList::parse(["https://relay.example"]).unwrap();
        assert_eq!(Reach::of(Some(&relays)), Reach::Anywhere);
        let none = vesta_link::away::RelayList::default();
        assert_eq!(Reach::of(Some(&none)), Reach::SwitchedOff);
        assert_eq!(Reach::of(None), Reach::HomeOnly);
    }

    #[test]
    fn view_of_the_homes_and_the_link() {
        let handles = Handles::default();
        let mut guest = entry("Pueblo", PhoneRole::Guest);
        guest.home.expires_at = Some("2026-02-01T10:00:00Z".parse().unwrap());
        let mut renamed = entry("Casa", PhoneRole::Admin);
        renamed.name = Some("Mi casa".to_owned());
        let homes = [renamed, guest];
        let state = view(
            &handles,
            &homes,
            Some(&homes[1].home.hub),
            LinkState::Unreachable { attempts: 3 },
            false,
            &JoinStatus::Idle,
            Camera::App,
            false,
        );
        assert_eq!(state.homes.len(), 2);
        assert_eq!(state.homes[0].name, "Mi casa");
        assert_eq!(state.homes[0].guest_until, None);
        assert_eq!(
            state.homes[1].guest_until.as_deref(),
            Some("2026-02-01T10:00:00Z")
        );
        assert_eq!(state.showing.as_deref(), Some(state.homes[1].id.as_str()));
        assert_eq!(state.link, HomeLink::Unreachable { attempts: 3 });
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(
            json["link"],
            serde_json::json!({ "state": "unreachable", "attempts": 3 })
        );
        assert_eq!(json["homes"][1]["role"], "guest");
        assert_eq!(json["camera"], "app");
        assert!(json["homes"][0].get("guest_until").is_none());

        let none = view(
            &handles,
            &[],
            None,
            LinkState::NoHome,
            false,
            &JoinStatus::Joining,
            Camera::None,
            true,
        );
        let json = serde_json::to_value(&none).unwrap();
        assert_eq!(json["camera"], "none");
        assert!(json.get("showing").is_none());
        assert_eq!(json["link"], serde_json::json!({ "state": "no_home" }));
        assert_eq!(json["join"], serde_json::json!({ "status": "joining" }));
        for (state, link) in [
            (LinkState::Removed, "removed"),
            (LinkState::GuestTimeOver, "guest_time_over"),
            (LinkState::AddAgain, "add_again"),
            (LinkState::Connected, "connected"),
            (LinkState::Connecting, "connecting"),
        ] {
            assert_eq!(
                serde_json::to_value(HomeLink::from(state)).unwrap()["state"],
                link
            );
        }
    }

    const TS_RS_HEADER: &str = "// This file was generated by [ts-rs]";

    /// Writes the bindings to `TS_RS_EXPORT_DIR/phone-shell/` with an `index.ts`
    /// barrel. Only the app built without `hub` (the phone's side) has
    /// these types; `cargo test --workspace --all-features` leaves the
    /// folder alone: its own `index.ts` is what tells `vesta-core`'s
    /// bindings test that the folder is another crate's.
    #[test]
    fn export_typescript_bindings() -> Result<(), Box<dyn Error>> {
        let cfg = Config::from_env();
        let dir = cfg.out_dir().join("phone-shell");
        if dir.exists() {
            for entry in fs::read_dir(&dir)? {
                let path = entry?.path();
                if fs::read_to_string(&path)?.starts_with(TS_RS_HEADER) {
                    fs::remove_file(&path)?;
                }
            }
        }
        // Not `export_all`: `PhoneRole` is vesta-core's, exported there.
        PhoneState::export(&cfg)?;
        PhoneHome::export(&cfg)?;
        Camera::export(&cfg)?;
        CameraAccess::export(&cfg)?;
        Scan::export(&cfg)?;
        HomeLink::export(&cfg)?;
        Reach::export(&cfg)?;
        JoinStatus::export(&cfg)?;
        JoinOutcome::export(&cfg)?;
        PhoneInvitation::export(&cfg)?;
        InvitationStep::export(&cfg)?;
        Arrival::export(&cfg)?;
        super::super::confirm::ConfirmOutcome::export(&cfg)?;
        super::super::confirm::TieState::export(&cfg)?;
        super::super::confirm::TieOutcome::export(&cfg)?;
        super::super::radio::RadioLend::export(&cfg)?;

        let mut modules = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            let source = fs::read_to_string(&path)?;
            if source.starts_with(TS_RS_HEADER) {
                assert!(!source.contains(": any"), "`any` in {}", path.display());
                if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
                    modules.push(stem.to_owned());
                }
            }
        }
        modules.sort();
        assert_eq!(
            modules,
            [
                "Arrival",
                "Camera",
                "CameraAccess",
                "ConfirmOutcome",
                "HomeLink",
                "InvitationStep",
                "JoinOutcome",
                "JoinStatus",
                "PhoneHome",
                "PhoneInvitation",
                "PhoneState",
                "RadioLend",
                "Reach",
                "Scan",
                "TieOutcome",
                "TieState"
            ]
        );
        let mut index = String::from(
            "// Generated by `cargo test -p vesta-app` (apps/tauri/src-tauri/src/phone, without `hub`).\n\
             // Do not edit. The phone's screens are defined once in Rust and exported with ts-rs.\n\n",
        );
        for module in &modules {
            index.push_str(&format!("export type * from \"./{module}\";\n"));
        }
        fs::write(dir.join("index.ts"), index)?;
        Ok(())
    }
}
