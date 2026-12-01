//! A phone's side of an invitation (`docs/architecture/invitations.md`):
//! reading it, looking at what it is for, claiming it, and asking until an
//! admin lets this phone in.
//!
//! - **Nothing goes out before the person taps "Open".** [`Invitation::read`]
//!   only reads the link; every other call reaches the relays it names.
//! - **This phone's own key for the home**, made when the person taps
//!   "Open" and kept (under the door's id) before claiming: every request
//!   is proven by TLS to come from it, and two phones holding the same
//!   invitation never share a key.
//! - **One endpoint per call**, relays only (the link's), no IP transport,
//!   no TLS session tickets (nothing can be early data), no address
//!   lookup, relay names resolved by the system keeping global addresses
//!   only. Calls for one invitation are made one at a time: a relay keeps
//!   one connection per key, the newest.
//! - **One value per invitation.** [`claim`] hands the [`Claim`] (the
//!   door's commitment and this phone's value) to the caller to keep
//!   before it sends that value, and it is never sent again: a door that
//!   breaks off, reveals a value that does not open its commitment, or
//!   says later that this phone did not answer, ends the invitation here.
//! - **Never the secret** in what is kept: after the claim it is not
//!   needed.

use std::fmt;
use std::time::Duration;

use iroh::endpoint::{
    Connection, NetReportConfig, QuicTransportConfig, RecvStream, SendStream, VarInt, presets,
};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey, TransportAddr};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use vesta_core::pairing::PhoneRole;

use super::{
    ClientOptions, GlobalOnly, Home, Joined, MAX_HOME_NAME_CHARS, STEP_TIMEOUT, close_code,
};
use crate::RandomError;
use crate::away::RelayList;
use crate::invite::{self, Number, VALUE_LEN};
use crate::payload::{InvitationPayload, PayloadError};
use crate::wire::{
    ALPN_INVITE, Bytes, DoorAnswer, Request, close, invite as frame, read_frame, write_frame,
};

/// How long the phone that answered waits for the door's answer to a
/// status request: the door holds it up to 25 s while nothing changes.
const STATUS_WAIT: Duration = Duration::from_secs(40);
/// How long the phone that answered waits for an admin, from its answer
/// (the home's `LET_IN_WITHIN`).
const LET_IN_WITHIN: jiff::SignedDuration = jiff::SignedDuration::from_hours(24);

/// An invitation read from its link. Holds the secret: never logged,
/// never kept; `Debug` prints neither the door nor the secret.
#[derive(Clone)]
pub struct Invitation(InvitationPayload);

impl fmt::Debug for Invitation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Invitation").field(&self.0).finish()
    }
}

impl Invitation {
    /// Reads the link, without reaching anything. A code on the panel is
    /// [`PayloadError::NotAnInvitation`]; a link of a later version is
    /// [`PayloadError::UnknownVersion`]; a relay inside a network makes it
    /// [`PayloadError::Malformed`].
    pub fn read(link: &str) -> Result<Self, PayloadError> {
        InvitationPayload::from_link(link).map(Self)
    }

    /// The door's key: the name this phone keeps its key for the home
    /// under until it is let in.
    pub fn door(&self) -> EndpointId {
        self.0.door
    }

    /// When it can no longer be answered.
    pub fn ends_at(&self) -> Timestamp {
        self.0.ends_at
    }

    fn ended(&self) -> bool {
        Timestamp::now() >= self.0.ends_at
    }
}

/// What an invitation is for, as its door says. `Debug` does not print
/// the door.
#[derive(Clone, PartialEq, Eq)]
pub struct Offer {
    /// The home's name, cleaned like any name from elsewhere; empty when
    /// nothing is left.
    pub home_name: String,
    pub role: PhoneRole,
    pub guest_until: Option<Timestamp>,
    /// When it can no longer be answered.
    pub ends_at: Timestamp,
    home_tag: Bytes<32>,
    door: EndpointId,
}

impl fmt::Debug for Offer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Offer")
            .field("home_name", &self.home_name)
            .field("role", &self.role)
            .field("guest_until", &self.guest_until)
            .field("ends_at", &self.ends_at)
            .finish_non_exhaustive()
    }
}

impl Offer {
    /// Whether the invitation is from the home with this opaque id: a home
    /// this phone already has ("This phone already uses {{home}}").
    pub fn is_home(&self, home_id: &str) -> bool {
        tag_is(&self.home_tag, &self.door, home_id)
    }
}

/// Whether `tag` is the home tag of the home with this opaque id at `door`.
fn tag_is(tag: &Bytes<32>, door: &EndpointId, home_id: &str) -> bool {
    use subtle::ConstantTimeEq;
    bool::from(invite::home_tag(home_id, door).ct_eq(&tag.0))
}

/// An invitation this phone answered, as it keeps it until it is let in or
/// not: the door, its relays, the door's commitment and this phone's
/// value. Never the secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    door: EndpointId,
    /// The relays in the link, as text (read again with the link's rule).
    relays: Vec<String>,
    home_tag: Bytes<32>,
    home_name: String,
    role: PhoneRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    guest_until: Option<Timestamp>,
    commit: Bytes<32>,
    nonce: Bytes<VALUE_LEN>,
    claimed_at: Timestamp,
}

impl fmt::Debug for Claim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Claim")
            .field("door", &"<redacted>")
            .field("role", &self.role)
            .field("claimed_at", &self.claimed_at)
            .finish_non_exhaustive()
    }
}

impl Claim {
    /// The door's key (this phone's key for the home is kept under it).
    pub fn door(&self) -> EndpointId {
        self.door
    }

    /// The home's name, as its door said.
    pub fn home_name(&self) -> &str {
        &self.home_name
    }

    pub fn role(&self) -> PhoneRole {
        self.role
    }

    /// Until when an admin can let this phone in (by this phone's clock).
    pub fn waits_until(&self) -> Timestamp {
        let end = self
            .claimed_at
            .checked_add(LET_IN_WITHIN)
            .unwrap_or(self.claimed_at);
        self.guest_until.map_or(end, |until| end.min(until))
    }

    fn relays(&self) -> RelayList {
        RelayList::parse(self.relays.iter().map(String::as_str))
            .ok()
            .filter(|relays| {
                RelayList::from_bytes_on(&relays.to_bytes(), crate::loopback_relays_ok()).is_ok()
            })
            .unwrap_or_default()
    }
}

/// A claim made: what to keep, and the number to show, unless the door's
/// value was lost on the way (then [`status`] gives it).
#[derive(Debug)]
pub struct Claimed {
    pub claim: Claim,
    pub number: Option<Number>,
}

/// Where the phone that answered stands.
#[derive(Debug)]
pub enum Status {
    /// Waiting for an admin, who types this number.
    Waiting(Number),
    /// Let in: keep it as a home ([`Homes::add_invited`]), which never
    /// replaces a home already here.
    ///
    /// [`Homes::add_invited`]: crate::homes::Homes::add_invited
    LetIn(Box<Joined>),
    /// An admin did not let it in, or three numbers were wrong.
    NotLetIn,
    /// Its time is over.
    Ended,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvitationError {
    /// "This invitation has ended": its time is in it, so the phone knows
    /// without asking.
    #[error("this invitation has ended")]
    Ended,
    /// "Someone else used this invitation".
    #[error("someone else used this invitation")]
    Used,
    /// "Can't reach the home that invited you right now": cancelled, or the
    /// home has no internet, or it is off (nobody can tell which).
    #[error("could not reach the home that sent this invitation")]
    Unreachable,
    /// "This invitation didn't work": the door answered something that
    /// does not add up, or refused this phone. Never claimed again.
    #[error("this invitation did not work")]
    Broken,
    /// The caller could not keep the claim: nothing was sent for it.
    #[error("this phone could not keep the invitation")]
    NotKept,
    #[error(transparent)]
    Random(#[from] RandomError),
}

/// This phone's new key for the home behind an invitation, made when the
/// person taps "Open": in memory for the look, kept (under the door's id)
/// only at "Join".
pub fn new_key() -> Result<SecretKey, RandomError> {
    crate::new_secret_key()
}

/// Asks the door what the invitation is for. Uses nothing up.
pub async fn look(
    invitation: &Invitation,
    key: &SecretKey,
    options: &ClientOptions,
) -> Result<Offer, InvitationError> {
    if invitation.ended() {
        return Err(InvitationError::Ended);
    }
    let payload = &invitation.0;
    let (endpoint, conn) = dial(payload.door, &payload.relays, key, options).await?;
    let result = async {
        let (mut send, mut recv) = open(&conn).await?;
        write(&mut send, &Request::Look(payload.secret.clone())).await?;
        let _ = send.finish();
        read(&conn, &mut recv, STEP_TIMEOUT).await
    }
    .await;
    hang_up(endpoint, &conn).await;
    match result? {
        DoorAnswer::Offer {
            home_tag,
            home_name,
            role,
            guest_until,
            ends_at,
        } => Ok(Offer {
            home_name: vesta_core::clean_name(&home_name, MAX_HOME_NAME_CHARS).unwrap_or_default(),
            role,
            guest_until,
            ends_at,
            home_tag,
            door: payload.door,
        }),
        other => Err(refusal(other)),
    }
}

/// Answers the invitation from this phone's `key`, which the caller has
/// kept first (under [`Invitation::door`]). `keep` is given the claim
/// before this phone's value is sent and must keep it (`true`); if it
/// cannot, nothing is sent ([`InvitationError::NotKept`]). Once the value
/// is sent this invitation is never claimed again from this phone: every
/// later step goes through [`status`].
pub async fn claim(
    invitation: &Invitation,
    offer: &Offer,
    key: &SecretKey,
    options: &ClientOptions,
    keep: impl FnOnce(&Claim) -> bool,
) -> Result<Claimed, InvitationError> {
    if invitation.ended() {
        return Err(InvitationError::Ended);
    }
    let payload = &invitation.0;
    let phone_value = invite::random_value()?;
    let (endpoint, conn) = dial(payload.door, &payload.relays, key, options).await?;
    let result = async {
        let (mut send, mut recv) = open(&conn).await?;
        write(&mut send, &Request::Claim(payload.secret.clone())).await?;
        let commit = match read(&conn, &mut recv, STEP_TIMEOUT).await? {
            DoorAnswer::Committed { commit } => commit,
            other => return Err(refusal(other)),
        };
        let claim = Claim {
            door: payload.door,
            relays: payload.relays.to_strings(),
            home_tag: offer.home_tag,
            home_name: offer.home_name.clone(),
            role: offer.role,
            guest_until: offer.guest_until,
            commit,
            nonce: Bytes(phone_value),
            claimed_at: Timestamp::now(),
        };
        // Kept before the value leaves: it is never sent twice.
        if !keep(&claim) {
            return Err(InvitationError::NotKept);
        }
        if write(&mut send, &Request::Nonce(phone_value))
            .await
            .is_err()
        {
            return Ok(Claimed {
                claim,
                number: None,
            });
        }
        let _ = send.finish();
        let number = match read(&conn, &mut recv, STEP_TIMEOUT).await {
            Ok(DoorAnswer::Revealed { value }) => {
                Some(the_number(&claim, &key.public(), &value.0)?)
            }
            Ok(other) => return Err(refusal(other)),
            // Lost on the way: the door gives it again to [`status`].
            Err(InvitationError::Unreachable) => None,
            Err(err) => return Err(err),
        };
        Ok(Claimed { claim, number })
    }
    .await;
    hang_up(endpoint, &conn).await;
    result
}

/// Asks the door where this phone stands; the door holds the question
/// while nothing changes (up to 25 s).
pub async fn status(
    claim: &Claim,
    key: &SecretKey,
    options: &ClientOptions,
) -> Result<Status, InvitationError> {
    if Timestamp::now() >= claim.waits_until() {
        return Ok(Status::Ended);
    }
    let relays = claim.relays();
    if relays.is_empty() {
        return Err(InvitationError::Broken);
    }
    let (endpoint, conn) = dial(claim.door, &relays, key, options).await?;
    let result = async {
        let (mut send, mut recv) = open(&conn).await?;
        write(&mut send, &Request::Status).await?;
        let answer = read(&conn, &mut recv, STATUS_WAIT).await;
        // Read to its end, so the door knows this phone has it all.
        let _ = recv.read_to_end(0).await;
        answer
    }
    .await;
    hang_up(endpoint, &conn).await;
    match result? {
        DoorAnswer::Waiting { value } => {
            Ok(Status::Waiting(the_number(claim, &key.public(), &value.0)?))
        }
        DoorAnswer::LetIn {
            home,
            home_id,
            home_name,
            role,
            guest_until,
            lookup,
            relays,
        } => {
            // The home the invitation came from, and only that one: a door
            // that names another home (one this phone has, say) is refused.
            if !tag_is(&claim.home_tag, &claim.door, &home_id) {
                return Err(InvitationError::Broken);
            }
            Ok(Status::LetIn(Box::new(Joined {
                home: Home {
                    hub: home,
                    home_id,
                    home_name: vesta_core::clean_name(&home_name, MAX_HOME_NAME_CHARS)
                        .unwrap_or_default(),
                    role,
                    expires_at: guest_until,
                    addrs: Vec::new(),
                    lookup: Some(lookup),
                    relays: Some(RelayList::received(&relays, crate::loopback_relays_ok())),
                },
                key: key.clone(),
            })))
        }
        DoorAnswer::NotLetIn => Ok(Status::NotLetIn),
        DoorAnswer::Ended => Ok(Status::Ended),
        other => Err(refusal(other)),
    }
}

/// The number, once the door's value opens its commitment.
fn the_number(
    claim: &Claim,
    phone: &EndpointId,
    door_value: &[u8; VALUE_LEN],
) -> Result<Number, InvitationError> {
    if !invite::opens(&claim.commit.0, door_value) {
        return Err(InvitationError::Broken);
    }
    Ok(invite::number(
        &claim.door,
        phone,
        door_value,
        &claim.nonce.0,
    ))
}

/// What an answer that is not the one asked for means.
fn refusal(answer: DoorAnswer) -> InvitationError {
    match answer {
        DoorAnswer::Used => InvitationError::Used,
        DoorAnswer::Ended => InvitationError::Ended,
        _ => InvitationError::Broken,
    }
}

/// This phone's endpoint for an invitation and a connection to its door.
async fn dial(
    door: EndpointId,
    relays: &RelayList,
    key: &SecretKey,
    options: &ClientOptions,
) -> Result<(Endpoint, Connection), InvitationError> {
    #[cfg(feature = "test-relays")]
    crate::testing::dialled(door);
    let endpoint = endpoint(key.clone(), relays, options)
        .await
        .map_err(|_| InvitationError::Unreachable)?;
    let addr = EndpointAddr::from_parts(
        door,
        relays.urls().iter().cloned().map(TransportAddr::Relay),
    );
    match tokio::time::timeout(STEP_TIMEOUT, endpoint.connect(addr, ALPN_INVITE)).await {
        Ok(Ok(conn)) => Ok((endpoint, conn)),
        _ => {
            endpoint.close().await;
            Err(InvitationError::Unreachable)
        }
    }
}

async fn hang_up(endpoint: Endpoint, conn: &Connection) {
    conn.close(VarInt::from_u32(close::DONE), b"");
    endpoint.close().await;
}

async fn open(conn: &Connection) -> Result<(SendStream, RecvStream), InvitationError> {
    match tokio::time::timeout(STEP_TIMEOUT, conn.open_bi()).await {
        Ok(Ok(streams)) => Ok(streams),
        _ => Err(closed(conn)),
    }
}

async fn write(send: &mut SendStream, request: &Request) -> Result<(), InvitationError> {
    write_frame(send, &request.encode())
        .await
        .ok_or(InvitationError::Unreachable)
}

/// Reads the door's answer; when there is none, what the door's close says.
async fn read(
    conn: &Connection,
    recv: &mut RecvStream,
    wait: Duration,
) -> Result<DoorAnswer, InvitationError> {
    match tokio::time::timeout(wait, read_frame(recv, frame::MAX_ANSWER)).await {
        Ok(Some(body)) => serde_json::from_slice(&body).map_err(|_| InvitationError::Broken),
        Ok(None) => {
            // Give a close a moment to arrive with its code.
            let _ = tokio::time::timeout(Duration::from_millis(500), conn.closed()).await;
            Err(closed(conn))
        }
        Err(_) => Err(InvitationError::Unreachable),
    }
}

/// What a door's close means: a request it would not answer (a wrong
/// secret, a phone that did not answer it) is a broken invitation; a door
/// that closed, or nothing at all, is a home that cannot be reached.
fn closed(conn: &Connection) -> InvitationError {
    match conn.close_reason().as_ref().and_then(close_code) {
        Some(close::BAD_REQUEST) => InvitationError::Broken,
        _ => InvitationError::Unreachable,
    }
}

/// The phone's endpoint for one invitation: its key for the home, the
/// link's relays alone, no IP transport, no tickets, no address lookup, no
/// captive-portal check, relay names resolved keeping global addresses
/// only.
pub(crate) async fn endpoint(
    key: SecretKey,
    relays: &RelayList,
    options: &ClientOptions,
) -> Result<Endpoint, String> {
    #[cfg(test)]
    let test = crate::relays_for_tests(options.test_relays.as_ref());
    #[cfg(not(test))]
    let test = {
        let _ = options;
        crate::relays_for_tests(None)
    };
    let map = test.clone().unwrap_or_else(|| relays.relay_map());
    let system = iroh::dns::DnsResolver::builder()
        .with_system_defaults()
        .with_fallback_mode(iroh::dns::FallbackMode::Never)
        .build();
    let mut report = NetReportConfig::default();
    report.captive_portal_check = false;
    let builder = Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .relay_mode(RelayMode::Custom(map))
        .dns_resolver(iroh::dns::DnsResolver::custom(GlobalOnly(system)))
        .net_report_config(report)
        .max_tls_tickets(0)
        .clear_address_lookup()
        .clear_ip_transports()
        .transport_config(
            QuicTransportConfig::builder()
                .max_concurrent_uni_streams(VarInt::from_u32(0))
                .build(),
        );
    crate::trusting_test_relay(builder, test.is_some())
        .bind()
        .await
        .map_err(|err| err.to_string())
}
