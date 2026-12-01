//! The home's invitations (`docs/architecture/invitations.md`): what an
//! admin made and what each door saw, in memory and in `invitations.json`.
//!
//! - An invitation can be answered until its end (24 hours, whole
//!   minutes, the same as in its link), or a guest's end if that comes
//!   first.
//! - The first phone to complete a claim owns it; from then it waits up to
//!   24 hours for an admin, who lets it in by typing the number on that
//!   phone (three wrong numbers and it is not let in).
//! - Time is the wall clock, never earlier than the latest time this file
//!   has seen, and within a run the monotonic clock as well: setting the
//!   clock back keeps nothing open, and nothing that ended comes back
//!   (ended invitations leave the file).
//! - The file holds each door's secret key and the hash of each secret,
//!   never a secret itself. It is written to a temporary file, synced and
//!   renamed, mode `0600`, like `clients.json`. A claim is saved before the
//!   door reveals its value. A damaged file (or one from a newer version)
//!   drops every invitation in it, and the admins are told.
//!
//! All of it runs under the home's lock; the doors themselves are
//! `host/door.rs`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use iroh::{EndpointId, SecretKey};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use vesta_core::pairing::{PairingGrant, Phone, PhoneRole};

use crate::away::RelayList;
use crate::invite::{self, Number, Value};
use crate::payload::PairingSecret;
use crate::store::{INVITATIONS_FILE, Inviter, StoreError};
use crate::wire::Bytes;

/// Invitations open at once, per home: each is a door, an endpoint with a
/// connection to a relay.
pub const MAX_OPEN_INVITATIONS: usize = 4;

/// At most this many invitations kept at once, decided ones included: a
/// decided one keeps its door until its phone has read the answer (or for
/// a day), and only waiting ones count toward [`MAX_OPEN_INVITATIONS`], so
/// without this bound an admin's session with the PIN could keep making,
/// answering and refusing invitations, each leaving a door running.
pub const MAX_KEPT_INVITATIONS: usize = 2 * MAX_OPEN_INVITATIONS;
/// How long an invitation can be answered.
pub const ANSWER_WITHIN: SignedDuration = SignedDuration::from_hours(24);
/// How long the phone that answered waits for an admin, from its answer.
pub const LET_IN_WITHIN: SignedDuration = SignedDuration::from_hours(24);
/// Longest a guest by invitation may stay, whatever the PIN.
pub const MAX_INVITED_GUEST_STAY: SignedDuration = SignedDuration::from_hours(31 * 24);
/// Wrong numbers before the phone that answered is not let in.
pub const MAX_WRONG_NUMBERS: u8 = 3;
/// Version of `invitations.json`.
pub const INVITATIONS_SCHEMA_VERSION: u32 = 1;
/// How often the latest time seen reaches the file while invitations are
/// open and nothing else is saved.
const FLUSH_EVERY_SECS: i64 = 60;

/// What an admin asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    /// Who it is for, as the admin typed it ("Sam"): the invitation's name
    /// in the list, and the phone's name once let in.
    pub name: String,
    /// [`PhoneRole::Member`] or [`PhoneRole::Guest`]; never an admin.
    pub role: PhoneRole,
    /// A guest's end: required for a guest, at most 31 days ahead.
    pub guest_until: Option<Timestamp>,
    /// Who makes it: the panel, or an admin's phone.
    pub by: Inviter,
}

/// An invitation just made. The link is in this answer only: never in a
/// list, a log or an event. `Debug` does not print it.
#[derive(Clone)]
pub struct MadeInvitation {
    pub id: String,
    /// `https://<pairing domain>/p#<payload>`, to send to the person.
    pub link: String,
    /// When it can no longer be answered.
    pub ends_at: Timestamp,
}

impl std::fmt::Debug for MadeInvitation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MadeInvitation")
            .field("id", &self.id)
            .field("link", &"<redacted>")
            .field("ends_at", &self.ends_at)
            .finish()
    }
}

/// An open invitation, as the panel lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitation {
    pub id: String,
    pub name: String,
    pub role: PhoneRole,
    pub guest_until: Option<Timestamp>,
    pub by: Inviter,
    pub made_at: Timestamp,
    /// When it ends if nothing else happens: its end while nobody has
    /// answered, then the end of the wait for an admin.
    pub ends_at: Timestamp,
    pub state: InvitationState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvitationState {
    /// Nobody has answered it yet.
    Open,
    /// A phone answered it: an admin can let it in with the number on it.
    Answered { at: Timestamp },
    /// Let in; its door closes once the phone first connects to the home.
    LetIn { phone_id: String },
    /// Not let in; its door closes once that phone has been told.
    NotLetIn,
}

/// Why an invitation was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelReason {
    /// An admin cancelled it.
    ByAdmin,
    /// The phone that made it was removed.
    InviterRemoved,
    /// The home can no longer be reached away from home.
    AwayOff,
}

/// What happened to an invitation, for the Hub to tell the admins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvitationEvent {
    /// A phone answered it ("A phone opened {{name}}'s invitation").
    Answered { id: String, name: String },
    /// Another phone (or the same one again) tried it after it was
    /// answered. Raised once per invitation, however often it is tried.
    TriedAgain { id: String, name: String },
    /// An admin let the phone in (`by`: the panel or which admin phone).
    LetIn {
        id: String,
        name: String,
        phone: Phone,
        by: Option<Inviter>,
    },
    /// The phone was not let in: an admin said no, or the third number was
    /// wrong (`wrong_numbers`); `by` whoever did.
    NotLetIn {
        id: String,
        name: String,
        wrong_numbers: bool,
        by: Option<Inviter>,
    },
    /// Its time is over: nobody answered it, or (`answered`) the phone that
    /// did was not let in in time.
    Ended {
        id: String,
        name: String,
        answered: bool,
    },
    Cancelled {
        id: String,
        name: String,
        why: CancelReason,
        /// Who cancelled it, when someone did.
        by: Option<Inviter>,
    },
    /// `invitations.json` could not be read when the home started
    /// (damaged, or written by a newer version): every invitation in it is
    /// gone, and their doors never answer again.
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InviteError {
    /// The home cannot be reached away from home (switched off), its relay
    /// could not be reached, or the link is not running.
    #[error("invitations need the home to be reachable away from home")]
    Unavailable,
    #[error("there are already {MAX_OPEN_INVITATIONS} open invitations")]
    TooMany,
    /// An admin, a guest without an end, or one too far or in the past.
    #[error("an invitation is for someone who lives here, or a guest for at most 31 days")]
    InvalidGrant,
    /// The home keeps guests at home (`GuestReach::AtHome`).
    #[error("guests cannot use this home from away")]
    GuestsAtHomeOnly,
    #[error("an invitation needs the name of the person it is for")]
    InvalidName,
    #[error("could not save the invitations")]
    Storage,
    #[error("no such invitation")]
    Unknown,
    #[error("nobody has answered this invitation yet")]
    NotAnswered,
    #[error("this invitation has ended")]
    Ended,
    /// Let in or not let in already.
    #[error("this invitation has been decided already")]
    Decided,
    /// Not six digits: never counted as a wrong number.
    #[error("that is not a number of six digits")]
    NotANumber,
}

/// What typing a number did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LetInOutcome {
    /// The number matched: the phone is one of the home's.
    LetIn(Phone),
    /// Not the number on that phone; `tries_left` more before it is not
    /// let in.
    WrongNumber { tries_left: u8 },
    /// The third wrong number: the phone was not let in.
    NotLetIn,
}

// The Hub's view (`vesta_core::PhoneLink`): the same things in its API
// types.

impl Invitation {
    /// As the Hub's API shows it.
    pub(super) fn api(&self) -> vesta_core::Invitation {
        vesta_core::Invitation {
            id: self.id.clone(),
            name: self.name.clone(),
            role: self.role,
            guest_until: self.guest_until,
            by: self.by.clone(),
            made_at: self.made_at,
            ends_at: self.ends_at,
            state: match &self.state {
                InvitationState::Open => vesta_core::InvitationState::Open,
                InvitationState::Answered { at } => {
                    vesta_core::InvitationState::Answered { at: *at }
                }
                InvitationState::LetIn { phone_id } => vesta_core::InvitationState::LetIn {
                    phone_id: phone_id.clone(),
                },
                InvitationState::NotLetIn => vesta_core::InvitationState::NotLetIn,
            },
        }
    }
}

impl InvitationEvent {
    /// What the Hub is told (`LinkEvent::Invitation`).
    pub(super) fn notice(&self) -> vesta_core::InvitationNotice {
        use vesta_core::{InvitationAlert, InvitationReason, PairingAlertKind};
        let alert = |id: &str, name: &str, reason| {
            Some(InvitationAlert {
                id: id.to_owned(),
                name: name.to_owned(),
                reason,
            })
        };
        let (kind, invitation, phone) = match self {
            Self::Answered { id, name } => (
                PairingAlertKind::InvitationAnswered,
                alert(id, name, None),
                None,
            ),
            Self::TriedAgain { id, name } => (
                PairingAlertKind::InvitationTriedAgain,
                alert(id, name, None),
                None,
            ),
            Self::LetIn {
                id, name, phone, ..
            } => (
                PairingAlertKind::InvitationLetIn,
                alert(id, name, None),
                Some(phone.clone()),
            ),
            Self::NotLetIn {
                id,
                name,
                wrong_numbers,
                ..
            } => (
                PairingAlertKind::InvitationNotLetIn,
                alert(
                    id,
                    name,
                    Some(if *wrong_numbers {
                        InvitationReason::WrongNumbers
                    } else {
                        InvitationReason::Refused
                    }),
                ),
                None,
            ),
            Self::Ended { id, name, answered } => (
                PairingAlertKind::InvitationEnded,
                alert(
                    id,
                    name,
                    Some(if *answered {
                        InvitationReason::NotLetInInTime
                    } else {
                        InvitationReason::Unanswered
                    }),
                ),
                None,
            ),
            Self::Cancelled { id, name, why, .. } => (
                PairingAlertKind::InvitationCancelled,
                alert(
                    id,
                    name,
                    Some(match why {
                        CancelReason::ByAdmin => InvitationReason::ByAdmin,
                        CancelReason::InviterRemoved => InvitationReason::InviterRemoved,
                        CancelReason::AwayOff => InvitationReason::AwayOff,
                    }),
                ),
                None,
            ),
            Self::Lost => (PairingAlertKind::InvitationsLost, None, None),
        };
        vesta_core::InvitationNotice {
            kind,
            invitation,
            phone,
            by: self.by(),
        }
    }

    /// Who did it, when someone did.
    fn by(&self) -> Option<Inviter> {
        match self {
            Self::LetIn { by, .. } | Self::NotLetIn { by, .. } | Self::Cancelled { by, .. } => {
                by.clone()
            }
            _ => None,
        }
    }

    /// The same, done by `who`.
    pub(super) fn done_by(mut self, who: Option<Inviter>) -> Self {
        match &mut self {
            Self::LetIn { by, .. } | Self::NotLetIn { by, .. } | Self::Cancelled { by, .. } => {
                *by = who;
            }
            _ => {}
        }
        self
    }
}

impl From<InviteError> for vesta_core::LinkError {
    fn from(err: InviteError) -> Self {
        use vesta_core::LinkError;
        match err {
            InviteError::Unavailable => LinkError::InvitationsUnavailable,
            InviteError::TooMany => LinkError::TooManyInvitations,
            InviteError::InvalidGrant => LinkError::InvalidGrant,
            InviteError::GuestsAtHomeOnly => LinkError::GuestsAtHomeOnly,
            InviteError::InvalidName => LinkError::InvalidName,
            InviteError::Storage => LinkError::Storage,
            InviteError::Unknown => LinkError::UnknownInvitation,
            InviteError::NotAnswered => LinkError::NotAnswered,
            InviteError::Ended => LinkError::InvitationEnded,
            InviteError::Decided => LinkError::InvitationDecided,
            InviteError::NotANumber => LinkError::NotANumber,
        }
    }
}

impl From<LetInOutcome> for vesta_core::LetInResult {
    fn from(outcome: LetInOutcome) -> Self {
        match outcome {
            LetInOutcome::LetIn(phone) => Self::LetIn { phone },
            LetInOutcome::WrongNumber { tries_left } => Self::WrongNumber { tries_left },
            LetInOutcome::NotLetIn => Self::NotLetIn,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct InvitationsFile {
    schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest_time: Option<Timestamp>,
    invitations: Vec<Stored>,
}

/// One invitation as stored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Stored {
    pub id: String,
    /// The door's secret key. Never leaves this file and the door.
    door_key: Bytes<32>,
    /// SHA-256 of the invitation's secret: the secret itself is never kept.
    secret_hash: Bytes<32>,
    pub name: String,
    pub role: PhoneRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_until: Option<Timestamp>,
    pub by: Inviter,
    pub made_at: Timestamp,
    /// When it can no longer be answered (a whole minute, as in its link).
    pub answer_by: Timestamp,
    /// The relays in its link: the door's, kept for a restart.
    pub relays: RelayList,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claim: Option<Claim>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outcome: Option<Outcome>,
}

/// The phone that answered.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Claim {
    /// Its key for the home, proven by TLS when it claimed.
    key: EndpointId,
    door_value: Bytes<{ invite::VALUE_LEN }>,
    phone_value: Bytes<{ invite::VALUE_LEN }>,
    at: Timestamp,
    #[serde(default)]
    wrong: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Outcome {
    LetIn { phone_id: String },
    NotLetIn { wrong_numbers: bool },
}

impl Stored {
    /// A new invitation: its secret only as a hash.
    pub fn new(
        id: String,
        door_key: &SecretKey,
        secret: &PairingSecret,
        invite: &Invite,
        made_at: Timestamp,
        answer_by: Timestamp,
        relays: RelayList,
    ) -> Self {
        Self {
            id,
            door_key: Bytes(door_key.to_bytes()),
            secret_hash: Bytes(hash(secret)),
            name: invite.name.clone(),
            role: invite.role,
            guest_until: invite
                .guest_until
                .filter(|_| invite.role == PhoneRole::Guest),
            by: invite.by.clone(),
            made_at,
            answer_by,
            relays,
            claim: None,
            outcome: None,
        }
    }

    pub fn door_key(&self) -> SecretKey {
        SecretKey::from_bytes(&self.door_key.0)
    }

    pub fn door(&self) -> EndpointId {
        self.door_key().public()
    }

    fn grant(&self) -> PairingGrant {
        PairingGrant {
            role: self.role,
            guest_until: self.guest_until,
        }
    }

    /// When it ends if nothing else happens.
    fn end(&self) -> Timestamp {
        let end = match &self.claim {
            None => self.answer_by,
            Some(claim) => claim.at.saturating_add(LET_IN_WITHIN).unwrap_or(claim.at),
        };
        self.guest_until.map_or(end, |until| end.min(until))
    }

    fn secret_is(&self, secret: &PairingSecret) -> bool {
        bool::from(hash(secret).ct_eq(&self.secret_hash.0))
    }

    fn view(&self) -> Invitation {
        let state = match (&self.claim, &self.outcome) {
            (_, Some(Outcome::LetIn { phone_id })) => InvitationState::LetIn {
                phone_id: phone_id.clone(),
            },
            (_, Some(Outcome::NotLetIn { .. })) => InvitationState::NotLetIn,
            (Some(claim), None) => InvitationState::Answered { at: claim.at },
            (None, None) => InvitationState::Open,
        };
        Invitation {
            id: self.id.clone(),
            name: self.name.clone(),
            role: self.role,
            guest_until: self.guest_until,
            by: self.by.clone(),
            made_at: self.made_at,
            ends_at: self.end(),
            state,
        }
    }
}

fn hash(secret: &PairingSecret) -> [u8; 32] {
    Sha256::digest(secret.expose()).into()
}

/// An invitation in memory: as stored, and its end on the monotonic clock
/// of this run.
struct Entry {
    stored: Stored,
    mono_end: Duration,
    /// [`InvitationEvent::TriedAgain`] was raised for it in this run.
    tried_again: bool,
}

/// What a door may answer to someone showing the secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Seen {
    /// The secret is wrong, or the invitation is gone: no answer at all.
    Wrong,
    Ended,
    Used,
    /// Not for this key.
    Refused,
    /// What it is for.
    Offer {
        role: PhoneRole,
        guest_until: Option<Timestamp>,
        ends_at: Timestamp,
    },
}

/// What became of a claim at step 4 of the exchange.
pub(super) enum ClaimSaved {
    /// Saved: the door may reveal its value; the admins are told.
    Saved(InvitationEvent),
    /// Not this one's: what the door answers instead, and maybe an event.
    Refused(Seen, Option<InvitationEvent>),
    /// The save failed: the door reveals nothing, the invitation stays
    /// open.
    NotSaved,
}

/// What a door answers the phone that answered, asking for its status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum StatusNow {
    /// Not the phone that answered (or the invitation is gone): no answer.
    NotYours,
    /// The door's value, again (never printed).
    Waiting(Bytes<{ invite::VALUE_LEN }>),
    LetIn {
        role: PhoneRole,
        guest_until: Option<Timestamp>,
    },
    NotLetIn,
    Ended,
    /// Gone while its phone's question was held, before its end: cancelled.
    /// The door says nothing more, as a cancelled door does.
    Gone,
}

/// What a number typed for an invitation decided, before the phone is
/// added.
// Made once per number typed and taken apart at once: never stored.
#[allow(clippy::large_enum_variant)]
pub(super) enum Typed {
    /// The right number: add this key with this grant.
    Right {
        key: EndpointId,
        name: String,
        grant: PairingGrant,
        by: Inviter,
    },
    Wrong(LetInOutcome, Option<InvitationEvent>),
}

/// Every invitation of the home.
pub(super) struct Book {
    path: PathBuf,
    entries: Vec<Entry>,
    /// The latest time seen: time never counts as earlier.
    floor: Option<Timestamp>,
    /// The floor as last written.
    saved_floor: Option<Timestamp>,
    /// Memory holds a removal the file does not: save again.
    retry: bool,
}

impl Book {
    /// Loads `invitations.json` from `dir`. The flag says the file could
    /// not be read (damaged, or from a newer version): every invitation in
    /// it is dropped.
    ///
    /// `latest` is the latest time the home has seen elsewhere (the list of
    /// phones keeps its own): time never counts as earlier than either.
    pub fn open(
        dir: &Path,
        clock: Timestamp,
        mono: Duration,
        latest: Option<Timestamp>,
    ) -> (Self, bool) {
        let path = dir.join(INVITATIONS_FILE);
        let (file, lost) = match std::fs::read(&path) {
            Ok(bytes) => match read(&bytes) {
                Some(file) => (Some(file), false),
                None => {
                    tracing::warn!(
                        "{INVITATIONS_FILE} could not be read: its invitations are dropped"
                    );
                    (None, true)
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (None, false),
            Err(err) => {
                tracing::warn!(
                    "could not read {INVITATIONS_FILE} ({err}): its invitations are dropped"
                );
                (None, true)
            }
        };
        let (latest_in_file, stored) = file.map_or((None, Vec::new()), |file| {
            (file.latest_time, file.invitations)
        });
        let floor = stored
            .iter()
            .flat_map(|s| [Some(s.made_at), s.claim.as_ref().map(|c| c.at)])
            .chain([latest_in_file, latest])
            .flatten()
            .max();
        let mut book = Self {
            path,
            entries: Vec::new(),
            floor,
            saved_floor: latest_in_file,
            retry: lost,
        };
        let now = book.observe(clock);
        book.entries = stored
            .into_iter()
            .map(|stored| Entry {
                mono_end: mono_end(&stored, now, mono),
                stored,
                tried_again: false,
            })
            .collect();
        (book, lost)
    }

    /// The clock, never earlier than a time already seen.
    pub fn observe(&mut self, clock: Timestamp) -> Timestamp {
        match self.floor {
            Some(floor) if floor > clock => floor,
            _ => {
                self.floor = Some(clock);
                clock
            }
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Invitations still waiting for their person or for an admin: nothing
    /// decided and their time not over. The home keeps at most
    /// [`MAX_OPEN_INVITATIONS`] of these. One already decided is spent,
    /// whatever its door still has to tell its phone, so it never stands
    /// in the way of a new one (the household could not cancel it).
    pub fn waiting(&self, clock: Timestamp, mono: Duration) -> usize {
        let now = self.floor.map_or(clock, |floor| floor.max(clock));
        self.entries
            .iter()
            .filter(|e| e.stored.outcome.is_none() && !self.over(e, now, mono))
            .count()
    }

    /// Room for one more: fewer than [`MAX_OPEN_INVITATIONS`] waiting, and
    /// fewer than [`MAX_KEPT_INVITATIONS`] kept, decided ones included.
    pub fn has_room(&self, clock: Timestamp, mono: Duration) -> bool {
        let now = self.floor.map_or(clock, |floor| floor.max(clock));
        let kept = self
            .entries
            .iter()
            .filter(|e| !self.over(e, now, mono))
            .count();
        self.waiting(clock, mono) < MAX_OPEN_INVITATIONS && kept < MAX_KEPT_INVITATIONS
    }

    fn over(&self, entry: &Entry, now: Timestamp, mono: Duration) -> bool {
        now >= entry.stored.end() || mono >= entry.mono_end
    }

    fn find(&self, id: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.stored.id == id)
    }

    pub fn get(&self, id: &str) -> Option<&Stored> {
        self.entries
            .iter()
            .find(|e| e.stored.id == id)
            .map(|e| &e.stored)
    }

    /// Every invitation as stored (to open their doors after a restart).
    pub fn all(&self) -> Vec<Stored> {
        self.entries.iter().map(|e| e.stored.clone()).collect()
    }

    /// The open invitations, oldest first.
    pub fn list(&mut self, clock: Timestamp, mono: Duration) -> Vec<Invitation> {
        let now = self.observe(clock);
        self.entries
            .iter()
            .filter(|e| !self.over(e, now, mono))
            .map(|e| e.stored.view())
            .collect()
    }

    /// The key of the phone that answered `id`, while one has and nothing
    /// has been decided.
    pub fn claimant(&self, id: &str) -> Option<EndpointId> {
        self.get(id).and_then(|s| s.claim.as_ref()).map(|c| c.key)
    }

    /// Whether `key` answered an invitation of this home that is still
    /// kept: one key never holds two.
    pub fn claimed_by(&self, key: &EndpointId) -> bool {
        self.entries
            .iter()
            .any(|e| e.stored.claim.as_ref().is_some_and(|c| c.key == *key))
    }

    /// Keeps a new invitation: saved first, then kept in memory.
    pub fn insert(
        &mut self,
        stored: Stored,
        clock: Timestamp,
        mono: Duration,
    ) -> Result<(), StoreError> {
        let now = self.observe(clock);
        self.entries.push(Entry {
            mono_end: mono_end(&stored, now, mono),
            stored,
            tried_again: false,
        });
        if let Err(err) = self.save() {
            self.entries.pop();
            return Err(err);
        }
        Ok(())
    }

    /// Someone shows `secret` for `id`, to look at it or before claiming
    /// it. `refused`: their key may not claim (the home's, a door's, one of
    /// its phones', a removed one, one that answered another invitation).
    pub fn seen(
        &mut self,
        id: &str,
        secret: &PairingSecret,
        remote: &EndpointId,
        refused: bool,
        clock: Timestamp,
        mono: Duration,
    ) -> (Seen, Option<InvitationEvent>) {
        let now = self.observe(clock);
        let Some(at) = self.find(id) else {
            return (Seen::Wrong, None);
        };
        if !self.entries[at].stored.secret_is(secret) {
            return (Seen::Wrong, None);
        }
        if self.over(&self.entries[at], now, mono) {
            return (Seen::Ended, None);
        }
        let entry = &mut self.entries[at];
        if let Some(claim) = &entry.stored.claim {
            // Answered: whoever this is, it is used. The admins hear of it
            // once, and only when it is another phone.
            if claim.key == *remote {
                return (Seen::Used, None);
            }
            let event = (!entry.tried_again).then(|| {
                entry.tried_again = true;
                InvitationEvent::TriedAgain {
                    id: entry.stored.id.clone(),
                    name: entry.stored.name.clone(),
                }
            });
            return (Seen::Used, event);
        }
        if refused {
            return (Seen::Refused, None);
        }
        (
            Seen::Offer {
                role: entry.stored.role,
                guest_until: entry.stored.guest_until,
                ends_at: entry.stored.end(),
            },
            None,
        )
    }

    /// Saves `remote` as the phone that answered `id`, with both values,
    /// **before** the door reveals its own. The first claim to get here
    /// wins; any later one is [`Seen::Used`].
    pub fn claim(
        &mut self,
        id: &str,
        remote: EndpointId,
        [door_value, phone_value]: [Value; 2],
        refused: bool,
        clock: Timestamp,
        mono: Duration,
    ) -> ClaimSaved {
        let now = self.observe(clock);
        let Some(at) = self.find(id) else {
            return ClaimSaved::Refused(Seen::Ended, None);
        };
        if self.over(&self.entries[at], now, mono) {
            return ClaimSaved::Refused(Seen::Ended, None);
        }
        let entry = &mut self.entries[at];
        if entry.stored.claim.is_some() {
            let event = (!entry.tried_again).then(|| {
                entry.tried_again = true;
                InvitationEvent::TriedAgain {
                    id: entry.stored.id.clone(),
                    name: entry.stored.name.clone(),
                }
            });
            return ClaimSaved::Refused(Seen::Used, event);
        }
        if refused {
            return ClaimSaved::Refused(Seen::Refused, None);
        }
        let before = entry.mono_end;
        entry.stored.claim = Some(Claim {
            key: remote,
            door_value: Bytes(door_value),
            phone_value: Bytes(phone_value),
            at: now,
            wrong: 0,
        });
        entry.mono_end = mono_end(&entry.stored, now, mono);
        let event = InvitationEvent::Answered {
            id: entry.stored.id.clone(),
            name: entry.stored.name.clone(),
        };
        if let Err(err) = self.save() {
            tracing::warn!("could not save an answer to an invitation: {err}");
            let entry = &mut self.entries[at];
            entry.stored.claim = None;
            entry.mono_end = before;
            return ClaimSaved::NotSaved;
        }
        ClaimSaved::Saved(event)
    }

    /// What the phone `remote` is told about `id`.
    pub fn status(
        &mut self,
        id: &str,
        remote: &EndpointId,
        clock: Timestamp,
        mono: Duration,
    ) -> StatusNow {
        let now = self.observe(clock);
        let Some(at) = self.find(id) else {
            return StatusNow::NotYours;
        };
        let entry = &self.entries[at];
        let Some(claim) = entry.stored.claim.as_ref().filter(|c| c.key == *remote) else {
            return StatusNow::NotYours;
        };
        match &entry.stored.outcome {
            Some(Outcome::LetIn { .. }) => StatusNow::LetIn {
                role: entry.stored.role,
                guest_until: entry.stored.guest_until,
            },
            Some(Outcome::NotLetIn { .. }) => StatusNow::NotLetIn,
            None if self.over(entry, now, mono) => StatusNow::Ended,
            None => StatusNow::Waiting(claim.door_value),
        }
    }

    /// When `id` stops waiting, by the wall clock and the monotonic one:
    /// what a door holding its phone's question remembers, to say "ended"
    /// rather than nothing once the invitation is swept away.
    pub fn ends(&self, id: &str) -> Option<(Timestamp, Duration)> {
        self.find(id)
            .map(|at| (self.entries[at].stored.end(), self.entries[at].mono_end))
    }

    /// The phone that was not let in has been told: the invitation is
    /// done, and its door closes.
    pub fn told_not_let_in(&mut self, id: &str) {
        if let Some(at) = self.find(id)
            && matches!(
                self.entries[at].stored.outcome,
                Some(Outcome::NotLetIn { .. })
            )
        {
            self.remove_at(at);
        }
    }

    /// The home saw the first connection of `key`: an invitation that let
    /// it in is done, and its door closes.
    pub fn connected(&mut self, key: &EndpointId) -> bool {
        let Some(at) = self.entries.iter().position(|e| {
            matches!(e.stored.outcome, Some(Outcome::LetIn { .. }))
                && e.stored.claim.as_ref().is_some_and(|c| c.key == *key)
        }) else {
            return false;
        };
        self.remove_at(at);
        true
    }

    /// Checks a typed number for `id`. A wrong one is counted (and saved);
    /// the third ends the claim.
    pub fn typed(
        &mut self,
        id: &str,
        number: &Number,
        clock: Timestamp,
        mono: Duration,
    ) -> Result<Typed, InviteError> {
        let now = self.observe(clock);
        let at = self.find(id).ok_or(InviteError::Unknown)?;
        let entry = &self.entries[at];
        if entry.stored.outcome.is_some() {
            return Err(InviteError::Decided);
        }
        if self.over(entry, now, mono) {
            return Err(InviteError::Ended);
        }
        let claim = entry
            .stored
            .claim
            .as_ref()
            .ok_or(InviteError::NotAnswered)?;
        let expected = invite::number(
            &entry.stored.door(),
            &claim.key,
            &claim.door_value.0,
            &claim.phone_value.0,
        );
        if expected.ct_eq(number) {
            return Ok(Typed::Right {
                key: claim.key,
                name: entry.stored.name.clone(),
                grant: entry.stored.grant(),
                by: entry.stored.by.clone(),
            });
        }
        let entry = &mut self.entries[at];
        let Some(claim) = entry.stored.claim.as_mut() else {
            return Err(InviteError::NotAnswered);
        };
        claim.wrong = claim.wrong.saturating_add(1);
        let wrong = claim.wrong;
        let result = if wrong >= MAX_WRONG_NUMBERS {
            entry.stored.outcome = Some(Outcome::NotLetIn {
                wrong_numbers: true,
            });
            Typed::Wrong(
                LetInOutcome::NotLetIn,
                Some(InvitationEvent::NotLetIn {
                    id: entry.stored.id.clone(),
                    name: entry.stored.name.clone(),
                    wrong_numbers: true,
                    by: None,
                }),
            )
        } else {
            Typed::Wrong(
                LetInOutcome::WrongNumber {
                    tries_left: MAX_WRONG_NUMBERS - wrong,
                },
                None,
            )
        };
        // Counted in memory whatever happens to the file: a wrong number is
        // never forgotten in this run.
        if let Err(err) = self.save() {
            tracing::warn!("could not save a wrong number for an invitation: {err}");
            self.retry = true;
        }
        Ok(result)
    }

    /// The phone of `id` was added as `phone_id`.
    pub fn let_in(&mut self, id: &str, phone_id: &str) {
        if let Some(at) = self.find(id) {
            self.entries[at].stored.outcome = Some(Outcome::LetIn {
                phone_id: phone_id.to_owned(),
            });
            if let Err(err) = self.save() {
                tracing::warn!("could not save an invitation let in: {err}");
                self.retry = true;
            }
        }
    }

    /// An admin said no to the phone that answered `id`.
    pub fn refuse(
        &mut self,
        id: &str,
        clock: Timestamp,
        mono: Duration,
    ) -> Result<InvitationEvent, InviteError> {
        let now = self.observe(clock);
        let at = self.find(id).ok_or(InviteError::Unknown)?;
        let entry = &self.entries[at];
        if entry.stored.outcome.is_some() {
            return Err(InviteError::Decided);
        }
        if self.over(entry, now, mono) {
            return Err(InviteError::Ended);
        }
        if entry.stored.claim.is_none() {
            return Err(InviteError::NotAnswered);
        }
        let entry = &mut self.entries[at];
        entry.stored.outcome = Some(Outcome::NotLetIn {
            wrong_numbers: false,
        });
        let event = InvitationEvent::NotLetIn {
            id: entry.stored.id.clone(),
            name: entry.stored.name.clone(),
            wrong_numbers: false,
            by: None,
        };
        if let Err(err) = self.save() {
            tracing::warn!("could not save an invitation not let in: {err}");
            self.retry = true;
        }
        Ok(event)
    }

    /// Cancels `id`: it is gone from memory at once, whether or not the
    /// file could be saved (retried by [`Book::flush`]).
    pub fn cancel(&mut self, id: &str, why: CancelReason) -> Option<InvitationEvent> {
        let at = self.find(id)?;
        let stored = self.remove_at(at);
        Some(InvitationEvent::Cancelled {
            id: stored.id,
            name: stored.name,
            why,
            by: None,
        })
    }

    /// Cancels every invitation `inviter` made.
    pub fn cancel_by(&mut self, inviter: &Inviter) -> Vec<InvitationEvent> {
        let ids: Vec<String> = self
            .entries
            .iter()
            .filter(|e| e.stored.by == *inviter)
            .map(|e| e.stored.id.clone())
            .collect();
        ids.iter()
            .filter_map(|id| self.cancel(id, CancelReason::InviterRemoved))
            .collect()
    }

    /// Cancels every invitation.
    pub fn cancel_all(&mut self, why: CancelReason) -> Vec<InvitationEvent> {
        let ids: Vec<String> = self.entries.iter().map(|e| e.stored.id.clone()).collect();
        ids.iter().filter_map(|id| self.cancel(id, why)).collect()
    }

    /// Drops every invitation whose time is over. Those nobody decided
    /// are announced as ended.
    pub fn sweep(&mut self, clock: Timestamp, mono: Duration) -> Vec<InvitationEvent> {
        let now = self.observe(clock);
        let mut events = Vec::new();
        let mut at = 0;
        while at < self.entries.len() {
            if self.over(&self.entries[at], now, mono) {
                let stored = self.remove_at(at);
                if stored.outcome.is_none() {
                    events.push(InvitationEvent::Ended {
                        answered: stored.claim.is_some(),
                        id: stored.id,
                        name: stored.name,
                    });
                }
            } else {
                at += 1;
            }
        }
        events
    }

    /// Writes what only memory holds: a removal or a count whose save
    /// failed, a file that could not be read at start, and, at most once a
    /// minute while any invitation is open, the latest time seen (so a
    /// restart with the clock set back gives no invitation its time
    /// again).
    pub fn flush(&mut self, clock: Timestamp) -> Result<(), StoreError> {
        let now = self.observe(clock);
        let due = self
            .saved_floor
            .is_none_or(|saved| now.duration_since(saved).as_secs() >= FLUSH_EVERY_SECS);
        if self.retry || (due && !self.entries.is_empty()) {
            self.save()?;
        }
        Ok(())
    }

    /// The last change could not be saved (it holds in memory, and is
    /// saved again by [`Book::flush`]).
    pub fn unsaved(&self) -> bool {
        self.retry
    }

    /// A restart after a crash between the two saves of letting a phone in
    /// (`clients.json` first): an answered invitation whose phone is
    /// already listed, as one invited (`listed` gives its id), counts as
    /// let in.
    pub fn reconcile(&mut self, listed: impl Fn(&EndpointId) -> Option<String>) {
        let mut changed = false;
        for entry in &mut self.entries {
            if entry.stored.outcome.is_none()
                && let Some(claim) = &entry.stored.claim
                && let Some(phone_id) = listed(&claim.key)
            {
                entry.stored.outcome = Some(Outcome::LetIn { phone_id });
                changed = true;
            }
        }
        if changed && let Err(err) = self.save() {
            tracing::warn!("could not save the invitations: {err}");
            self.retry = true;
        }
    }

    fn remove_at(&mut self, at: usize) -> Stored {
        let entry = self.entries.remove(at);
        if let Err(err) = self.save() {
            tracing::warn!("could not save the invitations: {err}");
            self.retry = true;
        }
        entry.stored
    }

    fn save(&mut self) -> Result<(), StoreError> {
        let file = InvitationsFile {
            schema_version: INVITATIONS_SCHEMA_VERSION,
            latest_time: self.floor,
            invitations: self.entries.iter().map(|e| e.stored.clone()).collect(),
        };
        let bytes = serde_json::to_vec_pretty(&file).map_err(|_| StoreError::Damaged {
            file: INVITATIONS_FILE,
        })?;
        crate::write_private(&self.path, &bytes).map_err(|source| StoreError::Io {
            file: INVITATIONS_FILE,
            source,
        })?;
        self.saved_floor = self.floor;
        self.retry = false;
        Ok(())
    }
}

/// The file, if this version can read all of it.
fn read(bytes: &[u8]) -> Option<InvitationsFile> {
    #[derive(Deserialize)]
    struct Version {
        schema_version: u32,
    }
    let version: Version = serde_json::from_slice(bytes).ok()?;
    if version.schema_version > INVITATIONS_SCHEMA_VERSION {
        return None;
    }
    serde_json::from_slice(bytes).ok()
}

/// The end of `stored` on the monotonic clock, from `now` on the wall
/// clock at `mono`.
fn mono_end(stored: &Stored, now: Timestamp, mono: Duration) -> Duration {
    let left = stored.end().duration_since(now);
    let left = Duration::try_from(left).unwrap_or(Duration::ZERO);
    mono.saturating_add(left)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn dir() -> PathBuf {
        let name: String = SecretKey::generate().public().as_bytes()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let dir = std::env::temp_dir().join(format!("vesta-invites-{name}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn t(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    const MONO: Duration = Duration::from_secs(1000);

    fn invitation(book: &mut Book, now: Timestamp) -> (Stored, PairingSecret) {
        let secret = PairingSecret::generate().unwrap();
        let invite = Invite {
            name: "Sam".to_owned(),
            role: PhoneRole::Member,
            guest_until: None,
            by: Inviter::Panel,
        };
        let stored = Stored::new(
            format!("inv-{}", book.len()),
            &SecretKey::generate(),
            &secret,
            &invite,
            now,
            now + ANSWER_WITHIN,
            RelayList::parse(["https://relay.example.org"]).unwrap(),
        );
        book.insert(stored.clone(), now, MONO).unwrap();
        (stored, secret)
    }

    /// The file holds the hash of the secret and the door's key, never the
    /// secret; a claim and its count survive a restart.
    #[test]
    fn a_claim_survives_a_restart() {
        let dir = dir();
        let now = t("2026-12-01T12:00:00Z");
        let (mut book, lost) = Book::open(&dir, now, MONO, None);
        assert!(!lost);
        let (stored, secret) = invitation(&mut book, now);
        let phone = SecretKey::generate().public();
        let (seen, _) = book.seen(&stored.id, &secret, &phone, false, now, MONO);
        assert!(matches!(seen, Seen::Offer { .. }));
        assert!(matches!(
            book.claim(&stored.id, phone, [[1; 16], [2; 16]], false, now, MONO),
            ClaimSaved::Saved(_)
        ));
        let text = std::fs::read_to_string(dir.join(INVITATIONS_FILE)).unwrap();
        let b64 = |bytes: &[u8]| {
            use base64::Engine;
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
        };
        assert!(!text.contains(&b64(secret.expose())));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(INVITATIONS_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let wrong = Number::parse("000000").unwrap();
        let wrong = if invite::number(&stored.door(), &phone, &[1; 16], &[2; 16]).ct_eq(&wrong) {
            Number::parse("000001").unwrap()
        } else {
            wrong
        };
        assert!(matches!(
            book.typed(&stored.id, &wrong, now, MONO).unwrap(),
            Typed::Wrong(LetInOutcome::WrongNumber { tries_left: 2 }, None)
        ));

        let (mut again, lost) = Book::open(&dir, now, Duration::ZERO, None);
        assert!(!lost);
        assert_eq!(
            again.status(&stored.id, &phone, now, Duration::ZERO),
            StatusNow::Waiting(Bytes([1; 16]))
        );
        assert!(matches!(
            again
                .typed(&stored.id, &wrong, now, Duration::ZERO)
                .unwrap(),
            Typed::Wrong(LetInOutcome::WrongNumber { tries_left: 1 }, None)
        ));
        let right = invite::number(&stored.door(), &phone, &[1; 16], &[2; 16]);
        assert!(matches!(
            again.typed(&stored.id, &right, now, Duration::ZERO).unwrap(),
            Typed::Right { key, .. } if key == phone
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only waiting invitations count toward the 4 the household sees, and
    /// decided ones still keeping a door are bounded too: making, answering
    /// and refusing over and over cannot keep more than 8 doors running.
    #[test]
    fn room_counts_waiting_ones_and_bounds_the_doors() {
        let (decided, waiting) = (dir(), dir());
        let now = t("2026-12-01T12:00:00Z");
        let (mut book, _) = Book::open(&decided, now, MONO, None);
        for _ in 0..MAX_KEPT_INVITATIONS {
            assert!(book.has_room(now, MONO));
            let (stored, _) = invitation(&mut book, now);
            let phone = SecretKey::generate().public();
            assert!(matches!(
                book.claim(&stored.id, phone, [[1; 16], [2; 16]], false, now, MONO),
                ClaimSaved::Saved(_)
            ));
            book.refuse(&stored.id, now, MONO).unwrap();
        }
        assert_eq!(book.waiting(now, MONO), 0);
        assert!(!book.has_room(now, MONO), "8 doors still kept");
        let _ = std::fs::remove_dir_all(&decided);

        // Four waiting: no room, whatever else is kept.
        let (mut book, _) = Book::open(&waiting, now, MONO, None);
        for _ in 0..MAX_OPEN_INVITATIONS {
            assert!(book.has_room(now, MONO));
            invitation(&mut book, now);
        }
        assert_eq!(book.waiting(now, MONO), MAX_OPEN_INVITATIONS);
        assert!(!book.has_room(now, MONO));
        let _ = std::fs::remove_dir_all(&waiting);
    }

    /// One claim per invitation: a second gets `Used`, the same key
    /// included, and the admins hear of it once.
    #[test]
    fn the_first_claim_wins_and_the_rest_are_told_once() {
        let dir = dir();
        let now = t("2026-12-01T12:00:00Z");
        let (mut book, _) = Book::open(&dir, now, MONO, None);
        let (stored, secret) = invitation(&mut book, now);
        let first = SecretKey::generate().public();
        let second = SecretKey::generate().public();
        assert!(matches!(
            book.claim(&stored.id, first, [[1; 16], [2; 16]], false, now, MONO),
            ClaimSaved::Saved(_)
        ));
        let again = book.claim(&stored.id, first, [[3; 16], [4; 16]], false, now, MONO);
        assert!(matches!(
            again,
            ClaimSaved::Refused(Seen::Used, Some(InvitationEvent::TriedAgain { .. }))
        ));
        let (seen, event) = book.seen(&stored.id, &secret, &second, false, now, MONO);
        assert_eq!((seen, event), (Seen::Used, None));
        // The values of the first claim stand.
        assert_eq!(
            book.status(&stored.id, &first, now, MONO),
            StatusNow::Waiting(Bytes([1; 16]))
        );
        assert_eq!(
            book.status(&stored.id, &second, now, MONO),
            StatusNow::NotYours
        );
        // A wrong secret is no answer at all.
        let wrong = PairingSecret::generate().unwrap();
        assert_eq!(
            book.seen(&stored.id, &wrong, &second, false, now, MONO).0,
            Seen::Wrong
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The wall clock set back keeps nothing open: the monotonic clock
    /// ends it as well. Once swept, an invitation never comes back.
    #[test]
    fn the_clock_set_back_keeps_nothing_open() {
        let dir = dir();
        let now = t("2026-12-01T12:00:00Z");
        let (mut book, _) = Book::open(&dir, now, MONO, None);
        let (stored, _) = invitation(&mut book, now);
        let back = t("2026-11-01T12:00:00Z");
        let a_day_later = MONO + Duration::from_secs(24 * 3600);
        assert_eq!(book.list(back, MONO).len(), 1);
        assert!(book.list(back, a_day_later).is_empty());
        let events = book.sweep(back, a_day_later);
        assert!(matches!(
            &events[..],
            [InvitationEvent::Ended {
                answered: false,
                ..
            }]
        ));
        let (mut again, _) = Book::open(&dir, back, Duration::ZERO, None);
        assert!(again.get(&stored.id).is_none());
        assert!(again.list(back, Duration::ZERO).is_empty());
        // The latest time seen is kept: the clock read back is not believed.
        assert_eq!(again.observe(back), now);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A claim gives the admins 24 hours from the answer; a guest's end
    /// ends it sooner.
    #[test]
    fn the_end_follows_the_answer_and_the_guests_end() {
        let dir = dir();
        let now = t("2026-12-01T12:00:00Z");
        let (mut book, _) = Book::open(&dir, now, MONO, None);
        let (stored, _) = invitation(&mut book, now);
        let later = t("2026-12-02T11:00:00Z");
        assert!(matches!(
            book.claim(
                &stored.id,
                SecretKey::generate().public(),
                [[1; 16], [2; 16]],
                false,
                later,
                MONO,
            ),
            ClaimSaved::Saved(_)
        ));
        let listed = book.list(later, MONO);
        assert_eq!(listed[0].ends_at, t("2026-12-03T11:00:00Z"));
        assert!(matches!(listed[0].state, InvitationState::Answered { .. }));

        let guest = Stored::new(
            "guest".to_owned(),
            &SecretKey::generate(),
            &PairingSecret::generate().unwrap(),
            &Invite {
                name: "Visitor".to_owned(),
                role: PhoneRole::Guest,
                guest_until: Some(t("2026-12-02T11:30:00Z")),
                by: Inviter::Panel,
            },
            now,
            now + ANSWER_WITHIN,
            RelayList::parse(["https://relay.example.org"]).unwrap(),
        );
        book.insert(guest, now, MONO).unwrap();
        let ends: Vec<Timestamp> = book.list(later, MONO).iter().map(|i| i.ends_at).collect();
        assert!(ends.contains(&t("2026-12-02T11:30:00Z")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A damaged file, or one from a newer version, drops every invitation
    /// and says so; the next save writes a good file.
    #[test]
    fn a_damaged_file_drops_them_all() {
        let now = t("2026-12-01T12:00:00Z");
        for content in [
            &b"{ not json"[..],
            br#"{"schema_version":2,"invitations":[]}"#,
            br#"{"schema_version":1,"invitations":[{"id":"x"}]}"#,
        ] {
            let dir = dir();
            std::fs::write(dir.join(INVITATIONS_FILE), content).unwrap();
            let (mut book, lost) = Book::open(&dir, now, MONO, None);
            assert!(lost);
            assert_eq!(book.len(), 0);
            book.flush(now).unwrap();
            let (_, lost) = Book::open(&dir, now, MONO, None);
            assert!(!lost);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Three wrong numbers and the phone is not let in; nothing more can be
    /// typed.
    #[test]
    fn three_wrong_numbers_and_it_is_over() {
        let dir = dir();
        let now = t("2026-12-01T12:00:00Z");
        let (mut book, _) = Book::open(&dir, now, MONO, None);
        let (stored, _) = invitation(&mut book, now);
        let phone = SecretKey::generate().public();
        assert!(matches!(
            book.claim(&stored.id, phone, [[1; 16], [2; 16]], false, now, MONO),
            ClaimSaved::Saved(_)
        ));
        let right = invite::number(&stored.door(), &phone, &[1; 16], &[2; 16]);
        let wrong = (0..3)
            .map(|n| Number::parse(&format!("00000{n}")).unwrap())
            .find(|n| !n.ct_eq(&right))
            .unwrap();
        for left in [2, 1] {
            assert!(matches!(
                book.typed(&stored.id, &wrong, now, MONO).unwrap(),
                Typed::Wrong(LetInOutcome::WrongNumber { tries_left }, None) if tries_left == left
            ));
        }
        assert!(matches!(
            book.typed(&stored.id, &wrong, now, MONO).unwrap(),
            Typed::Wrong(
                LetInOutcome::NotLetIn,
                Some(InvitationEvent::NotLetIn {
                    wrong_numbers: true,
                    ..
                })
            )
        ));
        assert!(matches!(
            book.typed(&stored.id, &right, now, MONO),
            Err(InviteError::Decided)
        ));
        assert_eq!(
            book.status(&stored.id, &phone, now, MONO),
            StatusNow::NotLetIn
        );
        book.told_not_let_in(&stored.id);
        assert!(book.get(&stored.id).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
