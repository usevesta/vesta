//! An invitation's own door (`docs/architecture/invitations.md`, section
//! 4): an iroh endpoint with a fresh key, made for one invitation alone,
//! reachable only through the home's relays.
//!
//! - **Relays only.** No IP transport at all: no direct address, no QUIC
//!   address discovery, so a connection to the door carries no address
//!   candidates and nobody who reaches it learns where the home is.
//! - **Its gate, before any handshake.** Through a relay, the key of the
//!   phone that answered gets a pool of its own ([`CLAIMANT_POOL`]); any
//!   other key a place in the door's pool ([`DOOR_POOL`], one per key).
//!   Anything else is ignored without a word.
//! - **Its hook, after the handshake.** `vesta/invite/1` only, and the
//!   phone is the key TLS proved (`Connection::remote_id`), never the key
//!   the relay stamped on its packets. Keys of the home, of its phones,
//!   removed in this run, or that answered another invitation, are
//!   refused.
//! - **Its exchange.** A connection that has not shown the secret, or that
//!   is not the phone that answered asking for its status, within
//!   [`FIRST_REQUEST`] is closed. A look or a claim is done within that
//!   time too. Nothing is read before the handshake has completed, so
//!   early data is never acted on.
//!
//! The door closes when its invitation leaves the book: used and done,
//! ended, cancelled, or the home switched off for away.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use iroh::endpoint::{
    AfterHandshakeOutcome, Connection, EndpointHooks, Incoming, IncomingAddr, NetReportConfig,
    QuicTransportConfig, RecvStream, SendStream, VarInt, presets,
};
use iroh::{Endpoint, EndpointId, RelayMode, SecretKey};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use vesta_core::pairing::PhoneRole;

use super::invites::{
    ANSWER_WITHIN, ClaimSaved, Invite, InviteError, MAX_INVITED_GUEST_STAY, MadeInvitation, Seen,
    StatusNow, Stored,
};
use super::{GuestReach, Sender, Shared, SourceSlot, Sources, State, handshake, reject};
use crate::away::RelayList;
use crate::invite::{self, Value};
use crate::payload::{InvitationPayload, PairingSecret, to_minute};
use crate::store::{Inviter, clean_name};
use crate::wire::{
    ALPN_INVITE, Bytes, DoorAnswer, Request, close, invite as frame, read_frame, write_frame,
};

/// Handshakes in progress at once from the phone that answered: a pool
/// nobody else can use.
pub(super) const CLAIMANT_POOL: usize = 2;
/// Handshakes and looks or claims in progress at once from any other key.
pub(super) const DOOR_POOL: usize = 4;
/// Status connections the phone that answered may keep open at once.
const STATUS_CONNS: usize = 2;
/// A connection must show its request within this time, and a look or a
/// claim be done within it.
pub(super) const FIRST_REQUEST: Duration = Duration::from_secs(10);
/// How long the door holds a status request while nothing changes.
pub(super) const STATUS_HOLD: Duration = Duration::from_secs(25);
/// How long making an invitation waits for its door to be on a relay.
const ONLINE_WAIT: Duration = Duration::from_secs(10);
/// After answering, how long the door waits for the phone to hang up.
const LINGER: Duration = Duration::from_secs(5);

/// A door's key as a sender in its pool: one handshake at a time each.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct DoorKey(EndpointId);

impl Sender for DoorKey {
    const MAX: usize = 1;
}

/// What a door's gate, hook, accept loop and connections share.
pub(super) struct Door {
    pub id: String,
    /// The door's own public key.
    pub key: EndpointId,
    /// The phone that answered, once one has: the gate's copy, read for
    /// every sender without the home's lock.
    claimant: RwLock<Option<EndpointId>>,
    claimant_pool: Arc<Semaphore>,
    pool: Arc<Semaphore>,
    keys: Arc<Sources<DoorKey>>,
    status_conns: Arc<Semaphore>,
}

impl Door {
    fn new(id: String, key: EndpointId, claimant: Option<EndpointId>) -> Self {
        Self {
            id,
            key,
            claimant: RwLock::new(claimant),
            claimant_pool: Arc::new(Semaphore::new(CLAIMANT_POOL)),
            pool: Arc::new(Semaphore::new(DOOR_POOL)),
            keys: Arc::new(Sources::default()),
            status_conns: Arc::new(Semaphore::new(STATUS_CONNS)),
        }
    }

    fn claimant(&self) -> Option<EndpointId> {
        *self.claimant.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_claimant(&self, key: Option<EndpointId>) {
        *self
            .claimant
            .write()
            .unwrap_or_else(PoisonError::into_inner) = key;
    }
}

/// A handshake's place at a door, given back when dropped.
pub(super) enum DoorSlot {
    Claimant(#[allow(dead_code)] OwnedSemaphorePermit),
    Other(
        #[allow(dead_code)] OwnedSemaphorePermit,
        #[allow(dead_code)] SourceSlot<DoorKey>,
    ),
}

/// The door's gate: a place for a sender through a relay, `None` for
/// anything else or when its pool is full.
pub(super) fn door_slot(addr: IncomingAddr, door: &Door) -> Option<DoorSlot> {
    let IncomingAddr::Relay { endpoint_id, .. } = addr else {
        return None;
    };
    if door.claimant() == Some(endpoint_id) {
        let place = door.claimant_pool.clone().try_acquire_owned().ok()?;
        return Some(DoorSlot::Claimant(place));
    }
    let share = door.keys.take(DoorKey(endpoint_id))?;
    let place = door.pool.clone().try_acquire_owned().ok()?;
    Some(DoorSlot::Other(place, share))
}

impl Shared {
    /// Whether `key` may never answer or use the invitation behind `door`:
    /// the home's own key, the door's, one of the home's phones (a guest
    /// whose time is over included), one removed in this run, or one that
    /// answered another invitation. The phone that answered this one was
    /// checked when it did, and stays welcome at its door (it becomes one
    /// of the home's phones when it is let in) unless it was removed since.
    pub(super) fn refused_at(&self, state: &State, door: &Door, key: &EndpointId) -> bool {
        if state.invites.claimant(&door.id) == Some(*key) {
            return state.denied.contains(key);
        }
        *key == self.home_key
            || *key == door.key
            || state.store.has_key(key)
            || state.denied.contains(key)
            || state.invites.claimed_by(key)
    }
}

/// The door's hook: right after the TLS handshake, before any stream.
struct DoorGate {
    shared: Arc<Shared>,
    door: Arc<Door>,
}

impl std::fmt::Debug for DoorGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DoorGate")
    }
}

impl EndpointHooks for DoorGate {
    async fn after_handshake<'a>(&'a self, conn: &'a Connection) -> AfterHandshakeOutcome {
        if conn.alpn() != ALPN_INVITE {
            return reject(close::BAD_REQUEST);
        }
        // The key TLS proved: the relay's stamp on the packets is never
        // compared with it by iroh, and never used here.
        let remote = conn.remote_id();
        let state = self.shared.lock();
        if self.shared.refused_at(&state, &self.door, &remote) {
            return reject(close::BAD_REQUEST);
        }
        AfterHandshakeOutcome::Accept
    }
}

/// A running door.
struct DoorRun {
    endpoint: Endpoint,
    task: JoinHandle<()>,
}

/// The invitations' doors, and what making one needs.
pub(super) struct InviteCtl {
    shared: Arc<Shared>,
    doors: tokio::sync::Mutex<Doors>,
    /// The home's relays while it can be reached away from home (the
    /// setting, whether or not its endpoint for away runs right now).
    relays: Mutex<Option<RelayList>>,
    pairing_domain: String,
    #[cfg(test)]
    pub(super) test_relays: Option<iroh::RelayMap>,
    #[cfg(test)]
    pub(super) test_dns: Option<iroh::dns::DnsResolver>,
}

#[derive(Default)]
struct Doors {
    running: HashMap<String, DoorRun>,
    shut_down: bool,
}

impl InviteCtl {
    pub(super) fn new(shared: Arc<Shared>, pairing_domain: String) -> Self {
        Self {
            shared,
            doors: tokio::sync::Mutex::new(Doors::default()),
            relays: Mutex::new(None),
            pairing_domain,
            #[cfg(test)]
            test_relays: None,
            #[cfg(test)]
            test_dns: None,
        }
    }

    /// The home's relays for away, `None` while switched off. Changing them
    /// leaves open doors on the relays their links name.
    pub(super) fn set_relays(&self, relays: Option<RelayList>) {
        *self.relays.lock().unwrap_or_else(PoisonError::into_inner) =
            relays.filter(|relays| !relays.is_empty());
    }

    fn relays(&self) -> Option<RelayList> {
        self.relays
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Makes an invitation and opens its door; the link is in the answer
    /// only. The caller (the Hub) has checked who asks and the PIN.
    pub(super) async fn make(&self, invite: Invite) -> Result<MadeInvitation, InviteError> {
        let relays = self.relays().ok_or(InviteError::Unavailable)?;
        let now = self.shared.clock.now();
        let invite = self.checked(invite, now)?;
        if !inviter_current(&mut self.shared.lock(), &invite.by, now) {
            return Err(InviteError::Unavailable);
        }
        let mono = self.shared.clock.monotonic();
        if !self.shared.lock().invites.has_room(now, mono) {
            return Err(InviteError::TooMany);
        }
        let door_key = crate::new_secret_key().map_err(|_| InviteError::Unavailable)?;
        let secret = PairingSecret::generate().map_err(|_| InviteError::Unavailable)?;
        let id = crate::store::opaque_id().map_err(|_| InviteError::Unavailable)?;
        let door = Arc::new(Door::new(id.clone(), door_key.public(), None));
        let endpoint = self
            .endpoint(door_key.clone(), &relays, door.clone())
            .await
            .map_err(|err| {
                tracing::warn!("could not open an invitation's door: {err}");
                InviteError::Unavailable
            })?;
        // A person is waiting for the "Send" screen: a few seconds at most.
        if tokio::time::timeout(ONLINE_WAIT, endpoint.online())
            .await
            .is_err()
        {
            tracing::warn!("an invitation's door could not reach the home's relay");
            endpoint.close().await;
            return Err(InviteError::Unavailable);
        }
        let on = endpoint.addr().relay_urls().next().cloned();
        let relays = on.map_or(relays.clone(), |url| relays.with_first(&url));
        if !InvitationPayload::fits_first(&relays) {
            endpoint.close().await;
            return Err(InviteError::Unavailable);
        }
        // Kept under the home's lock, nothing awaited while it is held. What
        // may have changed while the door was opening is checked again
        // there: the home switched off for away (which cancels what is in
        // the book, and this was not in it yet), or the inviting phone
        // removed.
        let kept = {
            let mono = self.shared.clock.monotonic();
            let mut state = self.shared.lock();
            if self.relays().is_none() || !inviter_current(&mut state, &invite.by, now) {
                Err(InviteError::Unavailable)
            } else {
                keep_new(
                    &mut state, &id, &door_key, &secret, &invite, &relays, now, mono,
                )
            }
        };
        let (stored, ends_at) = match kept {
            Ok(kept) => kept,
            Err(err) => {
                endpoint.close().await;
                return Err(err);
            }
        };
        self.start(stored.id.clone(), endpoint, door).await;
        self.shared.tell(Vec::new());
        // Every invitation is announced, with who made it.
        self.shared.tell_hub(vesta_core::LinkEvent::Invitation(
            vesta_core::InvitationNotice {
                kind: vesta_core::PairingAlertKind::InvitationMade,
                invitation: Some(vesta_core::InvitationAlert {
                    id: stored.id.clone(),
                    name: stored.name.clone(),
                    reason: None,
                }),
                phone: None,
                by: Some(stored.by.clone()),
            },
        ));
        let payload = InvitationPayload {
            door: door_key.public(),
            secret,
            ends_at,
            relays,
        };
        let link = payload
            .to_link(&self.pairing_domain)
            .map_err(|_| InviteError::Unavailable)?;
        Ok(MadeInvitation { id, link, ends_at })
    }

    /// The grant checked and the name cleaned: a member or a guest for at
    /// most 31 days, never an admin; a guest only while guests may use the
    /// home from away.
    fn checked(&self, invite: Invite, now: jiff::Timestamp) -> Result<Invite, InviteError> {
        let name = clean_name(&invite.name).ok_or(InviteError::InvalidName)?;
        let guest_until = match invite.role {
            PhoneRole::Admin => return Err(InviteError::InvalidGrant),
            PhoneRole::Member => None,
            PhoneRole::Guest => {
                if self.shared.guests == GuestReach::AtHome {
                    return Err(InviteError::GuestsAtHomeOnly);
                }
                let until = invite.guest_until.ok_or(InviteError::InvalidGrant)?;
                let latest = now
                    .checked_add(MAX_INVITED_GUEST_STAY)
                    .map_err(|_| InviteError::InvalidGrant)?;
                if until <= now || until > latest {
                    return Err(InviteError::InvalidGrant);
                }
                Some(until)
            }
        };
        Ok(Invite {
            name,
            guest_until,
            ..invite
        })
    }

    /// Opens the door of every invitation in the book (after a restart),
    /// while the home can be reached away from home. A door that cannot
    /// start now is tried again at the next start; its invitation still
    /// ends on time.
    pub(super) async fn reopen(&self) {
        if self.relays().is_none() {
            return;
        }
        let all = {
            let state = self.shared.lock();
            state
                .invites
                .all()
                .into_iter()
                .map(|stored| {
                    let claimant = state.invites.claimant(&stored.id);
                    (stored, claimant)
                })
                .collect::<Vec<_>>()
        };
        for (stored, claimant) in all {
            let door = Arc::new(Door::new(stored.id.clone(), stored.door(), claimant));
            match self
                .endpoint(stored.door_key(), &stored.relays, door.clone())
                .await
            {
                Ok(endpoint) => self.start(stored.id.clone(), endpoint, door).await,
                Err(err) => tracing::warn!("could not open an invitation's door again: {err}"),
            }
        }
    }

    async fn start(&self, id: String, endpoint: Endpoint, door: Arc<Door>) {
        let mut doors = self.doors.lock().await;
        doors.running.retain(|_, run| !run.task.is_finished());
        if doors.shut_down {
            drop(doors);
            endpoint.close().await;
            return;
        }
        let task = tokio::spawn(run_door(endpoint.clone(), self.shared.clone(), door));
        if let Some(old) = doors.running.insert(id, DoorRun { endpoint, task }) {
            old.task.abort();
        }
    }

    /// Tests only: the endpoint of the door of `id`, while it runs.
    #[cfg(all(test, feature = "client"))]
    pub(super) async fn door_endpoint(&self, id: &str) -> Option<Endpoint> {
        let doors = self.doors.lock().await;
        doors
            .running
            .get(id)
            .filter(|run| !run.task.is_finished())
            .map(|run| run.endpoint.clone())
    }

    /// Closes every door for good (the link is shutting down).
    pub(super) async fn shut_down(&self) {
        let running = {
            let mut doors = self.doors.lock().await;
            doors.shut_down = true;
            std::mem::take(&mut doors.running)
        };
        for (_, run) in running {
            run.task.abort();
            run.endpoint.close().await;
        }
    }

    /// For `Drop`: stops every door without waiting.
    pub(super) fn abandon(&self) {
        if let Ok(mut doors) = self.doors.try_lock() {
            doors.shut_down = true;
            for (_, run) in std::mem::take(&mut doors.running) {
                run.task.abort();
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    let endpoint = run.endpoint;
                    runtime.spawn(async move { endpoint.close().await });
                }
            }
        }
    }

    /// The door's endpoint: its own key, the home's relays only, no IP
    /// transport, no address lookup, `vesta/invite/1` only.
    async fn endpoint(
        &self,
        key: SecretKey,
        relays: &RelayList,
        door: Arc<Door>,
    ) -> Result<Endpoint, String> {
        #[cfg(test)]
        let test = crate::relays_for_tests(self.test_relays.as_ref());
        #[cfg(not(test))]
        let test = crate::relays_for_tests(None);
        let map = test.clone().unwrap_or_else(|| relays.relay_map());
        // The system's resolver only, never the public resolvers iroh falls
        // back on by default.
        let dns = iroh::dns::DnsResolver::builder()
            .with_system_defaults()
            .with_fallback_mode(iroh::dns::FallbackMode::Never)
            .build();
        #[cfg(test)]
        let dns = self.test_dns.clone().unwrap_or(dns);
        let mut report = NetReportConfig::default();
        report.captive_portal_check = false;
        let builder = Endpoint::builder(presets::Minimal)
            .secret_key(key)
            .relay_mode(RelayMode::Custom(map))
            .dns_resolver(dns)
            .net_report_config(report)
            .clear_address_lookup()
            // Relays only: no socket, so no direct address and no QUIC
            // address discovery; nothing to hand over, nothing to punch.
            .clear_ip_transports()
            .alpns(vec![ALPN_INVITE.to_vec()])
            .transport_config(
                QuicTransportConfig::builder()
                    .max_concurrent_bidi_streams(VarInt::from_u32(2))
                    .max_concurrent_uni_streams(VarInt::from_u32(0))
                    .build(),
            )
            .hooks(DoorGate {
                shared: self.shared.clone(),
                door,
            });
        let builder = crate::trusting_test_relay(builder, test.is_some());
        builder.bind().await.map_err(|err| err.to_string())
    }
}

/// Whether whoever makes an invitation may still: the panel, or a phone
/// still listed and not removed.
fn inviter_current(state: &mut State, by: &Inviter, now: jiff::Timestamp) -> bool {
    match by {
        Inviter::Panel => true,
        Inviter::Phone { id } => {
            state
                .store
                .key_of(id)
                .is_some_and(|key| !state.denied.contains(&key))
                && state.store.by_id(id, now).is_some()
        }
    }
}

/// Puts a new invitation in the book, if there is room: its end is a day
/// from now, or the guest's end if sooner, in whole minutes.
#[allow(clippy::too_many_arguments)]
fn keep_new(
    state: &mut State,
    id: &str,
    door_key: &SecretKey,
    secret: &PairingSecret,
    invite: &Invite,
    relays: &RelayList,
    now: jiff::Timestamp,
    mono: Duration,
) -> Result<(Stored, jiff::Timestamp), InviteError> {
    if !state.invites.has_room(now, mono) {
        return Err(InviteError::TooMany);
    }
    let made_at = state.invites.observe(now);
    let mut until = made_at
        .checked_add(ANSWER_WITHIN)
        .map_err(|_| InviteError::InvalidGrant)?;
    if let Some(guest_until) = invite.guest_until {
        until = until.min(guest_until);
    }
    let answer_by = to_minute(until);
    if answer_by <= made_at {
        return Err(InviteError::InvalidGrant);
    }
    let stored = Stored::new(
        id.to_owned(),
        door_key,
        secret,
        invite,
        made_at,
        answer_by,
        relays.clone(),
    );
    state
        .invites
        .insert(stored.clone(), made_at, mono)
        .map_err(|err| {
            tracing::warn!("could not save an invitation: {err}");
            InviteError::Storage
        })?;
    Ok((stored, answer_by))
}

/// Accepts at the door until its invitation leaves the book.
async fn run_door(endpoint: Endpoint, shared: Arc<Shared>, door: Arc<Door>) {
    let mut changes = shared.invite_changes.subscribe();
    // Look once now: whatever changed before this task first ran (it was
    // cancelled in the meantime, say) is in the book, not in the watch.
    changes.mark_changed();
    loop {
        tokio::select! {
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { break };
                // The gate, first: nothing is computed or sent before it.
                let Some(slot) = door_slot(incoming.remote_addr(), &door) else {
                    incoming.ignore();
                    continue;
                };
                tokio::spawn(serve(shared.clone(), door.clone(), incoming, slot));
            }
            changed = changes.changed() => {
                if changed.is_err() {
                    break;
                }
                let (present, claimant) = {
                    let state = shared.lock();
                    (state.invites.get(&door.id).is_some(), state.invites.claimant(&door.id))
                };
                if !present {
                    break;
                }
                door.set_claimant(claimant);
            }
        }
    }
    // Every connection ends with it, and the relay drops what still
    // arrives for its key.
    endpoint.close().await;
}

/// One connection to the door, from its handshake on.
async fn serve(shared: Arc<Shared>, door: Arc<Door>, incoming: Incoming, slot: DoorSlot) {
    let started = Instant::now();
    let Some(conn) = handshake(incoming).await else {
        return;
    };
    let remote = conn.remote_id();
    let deadline = started + FIRST_REQUEST;
    let first = tokio::time::timeout_at(deadline, async {
        let (send, mut recv) = conn.accept_bi().await.ok()?;
        // Cannot be true after `handshake`; refuse rather than assume.
        if recv.is_0rtt() {
            return None;
        }
        let body = read_frame(&mut recv, frame::MAX_REQUEST).await?;
        Some((send, recv, Request::decode(&body)?))
    })
    .await
    .ok()
    .flatten();
    let Some((send, recv, request)) = first else {
        conn.close(VarInt::from_u32(close::BAD_REQUEST), b"");
        return;
    };
    match request {
        Request::Look(secret) => {
            let looked =
                tokio::time::timeout_at(deadline, look(&shared, &door, remote, &secret, send));
            finish(&conn, looked.await.ok().flatten()).await;
        }
        Request::Claim(secret) => {
            let claimed = tokio::time::timeout_at(
                deadline,
                claim(&shared, &door, remote, &secret, send, recv),
            );
            finish(&conn, claimed.await.ok().flatten()).await;
        }
        Request::Status => {
            drop(slot);
            status(&shared, &door, conn, remote, send, recv).await;
        }
        Request::Nonce(_) => conn.close(VarInt::from_u32(close::BAD_REQUEST), b""),
    }
}

/// Waits briefly for the phone to hang up after an answer, or closes at
/// once when there was none.
async fn finish(conn: &Connection, answered: Option<()>) {
    match answered {
        Some(()) => {
            let _ = tokio::time::timeout(LINGER, conn.closed()).await;
            conn.close(VarInt::from_u32(close::DONE), b"");
        }
        None => conn.close(VarInt::from_u32(close::BAD_REQUEST), b""),
    }
}

async fn answer(send: &mut SendStream, answer: &DoorAnswer) -> Option<()> {
    let json = serde_json::to_vec(answer).ok()?;
    write_frame(send, &json).await
}

/// What a [`Seen`] tells the phone; `None` for no answer at all.
fn seen_answer(shared: &Shared, door: &Door, seen: Seen) -> Option<DoorAnswer> {
    Some(match seen {
        Seen::Wrong => return None,
        Seen::Ended => DoorAnswer::Ended,
        Seen::Used => DoorAnswer::Used,
        Seen::Refused => DoorAnswer::Refused,
        Seen::Offer {
            role,
            guest_until,
            ends_at,
        } => {
            let home_id = shared.lock().store.home_id().to_owned();
            DoorAnswer::Offer {
                home_tag: Bytes(invite::home_tag(&home_id, &door.key)),
                home_name: shared.home_name(),
                role,
                guest_until,
                ends_at,
            }
        }
    })
}

/// `Look { secret }`: what the invitation is for. Uses nothing up.
async fn look(
    shared: &Shared,
    door: &Door,
    remote: EndpointId,
    secret: &PairingSecret,
    mut send: SendStream,
) -> Option<()> {
    let seen = shared.seen_by(door, secret, &remote, false);
    let reply = seen_answer(shared, door, seen)?;
    answer(&mut send, &reply).await?;
    send.finish().ok()
}

/// `Claim { secret }`, then `Nonce { p }` on the same stream: the
/// commitment, the claim saved, then the door's value
/// (`invitations.md`, "The exchange", steps 1 to 4).
async fn claim(
    shared: &Shared,
    door: &Door,
    remote: EndpointId,
    secret: &PairingSecret,
    mut send: SendStream,
    mut recv: RecvStream,
) -> Option<()> {
    // 1. The secret, the invitation still open and unanswered, the key
    //    allowed.
    let seen = shared.seen_by(door, secret, &remote, true);
    if !matches!(seen, Seen::Offer { .. }) {
        let reply = seen_answer(shared, door, seen)?;
        answer(&mut send, &reply).await?;
        return send.finish().ok();
    }
    // 2. The door's value, committed to before the phone's is seen. A new
    //    one per claim; only the claim that is saved ever reveals its own.
    let door_value: Value = invite::random_value().ok()?;
    let commit = invite::commitment(&door_value);
    answer(
        &mut send,
        &DoorAnswer::Committed {
            commit: Bytes(commit),
        },
    )
    .await?;
    // 3. The phone's value.
    let body = read_frame(&mut recv, frame::MAX_REQUEST).await?;
    let Some(Request::Nonce(phone_value)) = Request::decode(&body) else {
        return None;
    };
    // 4. Saved before anything is revealed; the first to get here wins.
    let saved = {
        let now = shared.clock.now();
        let mono = shared.clock.monotonic();
        let mut state = shared.lock();
        let refused = shared.refused_at(&state, door, &remote);
        state.invites.claim(
            &door.id,
            remote,
            [door_value, phone_value],
            refused,
            now,
            mono,
        )
    };
    match saved {
        ClaimSaved::Saved(event) => {
            door.set_claimant(Some(remote));
            shared.tell([event]);
            answer(
                &mut send,
                &DoorAnswer::Revealed {
                    value: Bytes(door_value),
                },
            )
            .await?;
            send.finish().ok()
        }
        ClaimSaved::Refused(seen, event) => {
            shared.tell(event);
            let reply = seen_answer(shared, door, seen)?;
            answer(&mut send, &reply).await?;
            send.finish().ok()
        }
        // Not saved: nothing revealed, and the invitation stays open.
        ClaimSaved::NotSaved => None,
    }
}

/// `Status`, from the phone that answered only: held while nothing
/// changes, then answered; again on every new stream of the connection.
async fn status(
    shared: &Shared,
    door: &Door,
    conn: Connection,
    remote: EndpointId,
    mut send: SendStream,
    _recv: RecvStream,
) {
    let Ok(_kept) = door.status_conns.clone().try_acquire_owned() else {
        conn.close(VarInt::from_u32(close::BUSY), b"");
        return;
    };
    loop {
        let now_status = hold(shared, door, &remote).await;
        let reply = match &now_status {
            StatusNow::NotYours => {
                conn.close(VarInt::from_u32(close::BAD_REQUEST), b"");
                return;
            }
            StatusNow::Gone => {
                // Cancelled: the door says nothing more.
                conn.close(VarInt::from_u32(close::DONE), b"");
                return;
            }
            StatusNow::Waiting(value) => DoorAnswer::Waiting { value: *value },
            StatusNow::LetIn { role, guest_until } => {
                // Only while it is still one of the home's phones: one
                // removed before it came for this learns nothing.
                let home_id = {
                    let now = shared.clock.now();
                    let mut state = shared.lock();
                    let current = !state.denied.contains(&remote)
                        && state.store.by_key(&remote, now).is_some();
                    current.then(|| state.store.home_id().to_owned())
                };
                let Some(home_id) = home_id else {
                    conn.close(VarInt::from_u32(close::REMOVED), b"");
                    return;
                };
                DoorAnswer::LetIn {
                    home: shared.home_key,
                    home_id,
                    home_name: shared.home_name(),
                    role: *role,
                    guest_until: *guest_until,
                    lookup: shared.lookup.clone(),
                    relays: shared.relays_info().relays,
                }
            }
            StatusNow::NotLetIn => DoorAnswer::NotLetIn,
            StatusNow::Ended => DoorAnswer::Ended,
        };
        if answer(&mut send, &reply).await.is_none() || send.finish().is_err() {
            return;
        }
        if now_status == StatusNow::NotLetIn {
            // Told: once the phone has it all, the invitation is done.
            if tokio::time::timeout(LINGER, send.stopped()).await.is_ok() {
                shared.lock().invites.told_not_let_in(&door.id);
                shared.tell([]);
            }
            return;
        }
        // The next request on a new stream, if the phone asks again.
        let next = async {
            let (next_send, mut recv) = conn.accept_bi().await.ok()?;
            let body = read_frame(&mut recv, frame::MAX_REQUEST).await?;
            matches!(Request::decode(&body), Some(Request::Status)).then_some(next_send)
        };
        match tokio::time::timeout(STATUS_HOLD + FIRST_REQUEST, next).await {
            Ok(Some(next_send)) => send = next_send,
            _ => {
                conn.close(VarInt::from_u32(close::DONE), b"");
                return;
            }
        }
    }
}

/// The status of the phone `remote`, held up to [`STATUS_HOLD`] while it
/// is waiting and nothing changes.
async fn hold(shared: &Shared, door: &Door, remote: &EndpointId) -> StatusNow {
    let mut changes = shared.invite_changes.subscribe();
    let until = Instant::now() + STATUS_HOLD;
    // While this phone waits: when it stops waiting. The invitation may be
    // swept away while the question is held; its phone then hears "ended"
    // if its time is over, and nothing (a cancel) otherwise.
    let mut ends: Option<(jiff::Timestamp, Duration)> = None;
    loop {
        let now = shared.clock.now();
        let mono = shared.clock.monotonic();
        let status = {
            let mut state = shared.lock();
            let status = state.invites.status(&door.id, remote, now, mono);
            if matches!(status, StatusNow::Waiting(_)) {
                ends = state.invites.ends(&door.id);
            }
            status
        };
        match (&status, ends) {
            (StatusNow::Waiting(_), _) => {}
            (StatusNow::NotYours, Some((at, mono_end))) => {
                // By the book's clocks: its wall clock never earlier than a
                // time already seen, as for every end.
                let now = shared.lock().invites.observe(now);
                return if now >= at || mono >= mono_end {
                    StatusNow::Ended
                } else {
                    StatusNow::Gone
                };
            }
            _ => return status,
        }
        match tokio::time::timeout_at(until, changes.changed()).await {
            Ok(Ok(())) => {}
            _ => return status,
        }
    }
}

impl Shared {
    /// The book's view of `remote` showing `secret` at `door`, to look or
    /// (`claiming`) to claim.
    fn seen_by(
        &self,
        door: &Door,
        secret: &PairingSecret,
        remote: &EndpointId,
        claiming: bool,
    ) -> Seen {
        let now = self.clock.now();
        let mono = self.clock.monotonic();
        let (seen, event) = {
            let mut state = self.lock();
            let refused = claiming && self.refused_at(&state, door, remote);
            state
                .invites
                .seen(&door.id, secret, remote, refused, now, mono)
        };
        if event.is_some() {
            self.tell(event);
        }
        seen
    }
}

/// Tests only: a door with no endpoint, for its gate and its refusals.
#[cfg(all(test, feature = "client"))]
pub(super) fn tests_door(id: &str, key: EndpointId) -> Door {
    Door::new(id.to_owned(), key, None)
}

/// Tests only: the phone that answered, as the gate sees it.
#[cfg(all(test, feature = "client"))]
pub(super) fn tests_set_claimant(door: &Door, key: EndpointId) {
    door.set_claimant(Some(key));
}
