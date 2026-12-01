//! [`MemoryLink`]: a [`PhoneLink`] without a network, for tests and for
//! `vesta-hubd --dev` (the real one is `vesta-link`).
//!
//! It keeps the phones in memory and opens pairing windows that behave
//! like real ones from the panel's point of view: a random secret that
//! changes every [`PAIRING_SECRET_ROTATION_SECS`], a link shaped like a
//! real pairing link, and a time limit. No phone can actually join: the
//! link points nowhere. [`MemoryLink::join`] and [`MemoryLink::reuse_code`]
//! play the phone's part instead, and [`MemoryLink::open_stream`] plays a
//! paired phone opening a stream to the home: the Hub serves its API on it
//! exactly as on a real link's streams.
//!
//! Invitations follow the real link's rules as the Hub sees them: made only
//! while use away from home is on and by a phone still listed, at most 4
//! open (a decided one counts until it ends, as a real door stays open
//! until its phone is told), cancelled when the phone that made one is
//! removed or away is switched off, three wrong numbers; and they announce
//! the same events. Nobody can answer one: [`MemoryLink::answer`] plays the
//! invited phone, and says the number it would show.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tokio::io::DuplexStream;
use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;
use vesta_core::pairing::LentRadio;
use vesta_core::{
    AwayState, Invitation, InvitationAlert, InvitationList, InvitationMade, InvitationNotice,
    InvitationReason, InvitationState, InviteRequest, Inviter, LetInResult, LinkError, LinkEvent,
    MAX_PAIRING_WINDOW_SECS, PAIRING_SECRET_ROTATION_SECS, PairingAlertKind, PairingGrant,
    PairingTicket, Phone, PhoneLink, PhoneRole, PhoneStream, Timestamp, async_trait,
    clean_phone_name, typed_phone_name,
};

/// Reserved for exactly this (RFC 2606): it never resolves, so a camera
/// that scans the code on a development screen opens nothing.
const LINK_PREFIX: &str = "https://pair.vesta.invalid/p#";
const WINDOW: Duration = Duration::from_secs(MAX_PAIRING_WINDOW_SECS);
const ROTATION: Duration = Duration::from_secs(PAIRING_SECRET_ROTATION_SECS);
const SECRET_BYTES: usize = 16;
const EVENTS_BUFFERED: usize = 1024;
/// Streams waiting for the Hub, like the real link's backlog.
const STREAMS_BUFFERED: usize = 64;
/// Lent radios waiting for the Hub.
const RADIOS_BUFFERED: usize = 4;
/// Bytes in flight each way on one in-memory stream.
const STREAM_BUFFER_BYTES: usize = 64 * 1024;
/// Invitations open at once, as on the real link.
const MAX_INVITATIONS: usize = 4;
/// Decided ones included, as the real link bounds the doors it keeps.
const MAX_KEPT_INVITATIONS: usize = 2 * MAX_INVITATIONS;
/// How long an invitation can be answered, then wait for an admin.
const INVITATION_DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// Wrong numbers before the phone that answered is not let in.
const MAX_WRONG_NUMBERS: u8 = 3;

fn random<const N: usize>() -> Result<[u8; N], LinkError> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| LinkError::Unavailable)?;
    Ok(bytes)
}

fn later(from: Timestamp, by: Duration) -> Timestamp {
    from.checked_add(by).unwrap_or(Timestamp::MAX)
}

struct Window {
    grant: PairingGrant,
    /// Tells this window from the one that replaced it.
    serial: u64,
    /// Stands in for the home's public key in the link.
    home: [u8; 32],
    secret: [u8; SECRET_BYTES],
    /// How many times the secret has been replaced.
    rotations: u32,
    opened: Instant,
    opened_at: Timestamp,
}

impl Window {
    fn ticket(&self) -> PairingTicket {
        // version ‖ home key ‖ secret ‖ one address hint (IPv4 + port),
        // like `pairing.md` describes; the address is a documentation one.
        let mut payload = Vec::with_capacity(1 + 32 + SECRET_BYTES + 6);
        payload.push(1);
        payload.extend_from_slice(&self.home);
        payload.extend_from_slice(&self.secret);
        payload.extend_from_slice(&[192, 0, 2, 10, 0x2e, 0xe0]);
        let closes_at = later(self.opened_at, WINDOW);
        let rotates_at = later(self.opened_at, ROTATION.saturating_mul(self.rotations + 1));
        PairingTicket {
            link: format!("{LINK_PREFIX}{}", URL_SAFE_NO_PAD.encode(payload)),
            grant: self.grant,
            rotates_at: rotates_at.min(closes_at),
            closes_at,
        }
    }
}

#[derive(Default)]
struct State {
    phones: Vec<Phone>,
    next_phone: u64,
    window: Option<Window>,
    windows_opened: u64,
    /// The last phone that joined through the open window.
    joined: Option<String>,
    /// Use away from home: `None` when this link offers none (the default),
    /// otherwise whether it is on.
    away: Option<bool>,
    invitations: Vec<Simulated>,
    next_invitation: u64,
}

/// An invitation and what only the link knows about it.
struct Simulated {
    invitation: Invitation,
    /// The number on the phone that answered.
    number: Option<String>,
    wrong: u8,
    tried_again: bool,
}

impl Simulated {
    fn over(&self, now: Timestamp) -> bool {
        now >= self.invitation.ends_at
    }

    fn alert(&self, reason: Option<InvitationReason>) -> Option<InvitationAlert> {
        Some(InvitationAlert {
            id: self.invitation.id.clone(),
            name: self.invitation.name.clone(),
            reason,
        })
    }
}

/// The event for something that happened to an invitation.
fn invitation_event(
    kind: PairingAlertKind,
    invitation: Option<InvitationAlert>,
    phone: Option<Phone>,
    by: Option<Inviter>,
) -> LinkEvent {
    LinkEvent::Invitation(InvitationNotice {
        kind,
        invitation,
        phone,
        by,
    })
}

struct Shared {
    state: Mutex<State>,
    events: broadcast::Sender<LinkEvent>,
    streams: mpsc::Sender<PhoneStream>,
    /// Until the Hub takes it.
    streams_rx: Mutex<Option<mpsc::Receiver<PhoneStream>>>,
    radios: mpsc::Sender<LentRadio>,
    /// Until the Hub takes it.
    radios_rx: Mutex<Option<mpsc::Receiver<LentRadio>>>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self, event: LinkEvent) {
        // No admin is listening: nothing to tell.
        let _ = self.events.send(event);
    }

    /// The open window, after closing it if its time is up and replacing
    /// its secret if a rotation is due.
    fn current(&self, state: &mut State) -> Option<PairingTicket> {
        let window = state.window.as_mut()?;
        let open_for = window.opened.elapsed();
        if open_for >= WINDOW {
            state.window = None;
            self.tell(LinkEvent::WindowClosed);
            return None;
        }
        let due = u32::try_from(open_for.as_secs() / ROTATION.as_secs()).unwrap_or(u32::MAX);
        if due > window.rotations {
            // Without randomness the old secret stays: no worse than late.
            if let Ok(secret) = random() {
                window.secret = secret;
            }
            window.rotations = due;
        }
        Some(window.ticket())
    }
}

/// See the module docs. Cheap to clone: every clone is the same link.
#[derive(Clone)]
pub struct MemoryLink {
    shared: Arc<Shared>,
}

impl fmt::Debug for MemoryLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MemoryLink")
    }
}

impl Default for MemoryLink {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryLink {
    /// A home without phones.
    pub fn new() -> Self {
        Self::with_phones(Vec::new())
    }

    /// A home that already has `phones`.
    pub fn with_phones(phones: Vec<Phone>) -> Self {
        let (events, _) = broadcast::channel(EVENTS_BUFFERED);
        let (streams, streams_rx) = mpsc::channel(STREAMS_BUFFERED);
        let (radios, radios_rx) = mpsc::channel(RADIOS_BUFFERED);
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    phones,
                    ..State::default()
                }),
                events,
                streams,
                streams_rx: Mutex::new(Some(streams_rx)),
                radios,
                radios_rx: Mutex::new(Some(radios_rx)),
            }),
        }
    }

    /// Plays the paired phone `phone_id` opening one stream to the home
    /// (one HTTP connection through its app's proxy): the phone's end comes
    /// back, the Hub serves the other. `None` when that phone may not use
    /// the home now (not paired, removed, or a guest whose time is up), or
    /// when the Hub has too many streams waiting.
    pub fn open_stream(&self, phone_id: &str) -> Option<DuplexStream> {
        self.open_stream_from(phone_id, false)
    }

    /// [`MemoryLink::open_stream`], as a phone connected from away (through
    /// the home's endpoint for away) opens it; refused while use away from
    /// home is off, as the real link has no endpoint for away then.
    pub fn open_stream_from_away(&self, phone_id: &str) -> Option<DuplexStream> {
        if self.shared.state().away != Some(true) {
            return None;
        }
        self.open_stream_from(phone_id, true)
    }

    /// Plays a phone lending its radio to a flow, as the real link hands it
    /// over once the phone's key and role were checked (an admin's phone,
    /// on the home network): the Hub decides the rest. `Err` gives it back
    /// when the Hub has too many waiting.
    pub fn lend_radio(&self, lent: LentRadio) -> Result<(), LentRadio> {
        self.shared
            .radios
            .try_send(lent)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(lent) | mpsc::error::TrySendError::Closed(lent) => {
                    lent
                }
            })
    }

    /// Plays the real link telling the Hub that a phone used the home from
    /// away for the first time.
    pub fn tell_used_away(&self, phone: Phone) {
        self.shared.tell(LinkEvent::UsedAway(phone));
    }

    /// This link offers use away from home, `on` or off, as a real one with
    /// relays does.
    pub fn offer_away(&self, on: bool) {
        self.shared.state().away = Some(on);
    }

    fn open_stream_from(&self, phone_id: &str, away: bool) -> Option<DuplexStream> {
        let now = Timestamp::now();
        let paired = self
            .shared
            .state()
            .phones
            .iter()
            .any(|phone| phone.id == phone_id && listed(phone, now));
        if !paired {
            return None;
        }
        let (phone_end, home_end) = tokio::io::duplex(STREAM_BUFFER_BYTES);
        let stream = PhoneStream::new(phone_id, home_end, away);
        self.shared.streams.try_send(stream).ok()?;
        Some(phone_end)
    }

    /// Gives a phone another role (and, for a guest, another end time).
    /// There is no API for this yet. Unlike the real link, which closes a
    /// phone's connections when its role changes, this one leaves them
    /// open: tests use it to show that the Hub looks the role up for every
    /// request and every WebSocket message. `None` for an unknown phone.
    pub fn set_role(
        &self,
        id: &str,
        role: PhoneRole,
        guest_until: Option<Timestamp>,
    ) -> Option<Phone> {
        let changed = {
            let mut state = self.shared.state();
            let phone = state.phones.iter_mut().find(|phone| phone.id == id)?;
            phone.role = role;
            phone.expires_at = guest_until.filter(|_| role == PhoneRole::Guest);
            phone.clone()
        };
        self.shared.tell(LinkEvent::PhonesChanged);
        Some(changed)
    }

    /// Plays a phone scanning the code now: the window stays open with a
    /// new code, and the phone joins with what the window grants, under
    /// `name` (cleaned like the real link does, see
    /// [`vesta_core::clean_phone_name`]; "Phone" when nothing is left), and
    /// the admins hear about it. `None` when no window is open: nobody can
    /// join then.
    pub fn join(&self, name: &str) -> Option<Phone> {
        let mut state = self.shared.state();
        self.shared.current(&mut state)?;
        let grant = state.window.as_ref()?.grant;
        let name = clean_phone_name(name).unwrap_or_else(|| "Phone".to_owned());
        let now = Timestamp::now();
        state.next_phone += 1;
        let phone = Phone {
            id: format!("phone-{}", state.next_phone),
            name,
            role: grant.role,
            added_at: now,
            expires_at: grant.guest_until.filter(|_| grant.role == PhoneRole::Guest),
            last_seen_at: Some(now),
            connected: true,
            invited_by: None,
            let_in_by: None,
        };
        state.phones.push(phone.clone());
        state.joined = Some(phone.id.clone());
        // Like the real link: a used code leaves the screen at once.
        if let (Some(window), Ok(secret)) = (state.window.as_mut(), random()) {
            window.secret = secret;
        }
        drop(state);
        self.shared.tell(LinkEvent::PhoneAdded(phone.clone()));
        Some(phone)
    }

    /// Plays a second phone presenting a code that was already used: the
    /// admins get the alert, naming the phone that [`MemoryLink::join`]ed
    /// through this window if it is still there. `false` when no window is
    /// open.
    pub fn reuse_code(&self) -> bool {
        let mut state = self.shared.state();
        if self.shared.current(&mut state).is_none() {
            return false;
        }
        let first = state
            .joined
            .as_ref()
            .and_then(|id| state.phones.iter().find(|phone| phone.id == *id))
            .cloned();
        drop(state);
        self.shared.tell(LinkEvent::CodeReused { first });
        true
    }
}

impl MemoryLink {
    /// Plays a phone answering invitation `id` (or another phone, when one
    /// already has): the number it would show, or `None` when it is gone,
    /// over or answered already (then the admins hear "someone else tried",
    /// once).
    pub fn answer(&self, id: &str) -> Option<String> {
        let now = Timestamp::now();
        let mut state = self.shared.state();
        let simulated = state
            .invitations
            .iter_mut()
            .find(|simulated| simulated.invitation.id == id && !simulated.over(now))?;
        if simulated.invitation.state != InvitationState::Open {
            let first = !simulated.tried_again;
            simulated.tried_again = true;
            let alert = simulated.alert(None);
            drop(state);
            if first {
                self.shared.tell(invitation_event(
                    PairingAlertKind::InvitationTriedAgain,
                    alert,
                    None,
                    None,
                ));
            }
            return None;
        }
        let digits = random::<4>().ok()?;
        let number = format!("{:06}", u32::from_be_bytes(digits) % 1_000_000);
        simulated.number = Some(number.clone());
        simulated.invitation.state = InvitationState::Answered { at: now };
        simulated.invitation.ends_at = later(now, INVITATION_DAY)
            .min(simulated.invitation.guest_until.unwrap_or(Timestamp::MAX));
        let alert = simulated.alert(None);
        drop(state);
        self.shared.tell(invitation_event(
            PairingAlertKind::InvitationAnswered,
            alert,
            None,
            None,
        ));
        Some(number)
    }

    /// Cancels every invitation `matches` picks, telling why (and who).
    fn cancel_where(
        &self,
        why: InvitationReason,
        by: Option<&Inviter>,
        matches: impl Fn(&Invitation) -> bool,
    ) {
        let cancelled: Vec<Simulated> = {
            let mut state = self.shared.state();
            let (gone, kept) = std::mem::take(&mut state.invitations)
                .into_iter()
                .partition(|simulated| matches(&simulated.invitation));
            state.invitations = kept;
            gone
        };
        for simulated in cancelled {
            self.shared.tell(invitation_event(
                PairingAlertKind::InvitationCancelled,
                simulated.alert(Some(why)),
                None,
                by.cloned(),
            ));
        }
    }
}

fn listed(phone: &Phone, now: Timestamp) -> bool {
    phone.expires_at.is_none_or(|until| until > now)
}

#[async_trait]
impl PhoneLink for MemoryLink {
    async fn away(&self) -> AwayState {
        match self.shared.state().away {
            None => AwayState::NotOffered,
            Some(on) => AwayState::Switched { on },
        }
    }

    async fn switch_away(&self, on: bool) -> Result<(), LinkError> {
        {
            let mut state = self.shared.state();
            if state.away.is_none() {
                return Err(LinkError::AwayNotOffered);
            }
            state.away = Some(on);
        }
        if !on {
            self.cancel_where(InvitationReason::AwayOff, None, |_| true);
        }
        Ok(())
    }

    async fn invite(&self, request: InviteRequest) -> Result<InvitationMade, LinkError> {
        let now = Timestamp::now();
        let name = clean_phone_name(&request.name).ok_or(LinkError::InvalidName)?;
        let guest_until = match request.role {
            PhoneRole::Admin => return Err(LinkError::InvalidGrant),
            PhoneRole::Member => None,
            PhoneRole::Guest => Some(
                request
                    .guest_until
                    .filter(|until| *until > now)
                    .ok_or(LinkError::InvalidGrant)?,
            ),
        };
        let secret = random::<16>()?;
        let made = {
            let mut state = self.shared.state();
            if state.away != Some(true) {
                return Err(LinkError::InvitationsUnavailable);
            }
            // As the real link: a phone removed meanwhile invites nobody.
            if let Inviter::Phone { id } = &request.by
                && !state
                    .phones
                    .iter()
                    .any(|phone| phone.id == *id && listed(phone, now))
            {
                return Err(LinkError::InvitationsUnavailable);
            }
            state.invitations.retain(|simulated| !simulated.over(now));
            // As the real link: only those still waiting count.
            let waiting = state
                .invitations
                .iter()
                .filter(|simulated| {
                    matches!(
                        simulated.invitation.state,
                        InvitationState::Open | InvitationState::Answered { .. }
                    )
                })
                .count();
            if waiting >= MAX_INVITATIONS || state.invitations.len() >= MAX_KEPT_INVITATIONS {
                return Err(LinkError::TooManyInvitations);
            }
            state.next_invitation += 1;
            let invitation = Invitation {
                id: format!("invitation-{}", state.next_invitation),
                name,
                role: request.role,
                guest_until,
                by: request.by.clone(),
                made_at: now,
                ends_at: later(now, INVITATION_DAY).min(guest_until.unwrap_or(Timestamp::MAX)),
                state: InvitationState::Open,
            };
            state.invitations.push(Simulated {
                invitation: invitation.clone(),
                number: None,
                wrong: 0,
                tried_again: false,
            });
            let mut payload = vec![2u8];
            payload.extend_from_slice(&secret);
            InvitationMade {
                invitation,
                link: format!("{LINK_PREFIX}{}", URL_SAFE_NO_PAD.encode(payload)),
            }
        };
        self.shared.tell(invitation_event(
            PairingAlertKind::InvitationMade,
            Some(InvitationAlert {
                id: made.invitation.id.clone(),
                name: made.invitation.name.clone(),
                reason: None,
            }),
            None,
            Some(request.by),
        ));
        Ok(made)
    }

    async fn invitations(&self) -> InvitationList {
        let now = Timestamp::now();
        InvitationList {
            invitations: self
                .shared
                .state()
                .invitations
                .iter()
                .filter(|simulated| !simulated.over(now))
                .map(|simulated| simulated.invitation.clone())
                .collect(),
        }
    }

    async fn cancel_invitation(&self, id: &str, by: &Inviter) -> Result<(), LinkError> {
        if !self
            .shared
            .state()
            .invitations
            .iter()
            .any(|simulated| simulated.invitation.id == id)
        {
            return Err(LinkError::UnknownInvitation);
        }
        self.cancel_where(InvitationReason::ByAdmin, Some(by), |invitation| {
            invitation.id == id
        });
        Ok(())
    }

    async fn let_in(&self, id: &str, number: &str, by: &Inviter) -> Result<LetInResult, LinkError> {
        let typed: String = number.chars().filter(|c| !c.is_whitespace()).collect();
        if typed.len() != 6 || !typed.chars().all(|c| c.is_ascii_digit()) {
            return Err(LinkError::NotANumber);
        }
        let now = Timestamp::now();
        let mut state = self.shared.state();
        let at = state
            .invitations
            .iter()
            .position(|simulated| simulated.invitation.id == id)
            .ok_or(LinkError::UnknownInvitation)?;
        let simulated = &mut state.invitations[at];
        match simulated.invitation.state {
            InvitationState::Answered { .. } if simulated.over(now) => {
                return Err(LinkError::InvitationEnded);
            }
            InvitationState::Answered { .. } => {}
            InvitationState::Open => return Err(LinkError::NotAnswered),
            _ => return Err(LinkError::InvitationDecided),
        }
        if simulated.number.as_deref() != Some(typed.as_str()) {
            simulated.wrong += 1;
            if simulated.wrong < MAX_WRONG_NUMBERS {
                return Ok(LetInResult::WrongNumber {
                    tries_left: MAX_WRONG_NUMBERS - simulated.wrong,
                });
            }
            simulated.invitation.state = InvitationState::NotLetIn;
            let alert = simulated.alert(Some(InvitationReason::WrongNumbers));
            drop(state);
            self.shared.tell(invitation_event(
                PairingAlertKind::InvitationNotLetIn,
                alert,
                None,
                Some(by.clone()),
            ));
            return Ok(LetInResult::NotLetIn);
        }
        state.next_phone += 1;
        let id_number = state.next_phone;
        let simulated = &mut state.invitations[at];
        let phone = Phone {
            id: format!("phone-{id_number}"),
            name: simulated.invitation.name.clone(),
            role: simulated.invitation.role,
            added_at: now,
            expires_at: simulated.invitation.guest_until,
            last_seen_at: None,
            connected: false,
            invited_by: Some(simulated.invitation.by.clone()),
            let_in_by: Some(by.clone()),
        };
        simulated.invitation.state = InvitationState::LetIn {
            phone_id: phone.id.clone(),
        };
        let alert = simulated.alert(None);
        state.phones.push(phone.clone());
        drop(state);
        // Never `PhoneAdded`: the panel reads that as the phone that
        // scanned its code. The invitation's own alert announces it.
        self.shared.tell(LinkEvent::PhonesChanged);
        self.shared.tell(invitation_event(
            PairingAlertKind::InvitationLetIn,
            alert,
            Some(phone.clone()),
            Some(by.clone()),
        ));
        Ok(LetInResult::LetIn { phone })
    }

    async fn refuse_invitation(&self, id: &str, by: &Inviter) -> Result<(), LinkError> {
        let now = Timestamp::now();
        let alert = {
            let mut state = self.shared.state();
            let simulated = state
                .invitations
                .iter_mut()
                .find(|simulated| simulated.invitation.id == id)
                .ok_or(LinkError::UnknownInvitation)?;
            match simulated.invitation.state {
                InvitationState::Answered { .. } if simulated.over(now) => {
                    return Err(LinkError::InvitationEnded);
                }
                InvitationState::Answered { .. } => {}
                InvitationState::Open => return Err(LinkError::NotAnswered),
                _ => return Err(LinkError::InvitationDecided),
            }
            simulated.invitation.state = InvitationState::NotLetIn;
            simulated.alert(Some(InvitationReason::Refused))
        };
        self.shared.tell(invitation_event(
            PairingAlertKind::InvitationNotLetIn,
            alert,
            None,
            Some(by.clone()),
        ));
        Ok(())
    }

    async fn invited(&self, id: &str) -> Vec<String> {
        let now = Timestamp::now();
        let inviter = Inviter::Phone { id: id.to_owned() };
        self.shared
            .state()
            .phones
            .iter()
            .filter(|phone| {
                listed(phone, now)
                    && (phone.invited_by.as_ref() == Some(&inviter)
                        || phone.let_in_by.as_ref() == Some(&inviter))
            })
            .map(|phone| phone.id.clone())
            .collect()
    }

    async fn phones(&self) -> Vec<Phone> {
        let now = Timestamp::now();
        let state = self.shared.state();
        state
            .phones
            .iter()
            .filter(|phone| listed(phone, now))
            .cloned()
            .collect()
    }

    async fn open_window(&self, grant: PairingGrant) -> Result<PairingTicket, LinkError> {
        let opened_at = Timestamp::now();
        let grant = match grant.role {
            PhoneRole::Guest if grant.guest_until.is_some_and(|until| until > opened_at) => grant,
            PhoneRole::Guest => return Err(LinkError::InvalidGrant),
            role => PairingGrant {
                role,
                guest_until: None,
            },
        };
        let window = Window {
            grant,
            serial: 0,
            home: random()?,
            secret: random()?,
            rotations: 0,
            opened: Instant::now(),
            opened_at,
        };
        let (ticket, serial) = {
            let mut state = self.shared.state();
            state.windows_opened += 1;
            let serial = state.windows_opened;
            let ticket = window.ticket();
            state.window = Some(Window { serial, ..window });
            state.joined = None;
            (ticket, serial)
        };

        // Close it when its time is up, unless it was closed or replaced.
        let shared: Weak<Shared> = Arc::downgrade(&self.shared);
        tokio::spawn(async move {
            tokio::time::sleep(WINDOW).await;
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let mut state = shared.state();
            if state
                .window
                .as_ref()
                .is_some_and(|open| open.serial == serial)
            {
                state.window = None;
                drop(state);
                shared.tell(LinkEvent::WindowClosed);
            }
        });
        Ok(ticket)
    }

    async fn window(&self) -> Option<PairingTicket> {
        let mut state = self.shared.state();
        self.shared.current(&mut state)
    }

    async fn close_window(&self) {
        self.shared.state().window = None;
    }

    async fn rename_phone(&self, id: &str, name: &str) -> Result<Phone, LinkError> {
        let name = typed_phone_name(name).ok_or(LinkError::InvalidName)?;
        let now = Timestamp::now();
        let renamed = {
            let mut state = self.shared.state();
            let phone = state
                .phones
                .iter_mut()
                .find(|phone| phone.id == id && listed(phone, now))
                .ok_or(LinkError::UnknownPhone)?;
            phone.name = name;
            phone.clone()
        };
        self.shared.tell(LinkEvent::PhonesChanged);
        Ok(renamed)
    }

    async fn remove_phone(&self, id: &str) -> Result<(), LinkError> {
        {
            let mut state = self.shared.state();
            let index = state
                .phones
                .iter()
                .position(|phone| phone.id == id)
                .ok_or(LinkError::UnknownPhone)?;
            state.phones.remove(index);
        }
        self.shared.tell(LinkEvent::PhonesChanged);
        // Its open invitations end with it, as on the real link.
        let inviter = Inviter::Phone { id: id.to_owned() };
        self.cancel_where(InvitationReason::InviterRemoved, None, |invitation| {
            invitation.by == inviter
        });
        Ok(())
    }

    fn subscribe(&self) -> broadcast::Receiver<LinkEvent> {
        self.shared.events.subscribe()
    }

    fn take_streams(&self) -> Option<mpsc::Receiver<PhoneStream>> {
        self.shared
            .streams_rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn take_radios(&self) -> Option<mpsc::Receiver<LentRadio>> {
        self.shared
            .radios_rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member() -> PairingGrant {
        PairingGrant {
            role: PhoneRole::Member,
            guest_until: None,
        }
    }

    fn secret_of(ticket: &PairingTicket) -> Vec<u8> {
        let payload = URL_SAFE_NO_PAD
            .decode(ticket.link.strip_prefix(LINK_PREFIX).unwrap())
            .unwrap();
        assert_eq!(payload.len(), 1 + 32 + 16 + 6);
        assert_eq!(payload[0], 1, "payload version");
        payload[33..49].to_vec()
    }

    #[tokio::test(start_paused = true)]
    async fn the_secret_rotates_and_the_window_closes_by_itself() {
        let link = MemoryLink::new();
        let mut events = link.subscribe();
        assert!(link.window().await.is_none());
        assert!(link.join("Early").is_none(), "no window: nobody joins");

        let opened = link.open_window(member()).await.unwrap();
        assert!(opened.rotates_at < opened.closes_at);
        assert!(
            !format!("{opened:?}").contains("https://"),
            "Debug redacts the link"
        );
        let first = secret_of(&opened);
        assert_eq!(
            secret_of(&link.window().await.unwrap()),
            first,
            "stable between rotations"
        );

        tokio::time::advance(ROTATION).await;
        let rotated = link.window().await.unwrap();
        assert_ne!(secret_of(&rotated), first);
        assert!(rotated.rotates_at > opened.rotates_at);
        assert_eq!(rotated.closes_at, opened.closes_at);

        // Another window is another home key and secret; the role is its own.
        let other = link
            .open_window(PairingGrant {
                role: PhoneRole::Admin,
                guest_until: None,
            })
            .await
            .unwrap();
        assert_eq!(other.grant.role, PhoneRole::Admin);
        assert_ne!(other.link, rotated.link);

        tokio::time::sleep(WINDOW + Duration::from_secs(1)).await;
        assert!(link.window().await.is_none());
        assert_eq!(events.try_recv().unwrap(), LinkEvent::WindowClosed);
        assert!(
            events.try_recv().is_err(),
            "the replaced window closes silently"
        );
        assert!(!link.reuse_code());
    }

    #[tokio::test]
    async fn phones_join_with_what_the_window_grants() {
        let link = MemoryLink::new();
        let mut events = link.subscribe();
        let now = Timestamp::now();
        let guest = |until| PairingGrant {
            role: PhoneRole::Guest,
            guest_until: until,
        };
        assert_eq!(
            link.open_window(guest(None)).await.unwrap_err(),
            LinkError::InvalidGrant
        );
        assert_eq!(
            link.open_window(guest(Some(now))).await.unwrap_err(),
            LinkError::InvalidGrant
        );

        let until = later(now, Duration::from_secs(3600));
        link.open_window(guest(Some(until))).await.unwrap();
        let shown = link.window().await.unwrap().link;
        let phone = link.join("  Visitor's\u{202E} phone  ").unwrap();
        assert_ne!(
            link.window().await.unwrap().link,
            shown,
            "a used code is replaced"
        );
        assert_eq!(phone.name, "Visitor's phone");
        assert_eq!(
            (phone.role, phone.expires_at),
            (PhoneRole::Guest, Some(until))
        );
        assert_eq!(
            events.try_recv().unwrap(),
            LinkEvent::PhoneAdded(phone.clone())
        );
        assert!(link.reuse_code());
        assert_eq!(
            events.try_recv().unwrap(),
            LinkEvent::CodeReused {
                first: Some(phone.clone())
            }
        );

        let renamed = link.rename_phone(&phone.id, " Guest ").await.unwrap();
        assert_eq!(renamed.name, "Guest");
        assert_eq!(events.try_recv().unwrap(), LinkEvent::PhonesChanged);
        for bad in [
            "",
            "   ",
            "Guest\u{200B}",
            &"x".repeat(vesta_core::MAX_PHONE_NAME_CHARS + 1),
        ] {
            assert_eq!(
                link.rename_phone(&phone.id, bad).await.unwrap_err(),
                LinkError::InvalidName
            );
        }
        assert_eq!(
            link.rename_phone("nobody", "X").await.unwrap_err(),
            LinkError::UnknownPhone
        );
        assert_eq!(link.phones().await, [renamed]);

        link.remove_phone(&phone.id).await.unwrap();
        assert_eq!(
            link.remove_phone(&phone.id).await.unwrap_err(),
            LinkError::UnknownPhone
        );
        assert!(link.phones().await.is_empty());
        // The window is still open; the phone that used the code is gone.
        assert!(link.reuse_code());
        link.close_window().await;
        assert!(link.window().await.is_none());

        // A member window ignores a guest's end time.
        link.open_window(PairingGrant {
            role: PhoneRole::Member,
            guest_until: Some(until),
        })
        .await
        .unwrap();
        assert_eq!(link.join("").unwrap().expires_at, None);
    }

    /// As the real link: only invitations still waiting count toward the 4,
    /// and at most 8 are kept, decided ones included.
    #[tokio::test]
    async fn only_waiting_invitations_take_a_place_and_the_kept_ones_are_bounded() {
        let link = MemoryLink::with_phones(Vec::new());
        link.offer_away(true);
        let ask = || InviteRequest {
            name: "Sam".to_owned(),
            role: PhoneRole::Member,
            guest_until: None,
            by: Inviter::Panel,
        };
        // Made, answered and refused, eight times: none takes a place.
        for _ in 0..MAX_KEPT_INVITATIONS {
            let made = link.invite(ask()).await.unwrap();
            assert!(link.answer(&made.invitation.id).is_some());
            link.refuse_invitation(&made.invitation.id, &Inviter::Panel)
                .await
                .unwrap();
        }
        // Eight kept: no room, though none is waiting.
        assert_eq!(
            link.invite(ask()).await.unwrap_err(),
            LinkError::TooManyInvitations
        );

        let link = MemoryLink::with_phones(Vec::new());
        link.offer_away(true);
        let made = link.invite(ask()).await.unwrap();
        let number = link.answer(&made.invitation.id).unwrap();
        assert!(matches!(
            link.let_in(&made.invitation.id, &number, &Inviter::Panel)
                .await
                .unwrap(),
            LetInResult::LetIn { .. }
        ));
        // The one let in no longer counts: four more fit, the fifth does not.
        for _ in 0..MAX_INVITATIONS {
            link.invite(ask()).await.unwrap();
        }
        assert_eq!(
            link.invite(ask()).await.unwrap_err(),
            LinkError::TooManyInvitations
        );
    }

    #[tokio::test]
    async fn guests_whose_time_is_up_are_not_listed() {
        let now = Timestamp::now();
        let phone = |id: &str, expires_at| Phone {
            id: id.to_owned(),
            name: id.to_owned(),
            role: PhoneRole::Guest,
            added_at: now,
            expires_at,
            last_seen_at: None,
            connected: false,
            invited_by: None,
            let_in_by: None,
        };
        let link = MemoryLink::with_phones(vec![
            phone("gone", Some(later(now, Duration::ZERO))),
            phone("here", Some(later(now, Duration::from_secs(60)))),
        ]);
        let listed: Vec<String> = link
            .phones()
            .await
            .into_iter()
            .map(|phone| phone.id)
            .collect();
        assert_eq!(listed, ["here"]);
        assert_eq!(
            link.rename_phone("gone", "Back").await.unwrap_err(),
            LinkError::UnknownPhone
        );
    }
}
