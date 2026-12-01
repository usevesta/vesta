//! Invitations end to end (`docs/architecture/invitations.md`): a home
//! whose doors and endpoint for away use iroh's relay for tests (on
//! loopback, self-signed, never n0's), and phones that have nothing but an
//! invitation. Everything here goes through that relay; nothing leaves
//! this machine.
//!
//! Most tests run on tokio's current-thread runtime (the default), so the
//! door and the phone run on the test's thread: `invite::fixed` can then
//! decide the exchange's values, and a scoped log subscriber sees every
//! line.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::endpoint::{Connection, ConnectionError, presets};
use iroh::tls::CaTlsConfig;
use iroh::{Endpoint, EndpointAddr, RelayMap, RelayMode, RelayUrl, SecretKey, TransportAddr};
use jiff::{SignedDuration, Timestamp};
use vesta_core::pairing::{LinkEvent, PairingGrant, PhoneLink, PhoneRole};

use super::invites::{InvitationState, Invite, InviteError, LetInOutcome, MadeInvitation};
use super::{Clock, GuestReach, InvitationEvent, LinkHost, LinkOptions};
use crate::away::RelayList;
use crate::client::invitation::{self, Claim, Claimed, Invitation, InvitationError, Offer, Status};
use crate::client::{ClientOptions, FileKeyStore};
use crate::homes::{Homes, HomesError};
use crate::invite::{self, Number};
use crate::payload::PairingPayload;
use crate::store::Inviter;
use crate::wire::{
    ALPN_API, ALPN_INVITE, Bytes, DoorAnswer, Request, close, invite as frame, read_frame,
    write_frame,
};

/// How long a sender waits for any answer before calling it none.
const NO_ANSWER: Duration = Duration::from_secs(3);

fn temp_dir(what: &str) -> PathBuf {
    let name: String = SecretKey::generate().public().as_bytes()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dir = std::env::temp_dir().join(format!("vesta-invite-{what}-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A clock a test moves: wall and monotonic time, separately.
struct TestClock(Mutex<(Timestamp, Duration)>);

impl TestClock {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new((Timestamp::now(), Duration::from_secs(1)))))
    }

    fn set_wall(&self, at: Timestamp) {
        self.0.lock().unwrap().0 = at;
    }

    fn advance(&self, by: Duration) {
        let mut now = self.0.lock().unwrap();
        now.0 += SignedDuration::try_from(by).unwrap();
        now.1 += by;
    }

    fn advance_monotonic(&self, by: Duration) {
        self.0.lock().unwrap().1 += by;
    }
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        self.0.lock().unwrap().0
    }

    fn monotonic(&self) -> Duration {
        self.0.lock().unwrap().1
    }
}

/// A home on loopback that can be reached away from home through the
/// relay for tests, and whose doors use it.
struct Home {
    host: LinkHost,
    dir: PathBuf,
}

impl Home {
    async fn start(relays: &RelayMap) -> Self {
        Self::start_with(relays, |_| {}).await
    }

    async fn start_with(relays: &RelayMap, change: impl FnOnce(&mut LinkOptions)) -> Self {
        let mut options = options(relays, temp_dir("home"));
        change(&mut options);
        let dir = options.data_dir.clone();
        let host = LinkHost::start(options).await.unwrap();
        if let Some(away) = host.away_endpoint().await {
            tokio::time::timeout(Duration::from_secs(10), away.online())
                .await
                .expect("the home reaches the test relay");
        }
        Self { host, dir }
    }

    async fn invite(&self, role: PhoneRole) -> MadeInvitation {
        self.host
            .invite(Invite {
                name: "Sam".to_owned(),
                role,
                guest_until: (role == PhoneRole::Guest)
                    .then(|| self.host.shared.clock.now() + SignedDuration::from_hours(48)),
                by: Inviter::Panel,
            })
            .await
            .unwrap()
    }

    fn home_id(&self) -> String {
        self.host.shared.lock().store.home_id().to_owned()
    }

    /// The home's key and the relay: what a phone away dials.
    fn through(&self, relay: &RelayUrl) -> EndpointAddr {
        EndpointAddr::from_parts(self.host.id(), [TransportAddr::Relay(relay.clone())])
    }

    /// Where the home answers on the home network.
    fn at_home(&self) -> EndpointAddr {
        EndpointAddr::from_parts(
            self.host.id(),
            self.host.local_addrs().into_iter().map(TransportAddr::Ip),
        )
    }

    /// A phone added at home with the code, as today. Returns its key.
    async fn add_at_home(&self, role: PhoneRole) -> SecretKey {
        use crate::wire::{ALPN_PAIR, MAX_RESPONSE_BYTES, PairRequest, PairResponse};
        let link = self
            .host
            .open_window(PairingGrant {
                role,
                guest_until: (role == PhoneRole::Guest)
                    .then(|| Timestamp::now() + SignedDuration::from_hours(24)),
            })
            .await
            .unwrap()
            .link;
        let secret = PairingPayload::from_link(&link).unwrap().secret;
        let key = SecretKey::generate();
        let phone = Endpoint::builder(presets::Minimal)
            .secret_key(key.clone())
            .relay_mode(RelayMode::Disabled)
            .clear_address_lookup()
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .unwrap()
            .bind()
            .await
            .unwrap();
        let conn = phone.connect(self.at_home(), ALPN_PAIR).await.unwrap();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        let request = PairRequest {
            secret,
            suggested_name: "Phone".to_owned(),
        }
        .encode();
        send.write_all(&request).await.unwrap();
        send.finish().unwrap();
        let bytes = recv.read_to_end(MAX_RESPONSE_BYTES).await.unwrap();
        let answer: PairResponse = serde_json::from_slice(&bytes).unwrap();
        assert!(matches!(answer, PairResponse::Paired { .. }), "{answer:?}");
        conn.close(0u32.into(), b"");
        phone.close().await;
        self.host.close_window().await;
        key
    }

    async fn stop(self) {
        self.host.shutdown().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn options(relays: &RelayMap, dir: PathBuf) -> LinkOptions {
    let mut options = LinkOptions::new(&dir, "Test home");
    options.bind = Some("127.0.0.1:0".parse().unwrap());
    options.pair_timeout = Duration::from_secs(2);
    options.away = Some(RelayList::new(relays.urls::<Vec<RelayUrl>>()).unwrap());
    options.relays = Some(relays.clone());
    options
}

/// The phone's options: the relay for tests, trusted.
fn phone(relays: &RelayMap) -> ClientOptions {
    ClientOptions {
        bind: None,
        test_relays: Some(relays.clone()),
    }
}

/// An endpoint that reaches others through the relay only.
async fn relay_only(key: SecretKey, relays: &RelayMap) -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .relay_mode(RelayMode::Custom(relays.clone()))
        .ca_tls_config(CaTlsConfig::insecure_skip_verify())
        .clear_address_lookup()
        .clear_ip_transports()
        .bind()
        .await
        .unwrap()
}

#[derive(Debug)]
enum Dialled {
    NoAnswer,
    Failed(#[allow(dead_code)] String),
    Refused(#[allow(dead_code)] u64),
    Open(#[allow(dead_code)] Connection),
}

fn close_code(reason: &ConnectionError) -> Option<u64> {
    match reason {
        ConnectionError::ApplicationClosed(frame) => Some(frame.error_code.into_inner()),
        _ => None,
    }
}

async fn dial(endpoint: &Endpoint, addr: EndpointAddr, alpn: &[u8]) -> Dialled {
    let conn = match tokio::time::timeout(NO_ANSWER, endpoint.connect(addr, alpn)).await {
        Err(_) => return Dialled::NoAnswer,
        Ok(Err(err)) => return Dialled::Failed(format!("{err:?}")),
        Ok(Ok(conn)) => conn,
    };
    match tokio::time::timeout(Duration::from_millis(500), conn.closed()).await {
        Ok(reason) => match close_code(&reason) {
            Some(code) => Dialled::Refused(code),
            None => Dialled::Failed(format!("{reason:?}")),
        },
        Err(_) => Dialled::Open(conn),
    }
}

/// Looks at and claims `link` from a new key, keeping the claim. Returns
/// the key, the claim and what the claim gave.
async fn answer(
    link: &str,
    relays: &RelayMap,
) -> (SecretKey, Result<(Claim, Option<Number>), InvitationError>) {
    let key = SecretKey::generate();
    let invitation = Invitation::read(link).unwrap();
    let offer = match invitation::look(&invitation, &key, &phone(relays)).await {
        Ok(offer) => offer,
        Err(err) => return (key, Err(err)),
    };
    let claimed = invitation::claim(&invitation, &offer, &key, &phone(relays), |_| true).await;
    (
        key,
        claimed.map(|Claimed { claim, number }| (claim, number)),
    )
}

/// Every event raised so far.
fn drain(events: &mut tokio::sync::broadcast::Receiver<InvitationEvent>) -> Vec<InvitationEvent> {
    let mut out = Vec::new();
    while let Ok(event) = events.try_recv() {
        out.push(event);
    }
    out
}

/// Waits until `check` holds, or fails after a few seconds.
async fn eventually(what: &str, mut check: impl AsyncFnMut() -> bool) {
    for _ in 0..100 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("never: {what}");
}

/// The whole story: a phone with nothing but the invitation, relay-only,
/// looks, claims, shows a number, is let in when that number is typed,
/// then reaches the home's endpoint for away through the relay with its
/// own key and opens a stream. Before that, the home ignored that key.
/// Once it is in, the invitation is done and its door closes.
#[tokio::test]
async fn a_phone_with_nothing_but_the_invitation_joins_from_away() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays).await;
    let mut events = home.host.subscribe_invitations();
    let mut link_events = PhoneLink::subscribe(&home.host);
    let mut streams = home.host.api_streams().unwrap();
    let phone_dir = temp_dir("phone");
    let homes = Homes::open(&phone_dir, FileKeyStore::new(phone_dir.join("keys"))).unwrap();

    let made = home.invite(PhoneRole::Member).await;
    assert!(made.link.starts_with("https://pair.usevesta.com/p#"));
    assert!(!format!("{made:?}").contains(&made.link));
    let listed = home.host.invitations();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, InvitationState::Open);
    assert_eq!(listed[0].ends_at, made.ends_at);

    // "Open": a key for the home, in memory; "Not now" would keep nothing.
    let invitation = Invitation::read(&made.link).unwrap();
    let key = SecretKey::generate();
    let offer = invitation::look(&invitation, &key, &phone(&relays))
        .await
        .unwrap();
    assert_eq!(offer.home_name, "Test home");
    assert_eq!(offer.role, PhoneRole::Member);
    assert!(offer.is_home(&home.home_id()));
    assert!(!offer.is_home("another home"));

    // Before it is let in, the home's endpoint for away ignores that key.
    let early = relay_only(key.clone(), &relays).await;
    assert!(matches!(
        dial(&early, home.through(&relay), ALPN_API).await,
        Dialled::NoAnswer
    ));
    early.close().await;

    // "Join": the key is kept first, under the door's id.
    homes.keep_invitation_key(&invitation.door(), &key).unwrap();
    let claimed = invitation::claim(&invitation, &offer, &key, &phone(&relays), |claim| {
        homes.keep_claim(claim).is_ok()
    })
    .await
    .unwrap();
    let number = claimed.number.expect("the door's value arrived");
    // Opened again from the message while it waits: refused here, so the
    // claim and its key stay as they are.
    assert!(matches!(
        homes.keep_invitation_key(&invitation.door(), &SecretKey::generate()),
        Err(HomesError::AlreadyOpened)
    ));
    assert!(matches!(
        homes.keep_claim(&claimed.claim),
        Err(HomesError::AlreadyOpened)
    ));
    // Claimed: its key is never let go as if nothing had been sent.
    assert!(matches!(
        homes.drop_unanswered(&invitation.door()),
        Err(HomesError::AlreadyOpened)
    ));
    assert!(homes.opened_before(&invitation.door()));
    assert_eq!(homes.claims(), vec![claimed.claim.clone()]);
    assert!(matches!(
        &drain(&mut events)[..],
        [InvitationEvent::Answered { name, .. }] if name == "Sam"
    ));
    assert!(matches!(
        home.host.invitations()[0].state,
        InvitationState::Answered { .. }
    ));

    // Waiting: the same number again.
    let Status::Waiting(again) = invitation::status(&claimed.claim, &key, &phone(&relays))
        .await
        .unwrap()
    else {
        panic!("waiting");
    };
    assert_eq!(again.to_string(), number.to_string());

    // The admin types the number the person reads out.
    let outcome = home.host.let_in(&made.id, &number.to_string()).unwrap();
    let LetInOutcome::LetIn(added) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(added.role, PhoneRole::Member);
    assert_eq!(added.name, "Sam");
    assert_eq!(home.host.invited_by(&added.id), Some(Inviter::Panel));
    assert!(matches!(
        &drain(&mut events)[..],
        [InvitationEvent::LetIn { .. }]
    ));
    // Announced as the invitation's own (the Hub's notice), never as
    // `PhoneAdded`, which the panel takes for the phone that scanned its
    // code; the list changed.
    let mut changed = false;
    while let Ok(event) = link_events.try_recv() {
        assert!(!matches!(event, LinkEvent::PhoneAdded(_)), "{event:?}");
        changed |= matches!(event, LinkEvent::PhonesChanged);
        if let LinkEvent::Invitation(notice) = &event
            && notice.kind == vesta_core::PairingAlertKind::InvitationLetIn
        {
            assert_eq!(notice.phone.as_ref().map(|p| &p.id), Some(&added.id));
        }
    }
    assert!(changed, "the list of phones changed");

    let Status::LetIn(joined) = invitation::status(&claimed.claim, &key, &phone(&relays))
        .await
        .unwrap()
    else {
        panic!("let in");
    };
    assert_eq!(joined.home.hub, home.host.id());
    assert_eq!(joined.home.home_id, home.home_id());
    assert_eq!(joined.home.role, PhoneRole::Member);
    let told_relays = joined.home.relays.clone().unwrap();
    assert_eq!(told_relays.urls(), std::slice::from_ref(&relay));
    let home_entry = joined.home.clone();
    let entry = homes.add_invited(*joined, &invitation.door()).unwrap();
    assert_eq!(entry.home.hub, home.host.id());
    assert!(homes.claims().is_empty());
    assert!(matches!(
        homes.invitation_key(&invitation.door()),
        Err(HomesError::KeyMissing)
    ));

    // Now a phone of the home: through the relay, with its own key.
    let endpoint = crate::client::away_endpoint(key.clone(), &told_relays, &phone(&relays))
        .await
        .unwrap();
    let conn = crate::client::connect_through(
        &endpoint,
        &home_entry,
        told_relays.urls(),
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    let (mut send, _recv) = conn.open_stream().await.unwrap();
    send.write_all(b"GET /api/v1/status HTTP/1.1\r\n\r\n")
        .await
        .unwrap();
    let stream = tokio::time::timeout(Duration::from_secs(5), streams.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stream.phone_id(), added.id);

    // Its first connection: the invitation is done, the door closes.
    eventually("the invitation is done", async || {
        home.host.invitations().is_empty() && home.host.door_endpoint(&made.id).await.is_none()
    })
    .await;
    conn.close().await;
    endpoint.close().await;
    home.stop().await;
    let _ = std::fs::remove_dir_all(&phone_dir);
}

/// One phone per invitation: a second gets "Someone else used this
/// invitation", before and after the first is let in, and the admins hear
/// of it once. The first phone claiming again gets the same.
#[tokio::test]
async fn an_invitation_is_used_once() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays).await;
    let mut events = home.host.subscribe_invitations();
    let made = home.invite(PhoneRole::Member).await;

    let (first_key, first) = answer(&made.link, &relays).await;
    let (first_claim, number) = first.unwrap();
    let number = number.unwrap();
    // The first phone looking again (it never would): used, and nobody is
    // told someone else tried.
    let invitation = Invitation::read(&made.link).unwrap();
    let offer_again = invitation::look(&invitation, &first_key, &phone(&relays)).await;
    assert_eq!(offer_again.unwrap_err(), InvitationError::Used);
    assert!(
        !drain(&mut events)
            .iter()
            .any(|event| matches!(event, InvitationEvent::TriedAgain { .. })),
        "the same phone is not someone else"
    );
    let (_, second) = answer(&made.link, &relays).await;
    assert_eq!(second.unwrap_err(), InvitationError::Used);

    home.host.let_in(&made.id, &number.to_string()).unwrap();
    let (_, third) = answer(&made.link, &relays).await;
    assert_eq!(third.unwrap_err(), InvitationError::Used);
    let tried: Vec<_> = drain(&mut events)
        .into_iter()
        .filter(|event| matches!(event, InvitationEvent::TriedAgain { .. }))
        .collect();
    assert_eq!(tried.len(), 1, "told once: {tried:?}");
    // The first phone is still the one let in.
    assert!(matches!(
        invitation::status(&first_claim, &first_key, &phone(&relays)).await,
        Ok(Status::LetIn(_))
    ));
    home.stop().await;
}

/// Not let in, in each way: an admin says no; three wrong numbers; the
/// wait ends; the invitation is cancelled (its door goes silent).
#[tokio::test]
async fn every_way_of_not_being_let_in() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let clock = TestClock::new();
    let home = {
        let clock = clock.clone();
        Home::start_with(&relays, move |options| options.clock = clock).await
    };
    let mut events = home.host.subscribe_invitations();

    // An admin says no.
    let made = home.invite(PhoneRole::Member).await;
    let (key, claimed) = answer(&made.link, &relays).await;
    let (claim, _) = claimed.unwrap();
    home.host.refuse_invitation(&made.id).unwrap();
    assert!(matches!(
        invitation::status(&claim, &key, &phone(&relays)).await,
        Ok(Status::NotLetIn)
    ));
    // Told once, the door closes.
    eventually("the refused invitation's door closes", async || {
        home.host.door_endpoint(&made.id).await.is_none()
    })
    .await;
    assert!(home.host.invitations().is_empty());

    // Three wrong numbers.
    let made = home.invite(PhoneRole::Member).await;
    let (key, claimed) = answer(&made.link, &relays).await;
    let (claim, number) = claimed.unwrap();
    let number = number.unwrap();
    let wrong = (0..3)
        .map(|n| Number::parse(&format!("00000{n}")).unwrap())
        .find(|n| !n.ct_eq(&number))
        .unwrap()
        .to_string();
    assert_eq!(
        home.host.let_in(&made.id, "12 34"),
        Err(InviteError::NotANumber),
        "not a number: never counted"
    );
    assert_eq!(
        home.host.let_in(&made.id, &wrong),
        Ok(LetInOutcome::WrongNumber { tries_left: 2 })
    );
    assert_eq!(
        home.host.let_in(&made.id, &wrong),
        Ok(LetInOutcome::WrongNumber { tries_left: 1 })
    );
    assert_eq!(
        home.host.let_in(&made.id, &wrong),
        Ok(LetInOutcome::NotLetIn)
    );
    assert_eq!(
        home.host.let_in(&made.id, &number.to_string()),
        Err(InviteError::Decided),
        "the right number is too late"
    );
    assert!(matches!(
        invitation::status(&claim, &key, &phone(&relays)).await,
        Ok(Status::NotLetIn)
    ));
    let phones = PhoneLink::phones(&home.host).await;
    assert!(phones.is_empty(), "nobody joined");

    // The wait ends: a day after the answer, nobody let it in.
    let made = home.invite(PhoneRole::Member).await;
    let (_, claimed) = answer(&made.link, &relays).await;
    claimed.unwrap();
    drain(&mut events);
    clock.advance(Duration::from_secs(24 * 3600 + 1));
    eventually("the wait ends", async || {
        home.host.door_endpoint(&made.id).await.is_none()
    })
    .await;
    assert!(drain(&mut events).iter().any(|event| matches!(
        event,
        InvitationEvent::Ended { answered: true, id, .. } if *id == made.id
    )));
    assert_eq!(
        home.host.let_in(&made.id, "000000"),
        Err(InviteError::Unknown)
    );

    // The wait ends while the phone's question is held at the door: it
    // hears "ended", or nothing (the door goes silent; the phone knows the
    // end by its own clock), never that it did something wrong.
    let made = home.invite(PhoneRole::Member).await;
    let (key, claimed) = answer(&made.link, &relays).await;
    let (claim, _) = claimed.unwrap();
    let held = {
        let (claim, key, options) = (claim.clone(), key.clone(), phone(&relays));
        tokio::spawn(async move { invitation::status(&claim, &key, &options).await })
    };
    // The first answer comes at once; the next question is the one held.
    assert!(matches!(held.await.unwrap(), Ok(Status::Waiting(_))));
    let held = {
        let (claim, key, options) = (claim.clone(), key.clone(), phone(&relays));
        tokio::spawn(async move { invitation::status(&claim, &key, &options).await })
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    clock.advance(Duration::from_secs(24 * 3600 + 1));
    let got = held.await.unwrap();
    assert!(
        matches!(got, Ok(Status::Ended) | Err(InvitationError::Unreachable)),
        "{got:?}"
    );
    drain(&mut events);

    // Cancelled while its question is held: the door goes silent, never
    // "didn't work".
    let made = home.invite(PhoneRole::Member).await;
    let (key, claimed) = answer(&made.link, &relays).await;
    let (claim, _) = claimed.unwrap();
    assert!(matches!(
        invitation::status(&claim, &key, &phone(&relays)).await,
        Ok(Status::Waiting(_))
    ));
    let held = {
        let (claim, key, options) = (claim.clone(), key.clone(), phone(&relays));
        tokio::spawn(async move { invitation::status(&claim, &key, &options).await })
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    home.host.cancel_invitation(&made.id).unwrap();
    assert_eq!(
        held.await.unwrap().unwrap_err(),
        InvitationError::Unreachable
    );
    drain(&mut events);

    // Cancelled while it waits: the door goes silent.
    let made = home.invite(PhoneRole::Member).await;
    let (key, claimed) = answer(&made.link, &relays).await;
    let (claim, _) = claimed.unwrap();
    home.host.cancel_invitation(&made.id).unwrap();
    assert!(matches!(
        drain(&mut events).last(),
        Some(InvitationEvent::Cancelled { .. })
    ));
    eventually("the cancelled door closes", async || {
        home.host.door_endpoint(&made.id).await.is_none()
    })
    .await;
    assert_eq!(
        invitation::status(&claim, &key, &phone(&relays))
            .await
            .unwrap_err(),
        InvitationError::Unreachable
    );
    home.stop().await;
}

/// What an invitation may be: a member or a guest for at most 31 days,
/// never an admin; no guest while guests are kept at home; at most 4 open;
/// only while the home can be reached away from home, and switching that
/// off cancels them all. A claim changes neither the role nor the end, and
/// a guest's end ends the invitation.
#[tokio::test]
async fn what_an_invitation_may_be() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let clock = TestClock::new();
    let home = {
        let clock = clock.clone();
        Home::start_with(&relays, move |options| options.clock = clock).await
    };
    let now = clock.now();
    let ask = |role, guest_until| Invite {
        name: "Sam".to_owned(),
        role,
        guest_until,
        by: Inviter::Panel,
    };
    let over_31_days = now + SignedDuration::from_hours(31 * 24 + 1);
    for (invite, refused) in [
        (ask(PhoneRole::Admin, None), InviteError::InvalidGrant),
        (ask(PhoneRole::Guest, None), InviteError::InvalidGrant),
        (
            ask(PhoneRole::Guest, Some(over_31_days)),
            InviteError::InvalidGrant,
        ),
        (ask(PhoneRole::Guest, Some(now)), InviteError::InvalidGrant),
        (
            Invite {
                name: "\u{200b} ".to_owned(),
                ..ask(PhoneRole::Member, None)
            },
            InviteError::InvalidName,
        ),
    ] {
        assert_eq!(home.host.invite(invite).await.unwrap_err(), refused);
    }

    // A guest for two hours: the invitation ends with the guest's time,
    // and the end is in the link, in whole minutes.
    let until = now + SignedDuration::from_hours(2);
    let guest = home
        .host
        .invite(ask(PhoneRole::Guest, Some(until)))
        .await
        .unwrap();
    assert!(guest.ends_at <= until && guest.ends_at > until - SignedDuration::from_mins(1));
    assert_eq!(
        Invitation::read(&guest.link).unwrap().ends_at(),
        guest.ends_at
    );
    let (key, claimed) = answer(&guest.link, &relays).await;
    let (claim, number) = claimed.unwrap();
    assert_eq!(claim.role(), PhoneRole::Guest);
    let LetInOutcome::LetIn(phone_added) = home
        .host
        .let_in(&guest.id, &number.unwrap().to_string())
        .unwrap()
    else {
        panic!("let in");
    };
    assert_eq!(phone_added.role, PhoneRole::Guest);
    assert_eq!(phone_added.expires_at, Some(until));
    let Ok(Status::LetIn(joined)) = invitation::status(&claim, &key, &phone(&relays)).await else {
        panic!("let in");
    };
    assert_eq!(joined.home.expires_at, Some(until));

    // At most four waiting. The guest's, let in, no longer counts: it is
    // spent, and nobody could cancel it to make room.
    let mut open = Vec::new();
    for _ in 0..4 {
        open.push(home.invite(PhoneRole::Member).await);
    }
    assert_eq!(
        home.host
            .invite(ask(PhoneRole::Member, None))
            .await
            .unwrap_err(),
        InviteError::TooMany
    );

    // A guest's end passes: its invitation ends with it.
    clock.advance(Duration::from_secs(2 * 3600 + 1));
    eventually("the guest's invitation ends", async || {
        home.host.door_endpoint(&guest.id).await.is_none()
    })
    .await;

    // Switched off: every invitation is cancelled, and none can be made.
    let mut events = home.host.subscribe_invitations();
    home.host.set_away(None).await.unwrap();
    let cancelled = drain(&mut events)
        .into_iter()
        .filter(|event| matches!(event, InvitationEvent::Cancelled { .. }))
        .count();
    assert_eq!(cancelled, 4);
    assert!(home.host.invitations().is_empty());
    for made in &open {
        eventually("every door closes", async || {
            home.host.door_endpoint(&made.id).await.is_none()
        })
        .await;
    }
    assert_eq!(
        home.host
            .invite(ask(PhoneRole::Member, None))
            .await
            .unwrap_err(),
        InviteError::Unavailable
    );
    home.stop().await;

    // A home that keeps guests at home makes no guest invitation.
    let home = Home::start_with(&relays, |options| options.guests = GuestReach::AtHome).await;
    let until = Timestamp::now() + SignedDuration::from_hours(2);
    assert_eq!(
        home.host
            .invite(ask(PhoneRole::Guest, Some(until)))
            .await
            .unwrap_err(),
        InviteError::GuestsAtHomeOnly
    );
    home.stop().await;
}

/// The wall clock set back keeps nothing open: the monotonic clock ends
/// the invitation as well, and it never comes back.
#[tokio::test]
async fn the_clock_set_back_keeps_no_invitation_open() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let clock = TestClock::new();
    let home = {
        let clock = clock.clone();
        Home::start_with(&relays, move |options| options.clock = clock).await
    };
    let made = home.invite(PhoneRole::Member).await;
    clock.set_wall(clock.now() - SignedDuration::from_hours(48));
    clock.advance_monotonic(Duration::from_secs(24 * 3600 + 60));
    eventually("the invitation ends", async || {
        home.host.door_endpoint(&made.id).await.is_none()
    })
    .await;
    assert!(home.host.invitations().is_empty());
    clock.set_wall(clock.now() - SignedDuration::from_hours(24));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(home.host.invitations().is_empty());
    home.stop().await;
}

/// Keys that may never answer: one of the home's phones (whose role never
/// changes), one removed, the home's own and the door's own. Removing the
/// phone that made an invitation cancels it.
#[tokio::test]
async fn keys_that_may_never_answer() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays).await;
    let admin = home.add_at_home(PhoneRole::Admin).await;
    let guest = home.add_at_home(PhoneRole::Guest).await;
    let made = home.invite(PhoneRole::Member).await;
    let invitation = Invitation::read(&made.link).unwrap();

    // One of the home's phones: its key never reaches the exchange.
    for key in [&admin, &guest] {
        assert_eq!(
            invitation::look(&invitation, key, &phone(&relays))
                .await
                .unwrap_err(),
            InvitationError::Broken
        );
    }
    let roles: Vec<PhoneRole> = PhoneLink::phones(&home.host)
        .await
        .iter()
        .map(|phone| phone.role)
        .collect();
    assert_eq!(roles, [PhoneRole::Admin, PhoneRole::Guest]);

    // A removed phone's key: refused too.
    let guest_id = PhoneLink::phones(&home.host).await[1].id.clone();
    PhoneLink::remove_phone(&home.host, &guest_id)
        .await
        .unwrap();
    assert_eq!(
        invitation::look(&invitation, &guest, &phone(&relays))
            .await
            .unwrap_err(),
        InvitationError::Broken
    );

    // The home's own key and the door's: refused by the same rule (asked
    // directly: either on the relay would push the real one off it).
    {
        let shared = &home.host.shared;
        let state = shared.lock();
        let door = super::door::tests_door(&made.id, invitation.door());
        assert!(shared.refused_at(&state, &door, &home.host.id()));
        assert!(shared.refused_at(&state, &door, &invitation.door()));
        assert!(!shared.refused_at(&state, &door, &SecretKey::generate().public()));
    }

    // An invitation made from a phone ends when that phone is removed.
    let admin_id = PhoneLink::phones(&home.host).await[0].id.clone();
    let from_phone = home
        .host
        .invite(Invite {
            name: "Robin".to_owned(),
            role: PhoneRole::Member,
            guest_until: None,
            by: Inviter::Phone {
                id: admin_id.clone(),
            },
        })
        .await
        .unwrap();
    let mut events = home.host.subscribe_invitations();
    PhoneLink::remove_phone(&home.host, &admin_id)
        .await
        .unwrap();
    assert!(matches!(
        &drain(&mut events)[..],
        [InvitationEvent::Cancelled { why: super::CancelReason::InviterRemoved, id, .. }] if *id == from_phone.id
    ));
    eventually("its door closes", async || {
        home.host.door_endpoint(&from_phone.id).await.is_none()
    })
    .await;
    home.stop().await;
}

/// Only the phone that answered hears its status: any other key asking is
/// closed without an answer.
#[tokio::test]
async fn only_the_phone_that_answered_hears_its_status() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays).await;
    let made = home.invite(PhoneRole::Member).await;
    let (_, claimed) = answer(&made.link, &relays).await;
    let (claim, _) = claimed.unwrap();
    let stranger = SecretKey::generate();
    assert_eq!(
        invitation::status(&claim, &stranger, &phone(&relays))
            .await
            .unwrap_err(),
        InvitationError::Broken
    );
    home.stop().await;
}

/// A restart keeps an open invitation and a waiting claim, with the same
/// number; a damaged `invitations.json` drops them and says so.
#[tokio::test]
async fn invitations_survive_a_restart() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let dir = temp_dir("restart");
    let start = |dir: PathBuf| {
        let relays = relays.clone();
        async move {
            let host = LinkHost::start(options(&relays, dir.clone()))
                .await
                .unwrap();
            Home { host, dir }
        }
    };
    let home = start(dir.clone()).await;
    let open = home.invite(PhoneRole::Member).await;
    let waiting = home.invite(PhoneRole::Member).await;
    let (key, claimed) = answer(&waiting.link, &relays).await;
    let (claim, number) = claimed.unwrap();
    let number = number.unwrap();
    home.host.shutdown().await;
    drop(home);

    let home = start(dir.clone()).await;
    assert_eq!(home.host.invitations().len(), 2);
    let Ok(Status::Waiting(again)) = invitation::status(&claim, &key, &phone(&relays)).await else {
        panic!("still waiting");
    };
    assert_eq!(again.to_string(), number.to_string());
    let (_, still_open) = answer(&open.link, &relays).await;
    assert!(still_open.is_ok(), "{still_open:?}");
    assert!(matches!(
        home.host.let_in(&waiting.id, &number.to_string()),
        Ok(LetInOutcome::LetIn(_))
    ));
    home.host.shutdown().await;
    drop(home);

    std::fs::write(dir.join(crate::store::INVITATIONS_FILE), b"{ damaged").unwrap();
    let home = start(dir.clone()).await;
    assert!(home.host.invitations().is_empty());
    let mut events = home.host.subscribe_invitations();
    assert_eq!(events.try_recv().unwrap(), InvitationEvent::Lost);
    home.stop().await;
}

/// The door has no address of any kind: no direct address, no socket
/// (and so no address from QUIC address discovery); a connection to it
/// has relay paths only.
#[tokio::test]
async fn the_door_has_no_address_at_all() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays).await;
    let made = home.invite(PhoneRole::Member).await;
    let door = home.host.door_endpoint(&made.id).await.unwrap();
    assert_eq!(door.addr().ip_addrs().count(), 0);
    assert!(door.bound_sockets().is_empty());
    assert!(door.addr().relay_urls().next().is_some());
    // No socket, so no QUIC address discovery either: iroh runs it only
    // with an IP transport (`socket.rs`, `has_ip_transports`), and its
    // report is not public in iroh 1.5 without an unstable feature.

    let invitation = Invitation::read(&made.link).unwrap();
    let key = SecretKey::generate();
    let endpoint = invitation::endpoint(
        key.clone(),
        &RelayList::new(relays.urls::<Vec<RelayUrl>>()).unwrap(),
        &phone(&relays),
    )
    .await
    .unwrap();
    assert!(endpoint.bound_sockets().is_empty());
    let addr = EndpointAddr::from_parts(
        invitation.door(),
        relays
            .urls::<Vec<RelayUrl>>()
            .into_iter()
            .map(TransportAddr::Relay),
    );
    let conn = endpoint.connect(addr, ALPN_INVITE).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let paths = conn.paths();
    assert!(!paths.is_empty());
    assert!(paths.iter().all(|path| path.is_relay()), "relay paths only");
    conn.close(0u32.into(), b"");
    endpoint.close().await;
    home.stop().await;
}

/// The phone's endpoint for an invitation keeps no TLS session tickets: a
/// second connection to the door never carries early data. An endpoint
/// with iroh's default does, so the test can fail.
#[tokio::test]
async fn the_phone_never_sends_early_data_to_a_door() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays).await;
    let made = home.invite(PhoneRole::Member).await;
    let door = Invitation::read(&made.link).unwrap().door();
    let addr = EndpointAddr::from_parts(
        door,
        relays
            .urls::<Vec<RelayUrl>>()
            .into_iter()
            .map(TransportAddr::Relay),
    );
    let list = RelayList::new(relays.urls::<Vec<RelayUrl>>()).unwrap();
    for keeps_tickets in [true, false] {
        let key = SecretKey::generate();
        let endpoint = if keeps_tickets {
            relay_only(key, &relays).await
        } else {
            invitation::endpoint(key, &list, &phone(&relays))
                .await
                .unwrap()
        };
        let first = endpoint.connect(addr.clone(), ALPN_INVITE).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        first.close(0u32.into(), b"");
        // The door's pool holds one handshake per key: let the first go.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let connecting = endpoint
            .connect_with_opts(addr.clone(), ALPN_INVITE, Default::default())
            .await
            .unwrap();
        let early = connecting.into_0rtt().is_ok();
        assert_eq!(
            early, keeps_tickets,
            "early data with tickets: {keeps_tickets}"
        );
        endpoint.close().await;
    }
    home.stop().await;
}

/// Made-up keys through the relay, without the secret: each gets a
/// handshake at most and no answer; the phone that answered still gets
/// its status meanwhile.
#[tokio::test]
async fn strangers_at_the_door_get_nothing_and_crowd_out_nobody() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays).await;
    let made = home.invite(PhoneRole::Member).await;
    let (key, claimed) = answer(&made.link, &relays).await;
    let (claim, _) = claimed.unwrap();
    let door = Invitation::read(&made.link).unwrap().door();
    let addr = EndpointAddr::from_parts(
        door,
        relays
            .urls::<Vec<RelayUrl>>()
            .into_iter()
            .map(TransportAddr::Relay),
    );
    let mut strangers = Vec::new();
    for _ in 0..8 {
        let endpoint = relay_only(SecretKey::generate(), &relays).await;
        if let Ok(Ok(conn)) =
            tokio::time::timeout(NO_ANSWER, endpoint.connect(addr.clone(), ALPN_INVITE)).await
        {
            // A wrong secret: closed without a word.
            let (mut send, mut recv) = conn.open_bi().await.unwrap();
            write_frame(
                &mut send,
                &Request::Claim(crate::payload::PairingSecret::generate().unwrap()).encode(),
            )
            .await
            .unwrap();
            assert!(read_frame(&mut recv, frame::MAX_ANSWER).await.is_none());
            assert_eq!(
                close_code(&conn.closed().await),
                Some(u64::from(close::BAD_REQUEST))
            );
        }
        strangers.push(endpoint);
    }
    assert!(matches!(
        invitation::status(&claim, &key, &phone(&relays)).await,
        Ok(Status::Waiting(_))
    ));
    for endpoint in strangers {
        endpoint.close().await;
    }
    home.stop().await;
}

/// The door's gate, as a function: a hundred made-up keys take at most
/// the door's pool, one place each, and never the one kept for the phone
/// that answered; anything not through a relay is ignored.
#[test]
fn a_hundred_keys_take_at_most_the_doors_pool() {
    use super::door::{CLAIMANT_POOL, DOOR_POOL, door_slot, tests_door};
    use iroh::endpoint::IncomingAddr;

    let claimant = SecretKey::generate().public();
    let door = tests_door("id", SecretKey::generate().public());
    super::door::tests_set_claimant(&door, claimant);
    let url: RelayUrl = "https://relay.example.".parse().unwrap();
    let relayed = |endpoint_id| IncomingAddr::Relay {
        url: url.clone(),
        endpoint_id,
    };
    let mut held = Vec::new();
    for _ in 0..100 {
        if let Some(slot) = door_slot(relayed(SecretKey::generate().public()), &door) {
            held.push(slot);
        }
    }
    assert_eq!(held.len(), DOOR_POOL);
    // One key, one place.
    held.clear();
    let one = SecretKey::generate().public();
    let first = door_slot(relayed(one), &door);
    assert!(first.is_some());
    assert!(door_slot(relayed(one), &door).is_none());
    drop(first);
    // The phone that answered: its own pool, whatever the others hold.
    for _ in 0..DOOR_POOL {
        held.push(door_slot(relayed(SecretKey::generate().public()), &door).unwrap());
    }
    let mine: Vec<_> = (0..CLAIMANT_POOL)
        .map(|_| door_slot(relayed(claimant), &door).expect("the claimant's own pool"))
        .collect();
    assert_eq!(mine.len(), CLAIMANT_POOL);
    // Not through a relay: ignored.
    assert!(
        door_slot(
            IncomingAddr::Ip("192.168.1.20:4000".parse().unwrap()),
            &door
        )
        .is_none()
    );
}

/// A door of someone else's (a link changed on its way) that misbehaves:
/// it reveals a value it did not commit to, says this phone did not
/// answer after its value was sent, breaks off and starts again, or lets
/// it into a home it already has or one the offer did not name. Each ends
/// the invitation on the phone, which never sends its value twice and
/// never loses a home.
#[tokio::test]
async fn a_door_that_misbehaves_gets_one_value_and_no_home() {
    let (relays, relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home_tag_id = "the fake home".to_owned();
    for behaviour in [
        Fake::RevealsAnother,
        Fake::SaysNotYours,
        Fake::BreaksOff,
        Fake::LetsIntoAnotherHome,
        Fake::LetsIntoAHomeHere,
    ] {
        let fake = FakeDoor::start(&relays, behaviour, home_tag_id.clone()).await;
        let link = fake.link(&relay);
        let phone_dir = temp_dir("phone");
        let homes = Homes::open(&phone_dir, FileKeyStore::new(phone_dir.join("keys"))).unwrap();
        // A home this phone already has: the one the fake door names.
        let here = crate::client::Joined {
            home: crate::client::Home {
                hub: fake.other_home,
                home_id: "a home here".to_owned(),
                home_name: "Here".to_owned(),
                role: PhoneRole::Admin,
                expires_at: None,
                addrs: vec!["192.168.1.20:4000".parse().unwrap()],
                lookup: None,
                relays: None,
            },
            key: SecretKey::generate(),
        };
        homes.add(here).unwrap();
        let before = homes.list();

        let invitation = Invitation::read(&link).unwrap();
        let key = SecretKey::generate();
        let offer = invitation::look(&invitation, &key, &phone(&relays))
            .await
            .unwrap();
        homes.keep_invitation_key(&invitation.door(), &key).unwrap();
        let claimed = invitation::claim(&invitation, &offer, &key, &phone(&relays), |claim| {
            homes.keep_claim(claim).is_ok()
        })
        .await;
        let outcome = match claimed {
            Ok(Claimed { claim, number }) => {
                // Whatever came back, every later step is a status request.
                let mut last = Ok(number.map(Status::Waiting));
                for _ in 0..2 {
                    last = invitation::status(&claim, &key, &phone(&relays))
                        .await
                        .map(Some);
                }
                match last {
                    Ok(Some(Status::LetIn(joined))) => {
                        match homes.add_invited(*joined, &claim.door()) {
                            Err(HomesError::AlreadyHere) => Err(InvitationError::Broken),
                            other => panic!("{behaviour:?}: {other:?}"),
                        }
                    }
                    other => other.map(|_| ()),
                }
            }
            Err(err) => Err(err),
        };
        assert!(outcome.is_err(), "{behaviour:?}: {outcome:?}");
        assert_eq!(fake.values_sent(), 1, "{behaviour:?}: one value, once");
        assert_eq!(homes.list(), before, "{behaviour:?}: no home changed");
        fake.stop().await;
        let _ = std::fs::remove_dir_all(&phone_dir);
    }
}

/// Someone in the middle: a door of theirs in the link the person got,
/// and the real invitation in their hands. They answer the real door with
/// a key of theirs first, then take the person's answer at their own door,
/// having committed to a value before the person's was sent. The number on
/// the person's phone is not the one the home expects for them, so typing
/// it lets nobody in. The values are fixed, so the test is decided by its
/// inputs, not by one chance in a million.
#[tokio::test]
async fn someone_in_the_middle_gets_nobody_in() {
    let (relays, relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays).await;
    let made = home.invite(PhoneRole::Member).await;
    let real = Invitation::read(&made.link).unwrap();
    let middle = FakeDoor::start(&relays, Fake::InTheMiddle, String::new()).await;
    let link = middle.link(&relay);

    // In order: the attacker's value, the real door's, the person's.
    invite::fixed::push([[0x41; 16], [0x48; 16], [0x50; 16]]);
    let attacker = SecretKey::generate();
    let real_offer = invitation::look(&real, &attacker, &phone(&relays))
        .await
        .unwrap();
    let at_home = invitation::claim(&real, &real_offer, &attacker, &phone(&relays), |_| true)
        .await
        .unwrap();
    let attacker_number = at_home.number.unwrap();

    // The person looks and answers at the attacker's door, which shows the
    // real offer and has committed to its own value.
    middle.show(real_offer);
    let person = SecretKey::generate();
    let invitation = Invitation::read(&link).unwrap();
    let offer = invitation::look(&invitation, &person, &phone(&relays))
        .await
        .unwrap();
    let person_number = invitation::claim(&invitation, &offer, &person, &phone(&relays), |_| true)
        .await
        .unwrap()
        .number
        .unwrap();
    assert!(
        !person_number.ct_eq(&attacker_number),
        "with these values the two numbers differ"
    );
    // The person reads their number to the admin, who types it.
    assert_eq!(
        home.host.let_in(&made.id, &person_number.to_string()),
        Ok(LetInOutcome::WrongNumber { tries_left: 2 })
    );
    assert!(PhoneLink::phones(&home.host).await.is_empty());
    // And the attacker cannot answer the real door again for a new draw.
    let (_, again) = answer(&made.link, &relays).await;
    assert_eq!(again.unwrap_err(), InvitationError::Used);
    middle.stop().await;
    home.stop().await;
}

/// Every line logged on this thread from now on, at every level.
///
/// tracing caches, for the whole process, whether each line (each place in
/// the code that logs) is wanted, decided on the thread that reaches it
/// first. Tests run in parallel, so another test's thread often reaches a
/// line first, and a test that only listens on its own thread lost those
/// lines on every thread, its own included: this test now and then
/// captured almost nothing ("the log was captured"). Two ways that
/// happened, both avoided here:
/// - a scoped subscriber (`set_default`): the other thread has none, and
///   the line was cached as unwanted;
/// - a filter that looks at the thread (`filter_fn`, which treats its
///   answer as fixed per line and caches it).
///
/// So one subscriber for the whole test run, seen by every thread, whose
/// filter is asked for each line as it is logged (`dynamic_filter_fn`) and
/// keeps what the threads that asked for it log.
fn capture_logs() -> Arc<Mutex<Vec<u8>>> {
    use std::cell::RefCell;
    use std::io::Write;
    use std::sync::Once;
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::SubscriberExt;

    thread_local! {
        static CAPTURING: RefCell<Option<Arc<Mutex<Vec<u8>>>>> = const { RefCell::new(None) };
    }
    struct ThisThread;
    impl Write for ThisThread {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            CAPTURING.with(|capturing| {
                if let Some(log) = &*capturing.borrow() {
                    log.lock().unwrap().extend_from_slice(bytes);
                }
            });
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let capture = tracing_subscriber::fmt::layer()
            .with_writer(|| ThisThread)
            .with_ansi(false)
            .with_filter(tracing_subscriber::filter::dynamic_filter_fn(|_, _| {
                CAPTURING.with(|capturing| capturing.borrow().is_some())
            }));
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(capture))
            .unwrap();
    });
    // Lines cached as unwanted before the subscriber was set ask again.
    tracing::callsite::rebuild_interest_cache();
    let log = Arc::default();
    CAPTURING.with(|capturing| *capturing.borrow_mut() = Some(Arc::clone(&log)));
    log
}

/// Nothing logged ever holds an invitation's secret, its link, a door's
/// key or a value of the exchange: every line at every level, on the
/// test's thread (where the home, its doors and the phone all run),
/// through a whole invitation.
#[tokio::test]
async fn the_logs_never_hold_an_invitations_secrets() {
    let captured = capture_logs();

    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays).await;
    let made = home.invite(PhoneRole::Member).await;
    let (key, claimed) = answer(&made.link, &relays).await;
    let (claim, number) = claimed.unwrap();
    let wrong = (0..3)
        .map(|n| Number::parse(&format!("00000{n}")).unwrap())
        .find(|n| !n.ct_eq(number.as_ref().unwrap()))
        .unwrap();
    let _ = home.host.let_in(&made.id, &wrong.to_string());
    home.host
        .let_in(&made.id, &number.unwrap().to_string())
        .unwrap();
    let _ = invitation::status(&claim, &key, &phone(&relays)).await;
    let door_key = {
        let state = home.host.shared.lock();
        state
            .invites
            .get(&made.id)
            .map(|stored| stored.door_key().to_bytes())
    };
    home.stop().await;

    let payload = crate::payload::InvitationPayload::from_link(&made.link).unwrap();
    let text = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert!(text.len() > 1000, "the log was captured");
    let b64 = |bytes: &[u8]| {
        use base64::Engine;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    };
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let secret = payload.secret.expose();
    let fragment = made.link.split_once('#').unwrap().1;
    let mut needles = vec![
        fragment.to_owned(),
        b64(secret),
        hex(secret),
        format!("{secret:?}"),
    ];
    if let Some(door_key) = door_key {
        needles.extend([b64(&door_key), hex(&door_key)]);
    }
    for needle in needles {
        assert!(!text.contains(&needle), "the log holds {needle}");
    }
}

/// The scripts of [`FakeDoor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fake {
    /// Reveals a value it did not commit to.
    RevealsAnother,
    /// Takes the value, then says this phone did not answer.
    SaysNotYours,
    /// Takes the value, breaks off, and on the next connection commits
    /// again as if nothing had happened.
    BreaksOff,
    /// Waits correctly, then lets the phone in to a home the offer did not
    /// name.
    LetsIntoAnotherHome,
    /// Lets the phone in to a home it already has, with a tag that matches.
    LetsIntoAHomeHere,
    /// Someone in the middle: shows the offer it is given, commits to a
    /// value of its own, reveals it.
    InTheMiddle,
}

/// A door that is not a home's: an endpoint on the relay for tests that
/// speaks `vesta/invite/1` as its script says.
struct FakeDoor {
    endpoint: Endpoint,
    task: tokio::task::JoinHandle<()>,
    secret: crate::payload::PairingSecret,
    nonces: Arc<Mutex<usize>>,
    offer: Arc<Mutex<Option<Offer>>>,
    /// The key of the home the phone already has.
    other_home: iroh::EndpointId,
}

impl FakeDoor {
    async fn start(relays: &RelayMap, behaviour: Fake, home_id: String) -> Self {
        let endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::generate())
            .relay_mode(RelayMode::Custom(relays.clone()))
            .ca_tls_config(CaTlsConfig::insecure_skip_verify())
            .clear_address_lookup()
            .clear_ip_transports()
            .alpns(vec![ALPN_INVITE.to_vec()])
            .bind()
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), endpoint.online())
            .await
            .unwrap();
        let nonces = Arc::new(Mutex::new(0));
        let offer = Arc::new(Mutex::new(None));
        let other_home = SecretKey::generate().public();
        let task = tokio::spawn(run_fake(
            endpoint.clone(),
            behaviour,
            home_id,
            nonces.clone(),
            offer.clone(),
            other_home,
        ));
        Self {
            endpoint,
            task,
            secret: crate::payload::PairingSecret::generate().unwrap(),
            nonces,
            offer,
            other_home,
        }
    }

    fn link(&self, relay: &RelayUrl) -> String {
        crate::payload::InvitationPayload {
            door: self.endpoint.id(),
            secret: self.secret.clone(),
            ends_at: crate::payload::to_minute(Timestamp::now() + SignedDuration::from_hours(24)),
            relays: RelayList::new([relay.clone()]).unwrap(),
        }
        .to_link("pair.usevesta.com")
        .unwrap()
    }

    fn show(&self, offer: Offer) {
        *self.offer.lock().unwrap() = Some(offer);
    }

    fn values_sent(&self) -> usize {
        *self.nonces.lock().unwrap()
    }

    async fn stop(self) {
        self.task.abort();
        self.endpoint.close().await;
    }
}

async fn run_fake(
    endpoint: Endpoint,
    behaviour: Fake,
    home_id: String,
    nonces: Arc<Mutex<usize>>,
    shown: Arc<Mutex<Option<Offer>>>,
    other_home: iroh::EndpointId,
) {
    let door = endpoint.id();
    let mut committed: Option<[u8; 16]> = None;
    while let Some(incoming) = endpoint.accept().await {
        let Ok(conn) = incoming.await else { continue };
        let Ok((mut send, mut recv)) = conn.accept_bi().await else {
            continue;
        };
        let Some(body) = read_frame(&mut recv, frame::MAX_REQUEST).await else {
            continue;
        };
        let reply = |answer: DoorAnswer| serde_json::to_vec(&answer).unwrap();
        let tag_id = if behaviour == Fake::LetsIntoAHomeHere {
            "a home here".to_owned()
        } else {
            home_id.clone()
        };
        match body.first().copied() {
            Some(frame::LOOK) => {
                let answer = match shown.lock().unwrap().clone() {
                    Some(offer) => DoorAnswer::Offer {
                        home_tag: Bytes(invite::home_tag(&tag_id, &door)),
                        home_name: offer.home_name,
                        role: offer.role,
                        guest_until: offer.guest_until,
                        ends_at: offer.ends_at,
                    },
                    None => DoorAnswer::Offer {
                        home_tag: Bytes(invite::home_tag(&tag_id, &door)),
                        home_name: "Somewhere".to_owned(),
                        role: PhoneRole::Member,
                        guest_until: None,
                        ends_at: Timestamp::now() + SignedDuration::from_hours(24),
                    },
                };
                write_frame(&mut send, &reply(answer)).await;
                let _ = send.finish();
                let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
            }
            Some(frame::CLAIM) => {
                let h = [0x77u8; 16];
                committed = Some(h);
                write_frame(
                    &mut send,
                    &reply(DoorAnswer::Committed {
                        commit: Bytes(invite::commitment(&h)),
                    }),
                )
                .await;
                if read_frame(&mut recv, frame::MAX_REQUEST)
                    .await
                    .is_some_and(|nonce| nonce.first() == Some(&frame::NONCE))
                {
                    *nonces.lock().unwrap() += 1;
                }
                match behaviour {
                    Fake::RevealsAnother => {
                        write_frame(
                            &mut send,
                            &reply(DoorAnswer::Revealed {
                                value: Bytes([0x78; 16]),
                            }),
                        )
                        .await;
                        let _ = send.finish();
                    }
                    Fake::SaysNotYours => {
                        conn.close(close::BAD_REQUEST.into(), b"");
                    }
                    Fake::BreaksOff => {
                        conn.close(0u32.into(), b"");
                    }
                    _ => {
                        write_frame(&mut send, &reply(DoorAnswer::Revealed { value: Bytes(h) }))
                            .await;
                        let _ = send.finish();
                    }
                }
                let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
            }
            Some(frame::STATUS) => {
                let answer = match behaviour {
                    Fake::SaysNotYours => {
                        conn.close(close::BAD_REQUEST.into(), b"");
                        continue;
                    }
                    // Commits again as if the claim had never been made.
                    Fake::BreaksOff => DoorAnswer::Committed {
                        commit: Bytes(invite::commitment(&[0x79; 16])),
                    },
                    Fake::LetsIntoAnotherHome => DoorAnswer::LetIn {
                        home: other_home,
                        home_id: "not the offer's home".to_owned(),
                        home_name: "Elsewhere".to_owned(),
                        role: PhoneRole::Admin,
                        guest_until: None,
                        lookup: crate::lookup::LookupSecret::from_bytes([1; 32]),
                        relays: Vec::new(),
                    },
                    Fake::LetsIntoAHomeHere => DoorAnswer::LetIn {
                        home: other_home,
                        home_id: "a home here".to_owned(),
                        home_name: "Here".to_owned(),
                        role: PhoneRole::Admin,
                        guest_until: None,
                        lookup: crate::lookup::LookupSecret::from_bytes([1; 32]),
                        relays: Vec::new(),
                    },
                    _ => DoorAnswer::Waiting {
                        value: Bytes(committed.unwrap_or([0; 16])),
                    },
                };
                write_frame(&mut send, &reply(answer)).await;
                let _ = send.finish();
                let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
            }
            _ => conn.close(close::BAD_REQUEST.into(), b""),
        }
    }
}

/// A phone that sent its value and lost the door's answer on the way asks
/// for its status, and gets the same value again: the number it shows is
/// the one the home expects. The door never draws a second value for it.
#[tokio::test]
async fn a_lost_answer_is_given_again() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays).await;
    let made = home.invite(PhoneRole::Member).await;
    let invitation = Invitation::read(&made.link).unwrap();
    let key = SecretKey::generate();
    let offer = invitation::look(&invitation, &key, &phone(&relays))
        .await
        .unwrap();
    let payload = crate::payload::InvitationPayload::from_link(&made.link).unwrap();

    // The claim by hand: the commitment, this phone's value, then gone
    // before the door's value arrives.
    let phone_value = [0x5a; 16];
    let endpoint = relay_only(key.clone(), &relays).await;
    let addr = EndpointAddr::from_parts(
        invitation.door(),
        relays
            .urls::<Vec<RelayUrl>>()
            .into_iter()
            .map(TransportAddr::Relay),
    );
    let conn = endpoint.connect(addr, ALPN_INVITE).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_frame(&mut send, &Request::Claim(payload.secret.clone()).encode())
        .await
        .unwrap();
    let body = read_frame(&mut recv, frame::MAX_ANSWER).await.unwrap();
    let DoorAnswer::Committed { commit } = serde_json::from_slice(&body).unwrap() else {
        panic!("a commitment");
    };
    write_frame(&mut send, &Request::Nonce(phone_value).encode())
        .await
        .unwrap();
    // Saved by the door before it reveals: wait for that, then hang up
    // without reading.
    eventually("the door saved the claim", async || {
        matches!(
            home.host.invitations()[0].state,
            InvitationState::Answered { .. }
        )
    })
    .await;
    conn.close(0u32.into(), b"");
    endpoint.close().await;

    // What the phone kept, as `homes.json` holds it.
    let claim: Claim = serde_json::from_value(serde_json::json!({
        "door": invitation.door(),
        "relays": RelayList::new(relays.urls::<Vec<RelayUrl>>()).unwrap().to_strings(),
        "home_tag": serde_json::to_value(Bytes(invite::home_tag(&home.home_id(), &invitation.door()))).unwrap(),
        "home_name": offer.home_name,
        "role": "member",
        "commit": serde_json::to_value(commit).unwrap(),
        "nonce": serde_json::to_value(Bytes(phone_value)).unwrap(),
        "claimed_at": Timestamp::now(),
    }))
    .unwrap();
    let Ok(Status::Waiting(number)) = invitation::status(&claim, &key, &phone(&relays)).await
    else {
        panic!("waiting, with the door's value");
    };
    assert!(matches!(
        home.host.let_in(&made.id, &number.to_string()),
        Ok(LetInOutcome::LetIn(_))
    ));
    home.stop().await;
}

/// A relay that stamps another key on the packets than the one their
/// handshake proves: the door gives the stamp at most a place in its gate
/// (here the pool kept for the phone that answered), and judges the
/// connection by the key TLS proved, which gets nothing. Built as a relay
/// double: a client of the relay for tests signed in with the claimant's
/// key, carrying packets from an endpoint with a key of its own.
#[tokio::test]
async fn a_relay_that_stamps_another_key_gets_nothing_for_it() {
    use futures_util::{SinkExt, StreamExt};
    use iroh_relay::client::ClientBuilder;
    use iroh_relay::protos::relay::{ClientToRelayMsg, Datagrams, RelayToClientMsg};

    let (relays, relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays).await;
    let made = home.invite(PhoneRole::Member).await;
    let (claimant, claimed) = answer(&made.link, &relays).await;
    let (claim, _) = claimed.unwrap();
    let door = Invitation::read(&made.link).unwrap().door();

    // The relay double: on the relay as the claimant, on loopback for the
    // endpoint whose packets it carries.
    let tls = iroh_relay::tls::CaTlsConfig::insecure_skip_verify()
        .client_config(iroh_relay::tls::default_provider())
        .unwrap();
    let stamped = ClientBuilder::new(
        relay.clone(),
        claimant.clone(),
        iroh::dns::DnsResolver::new(),
    )
    .tls_client_config(tls)
    .connect()
    .await
    .unwrap();
    let (mut from_relay, mut to_relay) = stamped.split();
    let udp = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let other = Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::generate())
        .relay_mode(RelayMode::Disabled)
        .clear_address_lookup()
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap();
    let other_addr = other.bound_sockets()[0];
    let up = tokio::spawn({
        let udp = udp.clone();
        async move {
            let mut buf = vec![0u8; 65536];
            while let Ok((len, _)) = udp.recv_from(&mut buf).await {
                let msg = ClientToRelayMsg::Datagrams {
                    dst_endpoint_id: door,
                    datagrams: Datagrams::from(&buf[..len]),
                };
                if to_relay.send(msg).await.is_err() {
                    return;
                }
            }
        }
    });
    let down = tokio::spawn({
        let udp = udp.clone();
        async move {
            while let Some(Ok(msg)) = from_relay.next().await {
                let RelayToClientMsg::Datagrams {
                    remote_endpoint_id,
                    datagrams,
                } = msg
                else {
                    continue;
                };
                if remote_endpoint_id != door {
                    continue;
                }
                let size = datagrams
                    .segment_size
                    .map_or(datagrams.contents.len(), |size| usize::from(size.get()));
                for chunk in datagrams.contents.chunks(size.max(1)) {
                    let _ = udp.send_to(chunk, other_addr).await;
                }
            }
        }
    });
    let at_the_double =
        EndpointAddr::from_parts(door, [TransportAddr::Ip(udp.local_addr().unwrap())]);

    // The handshake completes: the stamp bought it a place.
    let conn = tokio::time::timeout(
        Duration::from_secs(10),
        other.connect(at_the_double, ALPN_INVITE),
    )
    .await
    .expect("an answer through the double")
    .expect("a handshake");
    // Asking as if it were the phone that answered: closed, no answer.
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_frame(&mut send, &Request::Status.encode())
        .await
        .unwrap();
    assert!(read_frame(&mut recv, frame::MAX_ANSWER).await.is_none());
    assert_eq!(
        close_code(&conn.closed().await),
        Some(u64::from(close::BAD_REQUEST))
    );
    up.abort();
    down.abort();
    other.close().await;

    // The phone that answered is still waiting, and still hears its status.
    assert!(matches!(
        invitation::status(&claim, &claimant, &phone(&relays)).await,
        Ok(Status::Waiting(_))
    ));
    home.stop().await;
}

/// A link whose door is the key of a home this phone already has never
/// touches that home's key: not when it is opened, not when it is
/// forgotten. And a link is answered once from a phone: opened again, or
/// after it was forgotten, it is refused before anything is kept.
#[test]
fn a_link_never_takes_a_homes_key_and_is_answered_once() {
    let dir = temp_dir("phone");
    let homes = Homes::open(&dir, FileKeyStore::new(dir.join("keys"))).unwrap();
    let home_key = SecretKey::generate();
    let hub = SecretKey::generate().public();
    homes
        .add(crate::client::Joined {
            home: crate::client::Home {
                hub,
                home_id: "a home here".to_owned(),
                home_name: "Here".to_owned(),
                role: PhoneRole::Member,
                expires_at: None,
                addrs: vec!["192.168.1.20:4000".parse().unwrap()],
                lookup: None,
                relays: None,
            },
            key: home_key.clone(),
        })
        .unwrap();
    let kept = || homes.key(&hub).map(|key| key.to_bytes());

    // A link naming that home's key as its door.
    assert!(matches!(
        homes.keep_invitation_key(&hub, &SecretKey::generate()),
        Err(HomesError::AlreadyHere)
    ));
    homes.forget_invitation(&hub).unwrap();
    assert_eq!(kept().unwrap(), home_key.to_bytes(), "the home's key stays");

    // An invitation of its own: once.
    let door = SecretKey::generate().public();
    homes
        .keep_invitation_key(&door, &SecretKey::generate())
        .unwrap();
    assert!(matches!(
        homes.keep_invitation_key(&door, &SecretKey::generate()),
        Err(HomesError::AlreadyOpened)
    ));
    homes.forget_invitation(&door).unwrap();
    assert!(matches!(
        homes.invitation_key(&door),
        Err(HomesError::KeyMissing)
    ));
    assert!(matches!(
        homes.keep_invitation_key(&door, &SecretKey::generate()),
        Err(HomesError::AlreadyOpened)
    ));
    assert_eq!(kept().unwrap(), home_key.to_bytes());

    // Opened before: a home's key, a kept key, a waiting claim, a spent door.
    assert!(homes.opened_before(&hub));
    assert!(homes.opened_before(&door));
    let fresh = SecretKey::generate().public();
    assert!(!homes.opened_before(&fresh));

    // A key kept at "Join" whose door was never reached: let go, and the
    // same link can be answered later. Never a home's key.
    homes
        .keep_invitation_key(&fresh, &SecretKey::generate())
        .unwrap();
    assert!(homes.opened_before(&fresh));
    homes.drop_unanswered(&fresh).unwrap();
    assert!(!homes.opened_before(&fresh));
    assert!(matches!(
        homes.invitation_key(&fresh),
        Err(HomesError::KeyMissing)
    ));
    homes.drop_unanswered(&hub).unwrap();
    assert_eq!(kept().unwrap(), home_key.to_bytes(), "the home's key stays");

    // A run that stopped after "Join" kept a key and no answer: let go at
    // the next start, the home's key never.
    let stopped = SecretKey::generate().public();
    homes
        .keep_invitation_key(&stopped, &SecretKey::generate())
        .unwrap();
    assert_eq!(homes.drop_all_unanswered().unwrap(), 1);
    assert!(!homes.opened_before(&stopped));
    assert_eq!(homes.drop_all_unanswered().unwrap(), 0);
    assert_eq!(kept().unwrap(), home_key.to_bytes(), "the home's key stays");

    // A door's "let in" names another invitation's door as its home: the
    // name is that invitation's, so it is refused and its key stays.
    let (a, b) = (
        SecretKey::generate().public(),
        SecretKey::generate().public(),
    );
    let b_key = SecretKey::generate();
    homes
        .keep_invitation_key(&a, &SecretKey::generate())
        .unwrap();
    homes.keep_invitation_key(&b, &b_key).unwrap();
    let let_in = |name: iroh::EndpointId, home_id: &str| crate::client::Joined {
        home: crate::client::Home {
            hub: name,
            home_id: home_id.to_owned(),
            home_name: "Elsewhere".to_owned(),
            role: PhoneRole::Member,
            expires_at: None,
            addrs: Vec::new(),
            lookup: None,
            relays: None,
        },
        key: SecretKey::generate(),
    };
    assert!(matches!(
        homes.add_invited(let_in(b, "a home elsewhere"), &a),
        Err(HomesError::AlreadyHere)
    ));
    assert_eq!(
        homes.invitation_key(&b).unwrap().to_bytes(),
        b_key.to_bytes()
    );
    assert!(homes.get(&b).is_none());
    // Nor the name of a home here, nor a key the file does not account for.
    assert!(matches!(
        homes.add_invited(let_in(hub, "another id"), &a),
        Err(HomesError::AlreadyHere)
    ));
    assert_eq!(kept().unwrap(), home_key.to_bytes());
    let stray = SecretKey::generate().public();
    crate::client::KeyStore::save(
        &FileKeyStore::new(dir.join("keys")),
        &stray,
        &SecretKey::generate(),
    )
    .unwrap();
    assert!(matches!(
        homes.add_invited(let_in(stray, "a third id"), &a),
        Err(HomesError::AlreadyHere)
    ));
    // Its own fresh name: kept.
    let fresh = SecretKey::generate().public();
    homes.add_invited(let_in(fresh, "a fourth id"), &a).unwrap();
    assert!(homes.get(&fresh).is_some());
    assert!(homes.opened_before(&a));
    let _ = std::fs::remove_dir_all(&dir);
}

/// What may change while an invitation's door is opening is checked again
/// before it is kept: the home switched off for away meanwhile leaves no
/// invitation open; a removed phone invites nobody.
#[tokio::test]
async fn nothing_is_kept_for_a_home_switched_off_meanwhile() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays).await;
    let ask = || Invite {
        name: "Sam".to_owned(),
        role: PhoneRole::Member,
        guest_until: None,
        by: Inviter::Panel,
    };
    let (made, _) = tokio::join!(home.host.invite(ask()), async {
        tokio::task::yield_now().await;
        home.host.set_away(None).await.unwrap();
    });
    assert_eq!(made.unwrap_err(), InviteError::Unavailable);
    assert!(home.host.invitations().is_empty());
    home.stop().await;

    let home = Home::start(&relays).await;
    home.add_at_home(PhoneRole::Admin).await;
    let id = PhoneLink::phones(&home.host).await[0].id.clone();
    PhoneLink::remove_phone(&home.host, &id).await.unwrap();
    let by_removed = Invite {
        by: Inviter::Phone { id },
        ..ask()
    };
    assert_eq!(
        home.host.invite(by_removed).await.unwrap_err(),
        InviteError::Unavailable
    );
    home.stop().await;
}

/// A restart with the clock set back gives no invitation its time again:
/// the latest time seen is saved while invitations are open.
#[tokio::test]
async fn a_restart_with_the_clock_back_gives_no_time_again() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let dir = temp_dir("clock");
    let start = |clock: Arc<TestClock>| {
        let relays = relays.clone();
        let dir = dir.clone();
        async move {
            let mut options = options(&relays, dir.clone());
            options.clock = clock;
            Home {
                host: LinkHost::start(options).await.unwrap(),
                dir,
            }
        }
    };
    let clock = TestClock::new();
    let made_at = clock.now();
    let home = start(clock.clone()).await;
    let made = home.invite(PhoneRole::Member).await;
    // 23 hours pass; the tick saves the latest time seen.
    clock.advance(Duration::from_secs(23 * 3600));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    home.host.shutdown().await;
    drop(home);

    // Back up with the clock where it was when the invitation was made.
    let clock = TestClock::new();
    clock.set_wall(made_at);
    let home = start(clock.clone()).await;
    assert_eq!(home.host.invitations().len(), 1);
    // An hour and a minute later on the monotonic clock: over.
    clock.advance_monotonic(Duration::from_secs(3600 + 60));
    eventually("the invitation ends on time", async || {
        home.host.door_endpoint(&made.id).await.is_none()
    })
    .await;
    assert!(home.host.invitations().is_empty());
    home.stop().await;
}

/// A crash between the two saves of letting a phone in (the list of
/// phones first): after the restart the invitation counts as let in, and
/// the phone collects what it needs.
#[tokio::test]
async fn a_crash_while_letting_in_leaves_the_phone_let_in() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let dir = temp_dir("crash");
    let start = || {
        let relays = relays.clone();
        let dir = dir.clone();
        async move {
            Home {
                host: LinkHost::start(options(&relays, dir.clone()))
                    .await
                    .unwrap(),
                dir,
            }
        }
    };
    let home = start().await;
    let made = home.invite(PhoneRole::Member).await;
    let (key, claimed) = answer(&made.link, &relays).await;
    let (claim, number) = claimed.unwrap();
    let file = dir.join(crate::store::INVITATIONS_FILE);
    let before = std::fs::read(&file).unwrap();
    assert!(matches!(
        home.host.let_in(&made.id, &number.unwrap().to_string()),
        Ok(LetInOutcome::LetIn(_))
    ));
    home.host.shutdown().await;
    drop(home);
    // As if the second save had never happened.
    std::fs::write(&file, before).unwrap();

    let home = start().await;
    assert!(matches!(
        home.host.invitations()[0].state,
        InvitationState::LetIn { .. }
    ));
    assert!(matches!(
        invitation::status(&claim, &key, &phone(&relays)).await,
        Ok(Status::LetIn(_))
    ));
    home.stop().await;
}

/// A cancel that cannot be saved still closes the door at once, says it
/// was not saved, and is saved by the next tick once it can be.
#[cfg(unix)]
#[tokio::test]
async fn a_cancel_that_cannot_be_saved_still_closes_the_door() {
    use std::os::unix::fs::PermissionsExt;

    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays).await;
    let made = home.invite(PhoneRole::Member).await;
    std::fs::set_permissions(&home.dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let cancelled = home.host.cancel_invitation(&made.id);
    std::fs::set_permissions(&home.dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(cancelled, Err(InviteError::Storage));
    assert!(home.host.invitations().is_empty());
    eventually("the door closes", async || {
        home.host.door_endpoint(&made.id).await.is_none()
    })
    .await;
    eventually("the file follows", async || {
        !std::fs::read_to_string(home.dir.join(crate::store::INVITATIONS_FILE))
            .unwrap()
            .contains(&made.id)
    })
    .await;
    home.stop().await;
}

/// The Hub's view (`PhoneLink`, `LinkEvent::Invitation`) of the whole
/// story on the real link: made (with who made it), answered, a second
/// phone, let in; the phone listed as invited from the panel; and what
/// happened while nobody listened (at start) goes to the first receiver.
#[tokio::test]
async fn the_hub_sees_an_invitation_through_the_link() {
    use vesta_core::{InviteRequest, LinkEvent, PairingAlertKind};

    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let dir = temp_dir("seam");
    std::fs::write(dir.join(crate::store::INVITATIONS_FILE), b"{ damaged").unwrap();
    let host = LinkHost::start(options(&relays, dir.clone()))
        .await
        .unwrap();
    let home = Home { host, dir };
    // Raised at start, before anyone listened: kept for the Hub.
    let mut events = PhoneLink::subscribe(&home.host);
    type Told = Vec<(PairingAlertKind, Option<Inviter>, Option<String>)>;
    fn take(events: &mut tokio::sync::broadcast::Receiver<LinkEvent>) -> Told {
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let LinkEvent::Invitation(notice) = event {
                told.push((notice.kind, notice.by, notice.phone.map(|p| p.id)));
            }
        }
        told
    }
    assert_eq!(
        take(&mut events),
        [(PairingAlertKind::InvitationsLost, None, None)]
    );

    let made = PhoneLink::invite(
        &home.host,
        InviteRequest {
            name: "Sam".to_owned(),
            role: PhoneRole::Member,
            guest_until: None,
            by: Inviter::Panel,
        },
    )
    .await
    .unwrap();
    assert!(made.link.starts_with("https://pair.usevesta.com/p#"));
    assert_eq!(made.invitation.by, Inviter::Panel);
    let listed = PhoneLink::invitations(&home.host).await.invitations;
    assert_eq!(listed, std::slice::from_ref(&made.invitation));

    let (_, claimed) = answer(&made.link, &relays).await;
    let (_, number) = claimed.unwrap();
    let (_, second) = answer(&made.link, &relays).await;
    assert_eq!(second.unwrap_err(), InvitationError::Used);
    let wrong =
        PhoneLink::let_in(&home.host, &made.invitation.id, "000 000", &Inviter::Panel).await;
    let number = number.unwrap().to_string();
    if number != "000 000" {
        assert_eq!(
            wrong.unwrap(),
            vesta_core::LetInResult::WrongNumber { tries_left: 2 }
        );
    }
    let vesta_core::LetInResult::LetIn { phone } =
        PhoneLink::let_in(&home.host, &made.invitation.id, &number, &Inviter::Panel)
            .await
            .unwrap()
    else {
        panic!("let in");
    };
    assert_eq!(phone.invited_by, Some(Inviter::Panel));
    let phones = PhoneLink::phones(&home.host).await;
    assert_eq!(phones[0].invited_by, Some(Inviter::Panel));
    assert_eq!(
        PhoneLink::let_in(&home.host, "no such", &number, &Inviter::Panel)
            .await
            .unwrap_err(),
        vesta_core::LinkError::UnknownInvitation
    );

    tokio::time::sleep(Duration::from_millis(100)).await;
    let kinds = take(&mut events);
    let seen: Vec<PairingAlertKind> = kinds.iter().map(|(kind, ..)| *kind).collect();
    assert_eq!(
        seen,
        [
            PairingAlertKind::InvitationMade,
            PairingAlertKind::InvitationAnswered,
            PairingAlertKind::InvitationTriedAgain,
            PairingAlertKind::InvitationLetIn,
        ]
    );
    assert_eq!(kinds[0].1, Some(Inviter::Panel), "who made it");
    assert_eq!(kinds[3].2.as_deref(), Some(phone.id.as_str()));
    home.stop().await;
}
