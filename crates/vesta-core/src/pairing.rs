//! "Add a phone": what the panel and the Hub say to each other about paired
//! phones and the pairing window, and the seam ([`PhoneLink`]) between the
//! Hub's API (`vesta-hub`) and the secure link (`vesta-link`): the list of
//! phones, the pairing window, and the streams paired phones open to use
//! the home ([`PhoneStream`]), on which the Hub serves its API.
//!
//! Protocol and threat model: `docs/architecture/pairing.md`. Nothing the
//! API serializes carries a key or a pairing secret: a phone is named by an
//! opaque id, and the pairing link only ever leaves the Hub as the QR code
//! drawn on its own screen ([`QrMatrix`]).

use std::fmt;
use std::pin::Pin;
use std::task::{Context, Poll};

use async_trait::async_trait;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use ts_rs::TS;

use crate::invitation::{
    InvitationAlert, InvitationList, InvitationMade, InvitationNotice, InviteRequest, Inviter,
    LetInResult,
};

/// Longest name of a phone, in characters ("Móvil de la abuela").
pub const MAX_PHONE_NAME_CHARS: usize = 40;

/// Trims, drops control characters and cuts to [`MAX_PHONE_NAME_CHARS`].
/// `None` when nothing is left. The one rule for a phone's name, wherever
/// it comes from: the name a phone suggests when it joins (`vesta-link`)
/// and the one the household types (the Hub refuses a typed name that this
/// would change, see [`typed_phone_name`]).
///
/// Characters nobody can see are dropped too, so one phone cannot be made
/// to look like another: the rule of [`crate::text::clean_name`], which
/// the names of things and rooms follow as well.
pub fn clean_phone_name(name: &str) -> Option<String> {
    crate::text::clean_name(name, MAX_PHONE_NAME_CHARS)
}

/// A name the household typed, trimmed; `None` when [`clean_phone_name`]
/// would change more than the spaces around it (an invisible or
/// text-reordering character, a control character, too long) or nothing
/// is left. Refused rather than cleaned: what is saved is what was typed.
pub fn typed_phone_name(name: &str) -> Option<String> {
    crate::text::typed_name(name, MAX_PHONE_NAME_CHARS)
}

/// A pairing window never stays open longer than this.
pub const MAX_PAIRING_WINDOW_SECS: u64 = 600;
/// How often the secret in the QR code is replaced while the window is open.
pub const PAIRING_SECRET_ROTATION_SECS: u64 = 30;

/// What a paired phone may do. Looked up on every request, never cached
/// per connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PhoneRole {
    /// A household member who can also change settings and add phones.
    Admin,
    /// Someone who lives here: can use everything, no settings.
    Member,
    /// A visitor, until [`Phone::expires_at`].
    Guest,
}

/// A phone, tablet or computer that was added to this home.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct Phone {
    /// Opaque and stable. Never the phone's key.
    pub id: String,
    /// What the household calls it, e.g. "Dad's phone".
    pub name: String,
    pub role: PhoneRole,
    pub added_at: Timestamp,
    /// Guests only: when their access ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
    /// Last time it talked to the home; absent if it never has since it
    /// was added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<Timestamp>,
    /// Connected to the home right now.
    pub connected: bool,
    /// Joined by invitation, from away: who invited it ("invited from …").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invited_by: Option<Inviter>,
    /// Joined by invitation: who typed the number that let it in (the
    /// panel or an admin's phone; it may differ from who invited it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub let_in_by: Option<Inviter>,
}

/// `GET /api/v1/phones`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
pub struct PhoneList {
    pub phones: Vec<Phone>,
}

/// `PATCH /api/v1/phones/{id}`: what the household may change about a phone.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct PhoneUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The settings PIN. Needed to rename anyone who is not a guest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
}

impl fmt::Debug for PhoneUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PhoneUpdate")
            .field("name", &self.name)
            .field("pin", &self.pin.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// `DELETE /api/v1/phones/{id}` body (optional): removing anyone who is
/// not a guest takes the settings PIN. In the body, so it never travels in
/// a URL (or a log line that prints one).
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct RemovePhone {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
    /// "Remove them too?": also every phone this one invited or let in and
    /// that is still listed. The PIN is needed if any of them is not a
    /// guest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invited_too: Option<bool>,
}

impl fmt::Debug for RemovePhone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemovePhone")
            .field("pin", &self.pin.as_ref().map(|_| "<redacted>"))
            .field("invited_too", &self.invited_too)
            .finish()
    }
}

/// Who the next phone is for. Fixed when the window opens, so a phone can
/// never ask for more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct PairingGrant {
    pub role: PhoneRole,
    /// Required for guests (when their access ends); ignored otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_until: Option<Timestamp>,
}

/// `POST /api/v1/pairing`: open the pairing window ("Add a phone").
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct OpenPairing {
    pub role: PhoneRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_until: Option<Timestamp>,
    /// The settings PIN. Needed for anyone who is not a guest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
}

impl OpenPairing {
    pub fn grant(&self) -> PairingGrant {
        PairingGrant {
            role: self.role,
            guest_until: self.guest_until,
        }
    }
}

impl fmt::Debug for OpenPairing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenPairing")
            .field("role", &self.role)
            .field("guest_until", &self.guest_until)
            .field("pin", &self.pin.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// `GET /api/v1/away`: using the home away from home (`away-from-home.md`,
/// sections 2 and 3). Admins only, like the other settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct UseAway {
    /// This home can be used away from home at all (it has relays to
    /// offer). `false` in development and tests: nothing to switch.
    pub offered: bool,
    /// "Use it away from home": on by default.
    pub on: bool,
    /// "Open doors only at home": off by default. Opening or unlocking from
    /// away is then refused.
    pub doors_only_at_home: bool,
}

/// `PUT /api/v1/away`: change either switch. Takes the settings PIN, like
/// every setting. In the body, so the PIN never travels in a URL.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct UseAwayChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doors_only_at_home: Option<bool>,
}

impl fmt::Debug for UseAwayChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UseAwayChange")
            .field("pin", &self.pin.as_ref().map(|_| "<redacted>"))
            .field("on", &self.on)
            .field("doors_only_at_home", &self.doors_only_at_home)
            .finish()
    }
}

/// `PUT /api/v1/settings-pin`: choose or change the settings PIN.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct SetPin {
    /// The PIN in use now; absent when none has been chosen yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    pub new: String,
}

impl fmt::Debug for SetPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SetPin(<redacted>)")
    }
}

/// A QR code as a square of modules. The Hub encodes it, so the panel
/// draws it with the theme's own colours and needs no encoder.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QrMatrix {
    /// Modules per side, without a quiet zone (the panel adds 4 modules of
    /// margin).
    pub size: u16,
    /// `size * size` characters, row by row: `1` dark, `0` light.
    pub modules: String,
}

impl fmt::Debug for QrMatrix {
    /// Only the size: the modules *are* the code (a pairing link, an app's
    /// sign-in code), so a stray `{:?}` in a log line must not print them.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QrMatrix")
            .field("size", &self.size)
            .field("modules", &"<redacted>")
            .finish()
    }
}

/// The open pairing window as the panel shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct PairingWindow {
    pub role: PhoneRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_until: Option<Timestamp>,
    /// The code to scan now.
    pub qr: QrMatrix,
    /// When `qr` is replaced: the panel asks again then. The previous code
    /// keeps working for one more rotation.
    pub rotates_at: Timestamp,
    /// When the window closes by itself.
    pub closes_at: Timestamp,
}

/// `GET /api/v1/pairing`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct PairingStatus {
    /// Absent while no window is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<PairingWindow>,
    /// A settings PIN has been chosen. Without one, the panel asks to
    /// choose it before adding anyone who is not a guest.
    pub pin_set: bool,
    /// There is a settings PIN (or this home must have one: it has phones
    /// of people who live here) but this Hub cannot check it: its record
    /// is missing, damaged or from a newer version. Nothing that needs the
    /// PIN can be done, and no new one can be chosen from the panel, until
    /// the owner fixes it (`docs/architecture/pairing.md`). `pin_set` is
    /// `true` then.
    pub pin_unknown: bool,
    /// Too many wrong PINs: no attempt is accepted before this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_retry_at: Option<Timestamp>,
    /// This home can add phones at all (false: the link is not running,
    /// e.g. a hub started without it).
    pub available: bool,
}

/// WebSocket: the list of phones changed (added, renamed, removed,
/// expired, connected or disconnected). Screens that show it reload
/// `GET /api/v1/phones`. Sent to admins only.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct PhonesChanged {
    /// The phone that just joined, so the panel can say "<name> added ·
    /// Undo" and every admin sees "<name> was added · Remove".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<Phone>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PairingAlertKind {
    /// A second phone presented a code that was already used: "Someone
    /// else used this code".
    CodeReused,
    /// The pairing window closed by itself (time limit).
    WindowClosed,
    /// The first settings PIN of this home was chosen.
    PinChosen,
    /// The settings PIN was changed.
    PinChanged,
    /// A phone used the home from away for the first time: "<name> was
    /// just used away from home for the first time". `phone` says which.
    UsedAway,
    /// An admin made an invitation (`invitation`, and `by` in a notice).
    InvitationMade,
    /// A phone answered an invitation: "A phone opened {{name}}'s
    /// invitation". Never who: the home cannot know.
    InvitationAnswered,
    /// Another phone tried an invitation that was already answered:
    /// "Someone else tried to use {{name}}'s invitation". Once per
    /// invitation.
    InvitationTriedAgain,
    /// The phone was let in (`phone`).
    InvitationLetIn,
    /// The phone was not let in (`reason`: refused, or three wrong
    /// numbers).
    InvitationNotLetIn,
    /// Its time ran out (`reason`: unanswered, or not let in in time).
    InvitationEnded,
    /// Cancelled (`reason`: by an admin, its phone removed, away switched
    /// off).
    InvitationCancelled,
    /// The home could not read its invitations when it started: every
    /// open one is gone.
    InvitationsLost,
    /// Some notices could not be kept (the Hub fell behind): what it says
    /// may be missing something.
    NoticesMissed,
    /// The settings PIN was typed on a phone, at home, so it can open
    /// doors again after its faces or fingerprints changed: "The settings
    /// PIN was typed on <name> so it can open doors again". `phone` says
    /// which.
    PhoneCheckAgain,
    /// A wrong settings PIN was typed on a phone, to set up its check
    /// again: "A wrong settings PIN was typed on <name>". `phone` says
    /// which.
    PhoneCheckWrongPin,
}

/// WebSocket: something about pairing (or the settings PIN) the people at
/// the panel and every admin must see. Sent to admins only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(optional_fields)]
pub struct PairingAlert {
    pub kind: PairingAlertKind,
    /// `code_reused`: the phone that used the code first, so the panel can
    /// offer to remove it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<Phone>,
    /// The `invitation_*` kinds: which invitation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation: Option<InvitationAlert>,
}

// ---------------------------------------------------------------------------
// The seam between the Hub's API and the link
// ---------------------------------------------------------------------------

/// The open window as the link reports it to the Hub. Holds the pairing
/// link (with its secret): the Hub turns it into a [`QrMatrix`] for its own
/// screen and never serializes or logs it. `Debug` does not print it.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingTicket {
    /// `https://<pairing domain>/p#<payload>`, see `pairing.md`.
    pub link: String,
    pub grant: PairingGrant,
    pub rotates_at: Timestamp,
    pub closes_at: Timestamp,
}

impl fmt::Debug for PairingTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingTicket")
            .field("link", &"<redacted>")
            .field("grant", &self.grant)
            .field("rotates_at", &self.rotates_at)
            .field("closes_at", &self.closes_at)
            .finish()
    }
}

/// What the link tells the Hub, so it can tell the admins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    /// A phone joined through the pairing window.
    PhoneAdded(Phone),
    /// The list changed in another way: renamed, removed, expired, or a
    /// phone connected or disconnected.
    PhonesChanged,
    /// A second phone presented a pairing code that was already used.
    /// `first` is the phone that used it, if it is still paired.
    CodeReused { first: Option<Phone> },
    /// The window closed by itself (time limit).
    WindowClosed,
    /// A phone reached the home from away for the first time (through the
    /// home's endpoint for away). Told once per phone.
    UsedAway(Phone),
    /// Something happened to an invitation (answered, let in, not let in,
    /// tried again, ended, cancelled, or all lost at start).
    Invitation(InvitationNotice),
}

/// Whether the home can be used away from home (`away-from-home.md`,
/// section 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwayState {
    /// This build has no relay to offer (development, tests, an older
    /// link): there is nothing to switch.
    NotOffered,
    /// The household's setting: on or off.
    Switched { on: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("no such phone")]
    UnknownPhone,
    #[error("a phone's name must have 1 to {MAX_PHONE_NAME_CHARS} characters")]
    InvalidName,
    #[error("a guest needs an end time in the future")]
    InvalidGrant,
    /// Could not save the list of phones; details stay in the Hub's log.
    #[error("could not save the list of phones")]
    Storage,
    /// The link is not running.
    #[error("the link is not running")]
    Unavailable,
    /// This build has no relay to offer: use away from home cannot be
    /// switched on.
    #[error("this home cannot be used away from home in this build")]
    AwayNotOffered,
    #[error("no such invitation")]
    UnknownInvitation,
    /// At most 4 at once.
    #[error("too many open invitations")]
    TooManyInvitations,
    /// Invitations need the home to be usable away from home (or its
    /// relay could not be reached just now).
    #[error("invitations need the home to be usable away from home")]
    InvitationsUnavailable,
    /// A home that keeps guests at home makes no guest invitation.
    #[error("guests cannot use this home from away")]
    GuestsAtHomeOnly,
    #[error("nobody has answered this invitation yet")]
    NotAnswered,
    #[error("this invitation has ended")]
    InvitationEnded,
    /// Let in or not let in already.
    #[error("this invitation has been decided already")]
    InvitationDecided,
    /// Not six digits: never counted as a wrong number.
    #[error("that is not a number of six digits")]
    NotANumber,
}

/// The secure link, as the Hub's API uses it: the list of paired phones
/// and the pairing window. Implemented by `vesta-link`; the Hub only ever
/// holds an `Arc<dyn PhoneLink>`.
///
/// Authorization (who may open a window, the settings PIN) is the Hub's
/// job and happens before these are called.
#[async_trait]
pub trait PhoneLink: Send + Sync + 'static {
    /// Every paired phone, oldest first. Expired guests are not listed.
    async fn phones(&self) -> Vec<Phone>;

    /// Opens the pairing window for `grant`, replacing an open one. It
    /// closes by itself after at most [`MAX_PAIRING_WINDOW_SECS`].
    async fn open_window(&self, grant: PairingGrant) -> Result<PairingTicket, LinkError>;

    /// The open window with the link to show now; `None` while closed.
    async fn window(&self) -> Option<PairingTicket>;

    /// Closes the window (the "Add a phone" screen was left). No-op when
    /// none is open.
    async fn close_window(&self);

    /// Renames a phone. The name is trimmed; see [`MAX_PHONE_NAME_CHARS`].
    async fn rename_phone(&self, id: &str, name: &str) -> Result<Phone, LinkError>;

    /// Removes a phone and closes its connections at once.
    async fn remove_phone(&self, id: &str) -> Result<(), LinkError>;

    /// Changes to tell the admins about. A receiver that lags should
    /// reload [`PhoneLink::phones`].
    fn subscribe(&self) -> broadcast::Receiver<LinkEvent>;

    /// The phone with this [`Phone::id`] as it is now: `None` once it was
    /// removed or its time as a guest ended. The Hub asks on every request
    /// a phone makes, so a role is never cached per connection. The default
    /// looks through [`PhoneLink::phones`].
    async fn phone(&self, id: &str) -> Option<Phone> {
        self.phones().await.into_iter().find(|phone| phone.id == id)
    }

    /// The streams paired phones open to this home, for the Hub to serve
    /// its API on. There is one receiver: the first call takes it, later
    /// calls get `None`. `None` as well for a link that carries no traffic
    /// (the default).
    fn take_streams(&self) -> Option<mpsc::Receiver<PhoneStream>> {
        None
    }

    /// The radios admin phones lend to a "Something new" flow of this home
    /// (`new-devices.md`, "The borrowed radio"), for the Hub to bind each
    /// to the flow it names. One receiver, as [`PhoneLink::take_streams`].
    /// The default: this link carries none.
    fn take_radios(&self) -> Option<mpsc::Receiver<LentRadio>> {
        None
    }

    /// What the household calls the home now, for the link to tell every
    /// phone that joins from here on ("(home name) is ready"). The Hub
    /// calls it when it starts and whenever the name changes (the first
    /// run names a new home after the link started), always with a name:
    /// until the home has one, the link keeps the name it was started
    /// with. Phones that joined before learn the new one from the Hub's
    /// API. The default does nothing.
    fn set_home_name(&self, _name: &str) {}

    /// Whether the home can be used away from home now. The default: this
    /// link has nothing to offer.
    async fn away(&self) -> AwayState {
        AwayState::NotOffered
    }

    /// Switches use away from home on or off, as the household chose (the
    /// Hub keeps the choice). Off: phones connected from away are told and
    /// let go; nothing leaves the home network. `Err` when there is
    /// nothing to switch or it could not be done. The default: nothing to
    /// switch.
    async fn switch_away(&self, _on: bool) -> Result<(), LinkError> {
        Err(LinkError::AwayNotOffered)
    }

    /// Makes an invitation (`invitations.md`) and opens its door. The
    /// Hub has checked who asks and the settings PIN. The link is in the
    /// answer only. The default: this link makes none.
    async fn invite(&self, _request: InviteRequest) -> Result<InvitationMade, LinkError> {
        Err(LinkError::InvitationsUnavailable)
    }

    /// The open invitations, oldest first. The default: none.
    async fn invitations(&self) -> InvitationList {
        InvitationList::default()
    }

    /// Cancels an invitation, whatever its state; its door closes at once.
    /// `by`: who cancels, for the notice.
    async fn cancel_invitation(&self, _id: &str, _by: &Inviter) -> Result<(), LinkError> {
        Err(LinkError::UnknownInvitation)
    }

    /// Lets in the phone that answered invitation `id` if `number` is the
    /// one shown on it. The Hub has checked the PIN first. Three wrong
    /// numbers and that phone is not let in. `by`: who typed it, kept with
    /// the phone and in the notice.
    async fn let_in(
        &self,
        _id: &str,
        _number: &str,
        _by: &Inviter,
    ) -> Result<LetInResult, LinkError> {
        Err(LinkError::UnknownInvitation)
    }

    /// Does not let in the phone that answered invitation `id`. `by`: who
    /// refused, for the notice.
    async fn refuse_invitation(&self, _id: &str, _by: &Inviter) -> Result<(), LinkError> {
        Err(LinkError::UnknownInvitation)
    }

    /// The ids of the phones the phone `id` invited or let in, and that
    /// are still listed. The default: none.
    async fn invited(&self, _id: &str) -> Vec<String> {
        Vec::new()
    }
}

/// What a [`PhoneStream`] carries: bytes in both directions.
pub trait StreamIo: AsyncRead + AsyncWrite + Send + Unpin + 'static {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> StreamIo for T {}

/// One stream a paired phone opened to this home, over a connection the
/// link has already authenticated: plain bytes both ways (the Hub serves
/// HTTP/1.1 and WebSocket upgrades on it), and the opaque id of the phone
/// that opened it. The phone's role is deliberately not part of it: look
/// it up with [`PhoneLink::phone`] for every request.
pub struct PhoneStream {
    phone_id: String,
    io: Box<dyn StreamIo>,
    away: bool,
}

impl PhoneStream {
    /// A stream `phone_id` opened; `from_away`: on a connection the phone
    /// made from away, through the home's endpoint for away (its relays,
    /// then perhaps a direct path), not on the home network. Said every
    /// time, never assumed: the rules for sensitive commands depend on it.
    pub fn new(phone_id: impl Into<String>, io: impl StreamIo, from_away: bool) -> Self {
        Self {
            phone_id: phone_id.into(),
            io: Box::new(io),
            away: from_away,
        }
    }

    /// The [`Phone::id`] of the phone that opened this stream.
    pub fn phone_id(&self) -> &str {
        &self.phone_id
    }

    /// Whether the phone opened it from away ([`PhoneStream::new`]).
    pub fn is_from_away(&self) -> bool {
        self.away
    }
}

impl fmt::Debug for PhoneStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PhoneStream")
            .field("phone_id", &self.phone_id)
            .field("away", &self.away)
            .finish_non_exhaustive()
    }
}

/// A radio an admin phone lends to one "Something new" flow of this home,
/// on the home network (`vesta/radio/1`). The link has checked the phone's
/// key and role; the Hub checks that the flow it names is that phone's,
/// then [accepts](LentRadio::accept) it with the filter the phone narrows
/// to, or drops it (the phone is told no).
pub struct LentRadio {
    phone_id: String,
    session: String,
    radio: std::sync::Arc<dyn crate::account::NearbyRadio>,
    answer: oneshot::Sender<(crate::account::RadioFilter, oneshot::Receiver<()>)>,
    ended: watch::Receiver<bool>,
}

/// The link's half of a [`LentRadio`]: the Hub's answer, and the end of
/// the lending to tell it. Dropped, the Hub hears the radio is gone.
pub struct RadioLending {
    answer: oneshot::Receiver<(crate::account::RadioFilter, oneshot::Receiver<()>)>,
    ended: watch::Sender<bool>,
}

impl LentRadio {
    /// A lending of `radio` by `phone_id` to the flow of `session`, and
    /// the link's half of it.
    pub fn new(
        phone_id: impl Into<String>,
        session: impl Into<String>,
        radio: std::sync::Arc<dyn crate::account::NearbyRadio>,
    ) -> (Self, RadioLending) {
        let (answer_tx, answer_rx) = oneshot::channel();
        let (ended_tx, ended_rx) = watch::channel(false);
        (
            Self {
                phone_id: phone_id.into(),
                session: session.into(),
                radio,
                answer: answer_tx,
                ended: ended_rx,
            },
            RadioLending {
                answer: answer_rx,
                ended: ended_tx,
            },
        )
    }

    /// The [`Phone::id`] of the phone lending it.
    pub fn phone_id(&self) -> &str {
        &self.phone_id
    }

    /// The sign-in session the phone says the radio is for. Compare it in
    /// constant time: it is the session's only secret.
    pub fn session(&self) -> &str {
        &self.session
    }

    /// Yes: the phone narrows to `filter` (and its own rules) and the radio
    /// is usable. The lending lasts while the [`RadioLease`] is kept:
    /// dropping it ends it, whatever else holds the radio. `None` when the
    /// phone is already gone (its connection went while the Hub decided).
    pub fn accept(
        self,
        filter: crate::account::RadioFilter,
    ) -> Option<(std::sync::Arc<dyn crate::account::NearbyRadio>, RadioLease)> {
        if *self.ended.borrow() {
            return None;
        }
        let (hold, released) = oneshot::channel();
        self.answer.send((filter, released)).ok()?;
        Some((
            self.radio,
            RadioLease {
                _hold: hold,
                ended: self.ended,
            },
        ))
    }
}

impl fmt::Debug for LentRadio {
    /// Never the session: it is a secret.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LentRadio")
            .field("phone_id", &self.phone_id)
            .finish_non_exhaustive()
    }
}

impl RadioLending {
    /// The Hub's answer: the filter, and what resolves once the Hub lets
    /// the radio go. `None`: refused (or the Hub is gone).
    pub async fn accepted(
        &mut self,
    ) -> Option<(crate::account::RadioFilter, oneshot::Receiver<()>)> {
        (&mut self.answer).await.ok()
    }

    /// The phone stopped lending (also when this is dropped).
    pub fn end(&self) {
        self.ended.send_replace(true);
    }
}

impl Drop for RadioLending {
    fn drop(&mut self) {
        self.end();
    }
}

impl fmt::Debug for RadioLending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RadioLending")
    }
}

/// A radio bound to a flow: kept by the Hub for as long as the flow may
/// use it. Dropping it ends the lending.
pub struct RadioLease {
    _hold: oneshot::Sender<()>,
    ended: watch::Receiver<bool>,
}

impl RadioLease {
    /// Whether the phone already stopped lending.
    pub fn is_ended(&self) -> bool {
        *self.ended.borrow()
    }

    /// Resolves once the phone stopped lending (left the flow, locked,
    /// lost the home network), whoever waits for it.
    pub fn ended(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut ended = self.ended.clone();
        async move {
            // A sender dropped counts as ended too.
            let _ = ended.wait_for(|ended| *ended).await;
        }
    }
}

impl fmt::Debug for RadioLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RadioLease")
    }
}

impl AsyncRead for PhoneStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for PhoneStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut *self.io).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.io).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut *self.io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoRadio;

    #[async_trait]
    impl crate::account::NearbyRadio for NoRadio {
        async fn scan(
            &self,
            _listen: std::time::Duration,
        ) -> Result<Vec<crate::account::Advert>, crate::account::RadioError> {
            Ok(Vec::new())
        }

        async fn connect(
            &self,
            _advert: &str,
        ) -> Result<Box<dyn crate::account::GattLink>, crate::account::RadioError> {
            Err(crate::account::RadioError::OutOfReach)
        }
    }

    #[test]
    fn a_lending_already_gone_is_never_taken() {
        let filter = crate::account::RadioFilter::default();
        // The link gave up on it while the Hub decided.
        let (lent, lending) = LentRadio::new("phone", "session", std::sync::Arc::new(NoRadio));
        drop(lending);
        assert!(lent.accept(filter.clone()).is_none());
        // A live one is taken, and its lease says when the phone stops.
        let (lent, lending) = LentRadio::new("phone", "session", std::sync::Arc::new(NoRadio));
        assert!(
            !format!("{lent:?}").contains("session"),
            "never the session"
        );
        let (_, lease) = lent.accept(filter).unwrap();
        assert!(!lease.is_ended());
        lending.end();
        assert!(lease.is_ended());
    }

    #[test]
    fn debug_never_prints_a_code_or_a_pin() {
        let qr = QrMatrix {
            size: 2,
            modules: "1001".to_owned(),
        };
        let printed = format!("{qr:?}");
        assert!(printed.contains("size: 2"), "{printed}");
        assert!(!printed.contains("1001"), "{printed}");

        let open = OpenPairing {
            role: PhoneRole::Member,
            guest_until: None,
            pin: Some("2468".to_owned()),
        };
        assert!(!format!("{open:?}").contains("2468"));
        let set = SetPin {
            current: Some("2468".to_owned()),
            new: "1357".to_owned(),
        };
        let printed = format!("{set:?}");
        assert!(!printed.contains("2468") && !printed.contains("1357"));
        let update = PhoneUpdate {
            name: Some("Hall phone".to_owned()),
            pin: Some("2468".to_owned()),
        };
        let printed = format!("{update:?}");
        assert!(printed.contains("Hall phone") && !printed.contains("2468"));
        let remove = RemovePhone {
            pin: Some("2468".to_owned()),
            invited_too: Some(true),
        };
        assert!(!format!("{remove:?}").contains("2468"));
    }

    #[test]
    fn names_are_cleaned_of_what_nobody_can_see() {
        // Nothing invisible survives: zero-width, marks, joiners, tags.
        assert_eq!(
            clean_phone_name("Ha\u{200B}ll\u{200F} ph\u{2060}o\u{FEFF}ne\u{E0041}\u{00AD}")
                .as_deref(),
            Some("Hall phone")
        );
        assert_eq!(clean_phone_name("\u{200B}\u{200E}\u{FEFF}"), None);
        assert_eq!(
            clean_phone_name("  Hall phone\n").as_deref(),
            Some("Hall phone")
        );
        assert_eq!(
            clean_phone_name("Tel\u{0}e\u{7}fono").as_deref(),
            Some("Telefono")
        );
        // A name cannot reorder the sentence it is shown in.
        assert_eq!(
            clean_phone_name("\u{202E}enohp\u{202C} \u{2066}x\u{2069}").as_deref(),
            Some("enohp x")
        );
        assert_eq!(
            clean_phone_name("Móvil de la abuela").as_deref(),
            Some("Móvil de la abuela")
        );
        assert_eq!(clean_phone_name(" \t\u{202E} "), None);
        let long = "é".repeat(MAX_PHONE_NAME_CHARS + 10);
        assert_eq!(
            clean_phone_name(&long).map(|n| n.chars().count()),
            Some(MAX_PHONE_NAME_CHARS)
        );
    }

    #[test]
    fn a_typed_name_is_kept_as_typed_or_refused() {
        assert_eq!(
            typed_phone_name("  Robin's phone ").as_deref(),
            Some("Robin's phone")
        );
        let longest = "é".repeat(MAX_PHONE_NAME_CHARS);
        assert_eq!(typed_phone_name(&longest), Some(longest.clone()));
        for refused in [
            "",
            "   ",
            "a\nb",
            // Looks like "Sam's phone" in a list, is something else.
            "Sam's phone\u{200B}",
            "\u{202E}enohp s'maS",
            "Sam\u{2066}'s phone",
            &"x".repeat(MAX_PHONE_NAME_CHARS + 1),
        ] {
            assert_eq!(typed_phone_name(refused), None, "{refused:?}");
        }
    }
}
