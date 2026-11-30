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

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tokio::io::DuplexStream;
use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;
use vesta_core::{
    AwayState, LinkError, LinkEvent, MAX_PAIRING_WINDOW_SECS, PAIRING_SECRET_ROTATION_SECS,
    PairingGrant, PairingTicket, Phone, PhoneLink, PhoneRole, PhoneStream, Timestamp, async_trait,
    clean_phone_name, typed_phone_name,
};

/// Reserved for exactly this (RFC 2606): it never resolves, so a camera
/// that scans the code on a development screen opens nothing.
const LINK_PREFIX: &str = "https://pair.vesta.invalid/p#";
const WINDOW: Duration = Duration::from_secs(MAX_PAIRING_WINDOW_SECS);
const ROTATION: Duration = Duration::from_secs(PAIRING_SECRET_ROTATION_SECS);
const SECRET_BYTES: usize = 16;
const EVENTS_BUFFERED: usize = 32;
/// Streams waiting for the Hub, like the real link's backlog.
const STREAMS_BUFFERED: usize = 64;
/// Bytes in flight each way on one in-memory stream.
const STREAM_BUFFER_BYTES: usize = 64 * 1024;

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
}

struct Shared {
    state: Mutex<State>,
    events: broadcast::Sender<LinkEvent>,
    streams: mpsc::Sender<PhoneStream>,
    /// Until the Hub takes it.
    streams_rx: Mutex<Option<mpsc::Receiver<PhoneStream>>>,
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
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    phones,
                    ..State::default()
                }),
                events,
                streams,
                streams_rx: Mutex::new(Some(streams_rx)),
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
        let mut state = self.shared.state();
        match state.away {
            None => Err(LinkError::AwayNotOffered),
            Some(_) => {
                state.away = Some(on);
                Ok(())
            }
        }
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
