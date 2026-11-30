//! Inviting someone who isn't here (`docs/architecture/invitations.md`):
//! the Hub's API types, and what the link reports about invitations.
//!
//! | Route (admins only) | Body → answer |
//! |---|---|
//! | `GET /api/v1/invitations` | → [`InvitationList`] |
//! | `POST /api/v1/invitations` | [`MakeInvitation`] (the settings PIN always) → [`InvitationMade`], the link in it and nowhere else |
//! | `DELETE /api/v1/invitations/{id}` | → `204` (no PIN: it only takes access away) |
//! | `POST /api/v1/invitations/{id}/let-in` | [`LetInRequest`] (the PIN first, then the number) → [`LetInResult`] |
//! | `POST /api/v1/invitations/{id}/refuse` | → `204` (no PIN) |
//! | `GET /api/v1/notices` | → [`NoticeList`], with what this viewer has seen |
//! | `POST /api/v1/notices/seen` | [`SeenNotices`] → `204` (no PIN) |

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::pairing::{PairingAlertKind, Phone, PhoneRole};

/// Who made an invitation, and so who invited a phone that joined by it:
/// someone at the wall panel, or an admin's phone (by its opaque id).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Inviter {
    /// Someone at the wall panel.
    Panel,
    /// An admin's phone: its [`Phone::id`]. It may have been removed since.
    Phone { id: String },
}

/// `POST /api/v1/invitations`: invite one person, by name, as someone who
/// lives here or as a guest for at most 31 days. Never an admin.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct MakeInvitation {
    /// Who it is for, as typed ("Sam"): the invitation's name, and the
    /// phone's once it is let in.
    pub name: String,
    pub role: PhoneRole,
    /// Required for a guest: when their access ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_until: Option<Timestamp>,
    /// The settings PIN: always needed to invite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
}

impl fmt::Debug for MakeInvitation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MakeInvitation")
            .field("name", &self.name)
            .field("role", &self.role)
            .field("guest_until", &self.guest_until)
            .field("pin", &self.pin.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// An invitation as the household sees it. Never its link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct Invitation {
    pub id: String,
    pub name: String,
    pub role: PhoneRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_until: Option<Timestamp>,
    pub by: Inviter,
    pub made_at: Timestamp,
    /// When it ends if nothing else happens: its end while nobody has
    /// answered, then the end of the wait for an admin.
    pub ends_at: Timestamp,
    pub state: InvitationState,
}

/// Where an invitation stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum InvitationState {
    /// Nobody has answered it yet.
    Open,
    /// A phone answered it: an admin can let it in with the number on it.
    Answered { at: Timestamp },
    /// Let in, as this phone.
    LetIn { phone_id: String },
    /// Not let in.
    NotLetIn,
}

/// `GET /api/v1/invitations`: the open ones, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
pub struct InvitationList {
    pub invitations: Vec<Invitation>,
}

/// The answer to the admin who made an invitation: the only place its link
/// ever appears. `Debug` does not print it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct InvitationMade {
    pub invitation: Invitation,
    /// `https://<pairing domain>/p#<payload>`: to send to the person.
    pub link: String,
}

impl fmt::Debug for InvitationMade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InvitationMade")
            .field("invitation", &self.invitation)
            .field("link", &"<redacted>")
            .finish()
    }
}

/// `POST /api/v1/invitations/{id}/let-in`: the settings PIN, then the
/// number the invited person reads out.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct LetInRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
    /// Six digits, spaces allowed between them.
    pub number: String,
}

impl fmt::Debug for LetInRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LetInRequest")
            .field("pin", &self.pin.as_ref().map(|_| "<redacted>"))
            .field("number", &"<redacted>")
            .finish()
    }
}

/// What typing the number did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum LetInResult {
    /// The number matched: this phone is one of the home's.
    LetIn { phone: Phone },
    /// Not the number on that phone; `tries_left` more before it is not
    /// let in.
    WrongNumber { tries_left: u8 },
    /// The third wrong number: that phone was not let in.
    NotLetIn,
}

/// The invitation an alert or a notice is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct InvitationAlert {
    pub id: String,
    /// Who it was for, as the admin typed it.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<InvitationReason>,
}

/// Why an invitation ended the way it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum InvitationReason {
    /// Not let in: an admin said no.
    Refused,
    /// Not let in: three wrong numbers.
    WrongNumbers,
    /// Ended: nobody answered it.
    Unanswered,
    /// Ended: a phone answered it and nobody let it in in time.
    NotLetInInTime,
    /// Cancelled by an admin.
    ByAdmin,
    /// Cancelled: the phone that made it was removed.
    InviterRemoved,
    /// Cancelled: the home can no longer be reached away from home.
    AwayOff,
}

/// What the link reports about an invitation (inside
/// [`crate::LinkEvent::Invitation`]). The Hub keeps it as a notice and
/// tells the admins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvitationNotice {
    /// One of the `invitation_*` kinds.
    pub kind: PairingAlertKind,
    /// `None` only for [`PairingAlertKind::InvitationsLost`].
    pub invitation: Option<InvitationAlert>,
    /// [`PairingAlertKind::InvitationLetIn`]: the phone let in.
    pub phone: Option<Phone>,
    /// Who did it, when someone did: who made it, let the phone in,
    /// refused it or cancelled it (the panel or an admin's phone).
    pub by: Option<Inviter>,
}

/// What a link is asked to make (the Hub has checked who asks and the
/// PIN).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteRequest {
    pub name: String,
    pub role: PhoneRole,
    pub guest_until: Option<Timestamp>,
    pub by: Inviter,
}

/// Something the household must see about phones and invitations, kept by
/// the Hub until each viewer has marked it seen, for 30 days at most.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct Notice {
    pub id: String,
    pub kind: PairingAlertKind,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation: Option<InvitationAlert>,
    /// The phone it is about (let in, used from away), as it was named
    /// then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<NoticePhone>,
    /// Who did it, when someone at the panel or an admin's phone did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Inviter>,
    /// This viewer (the panel, or this admin phone) marked it seen.
    pub seen: bool,
}

/// A phone in a notice: its id, and its name at the time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct NoticePhone {
    pub id: String,
    pub name: String,
}

/// `GET /api/v1/notices`: newest first.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
pub struct NoticeList {
    pub notices: Vec<Notice>,
}

/// `POST /api/v1/notices/seen`: marks these notices seen for this viewer
/// only (the panel, or this admin phone); every notice when `ids` is
/// absent.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct SeenNotices {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn debug_never_prints_a_link_a_pin_or_a_number() {
        let make = MakeInvitation {
            name: "Sam".to_owned(),
            role: PhoneRole::Member,
            guest_until: None,
            pin: Some("4321".to_owned()),
        };
        let let_in = LetInRequest {
            pin: Some("4321".to_owned()),
            number: "481273".to_owned(),
        };
        let made = InvitationMade {
            invitation: Invitation {
                id: "i".to_owned(),
                name: "Sam".to_owned(),
                role: PhoneRole::Member,
                guest_until: None,
                by: Inviter::Panel,
                made_at: Timestamp::UNIX_EPOCH,
                ends_at: Timestamp::UNIX_EPOCH,
                state: InvitationState::Open,
            },
            link: "https://pair.usevesta.com/p#SECRET".to_owned(),
        };
        let text = format!("{make:?} {let_in:?} {made:?}");
        for secret in ["4321", "481273", "SECRET"] {
            assert!(!text.contains(secret), "{text}");
        }
    }

    #[test]
    fn the_wire_forms() {
        assert_eq!(
            serde_json::to_value(Inviter::Phone { id: "p".to_owned() }).unwrap(),
            serde_json::json!({ "by": "phone", "id": "p" })
        );
        assert_eq!(
            serde_json::to_value(Inviter::Panel).unwrap(),
            serde_json::json!({ "by": "panel" })
        );
        assert_eq!(
            serde_json::to_value(LetInResult::WrongNumber { tries_left: 2 }).unwrap(),
            serde_json::json!({ "result": "wrong_number", "tries_left": 2 })
        );
        assert_eq!(
            serde_json::to_value(InvitationState::Answered {
                at: Timestamp::UNIX_EPOCH
            })
            .unwrap(),
            serde_json::json!({ "state": "answered", "at": "1970-01-01T00:00:00Z" })
        );
    }
}
