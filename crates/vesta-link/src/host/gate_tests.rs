//! The gate before the handshake, against real relayed packets: iroh's
//! relay for tests (`iroh::test_utils::run_relay_server`, on loopback with
//! a self-signed certificate, never n0's), a home whose endpoint uses it,
//! and phones and strangers that reach the home through it.
//!
//! The home's relay is on its second endpoint, the one for away from home
//! (`LinkOptions::away`); these tests point it at the relay for tests
//! through `LinkOptions::relays`, which exists in tests only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{Connection, ConnectionError, presets};
use iroh::tls::CaTlsConfig;
use iroh::{Endpoint, EndpointAddr, RelayMap, RelayMode, RelayUrl, SecretKey, TransportAddr};
use jiff::{SignedDuration, Timestamp};
use vesta_core::pairing::{AwayState, LinkError, LinkEvent, PairingGrant, PhoneLink, PhoneRole};

use super::{GuestReach, LinkHost, LinkOptions};
use crate::away::RelayList;
use crate::payload::{PairingPayload, PairingSecret};
use crate::wire::{
    ALPN_API, ALPN_PAIR, ALPN_RADIO, LinkInfo, MAX_RESPONSE_BYTES, PairRequest, PairResponse, close,
};

/// How long a sender waits for any answer before calling it none. The
/// home answers its phones through the relay on loopback in milliseconds.
const NO_ANSWER: Duration = Duration::from_secs(3);

fn temp_dir() -> PathBuf {
    let name: String = SecretKey::generate().public().as_bytes()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dir = std::env::temp_dir().join(format!("vesta-link-gate-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A home on loopback whose endpoint also holds a connection to the test
/// relay, as a home that can be used away from home will.
struct Home {
    host: LinkHost,
    dir: PathBuf,
}

impl Home {
    async fn start(relays: &RelayMap, guests: GuestReach) -> Self {
        let mut options = options(relays);
        options.guests = guests;
        let dir = options.data_dir.clone();
        let host = LinkHost::start(options).await.unwrap();
        let away = host.away_endpoint().await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), away.online())
            .await
            .expect("the home reaches the test relay");
        Self { host, dir }
    }

    /// The home's key and the relay: all a phone away knows.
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

    /// Opens a window for `role` and returns its current secret.
    async fn open(&self, role: PhoneRole) -> PairingSecret {
        let guest_until =
            (role == PhoneRole::Guest).then(|| Timestamp::now() + SignedDuration::from_hours(24));
        let link = self
            .host
            .open_window(PairingGrant { role, guest_until })
            .await
            .unwrap()
            .link;
        PairingPayload::from_link(&link).unwrap().secret
    }

    /// A phone added at home for `role`, as the phone's app does it: from
    /// an endpoint with no relay, on the home network. Returns its key.
    async fn add(&self, role: PhoneRole) -> SecretKey {
        let secret = self.open(role).await;
        let key = SecretKey::generate();
        let phone = at_home_endpoint(key.clone()).await;
        let answer = pair(&phone, self.at_home(), &secret).await;
        assert!(
            matches!(answer, Ok(PairResponse::Paired { .. })),
            "{answer:?}"
        );
        phone.close().await;
        PhoneLink::close_window(&self.host).await;
        key
    }

    async fn only_phone_id(&self) -> String {
        let phones = PhoneLink::phones(&self.host).await;
        assert_eq!(phones.len(), 1);
        phones[0].id.clone()
    }

    async fn stop(self) {
        self.host.shutdown().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A home's options on loopback, reachable away from home through the
/// relay for tests.
fn options(relays: &RelayMap) -> LinkOptions {
    let dir = temp_dir();
    let mut options = LinkOptions::new(&dir, "Test home");
    options.bind = Some("127.0.0.1:0".parse().unwrap());
    options.pair_timeout = Duration::from_secs(2);
    options.away = Some(RelayList::new(relays.urls::<Vec<RelayUrl>>()).unwrap());
    options.relays = Some(relays.clone());
    options
}

/// An endpoint that reaches the home through the relay only: no IP
/// transport at all, so nothing it reaches is reached directly.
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

/// An endpoint with the relay and IP on loopback: iroh may add a direct
/// path to a connection that started through the relay, or a relayed one
/// to a connection that started on IP.
async fn relay_and_ip(key: SecretKey, relays: &RelayMap) -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .relay_mode(RelayMode::Custom(relays.clone()))
        .ca_tls_config(CaTlsConfig::insecure_skip_verify())
        .clear_address_lookup()
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap()
}

/// The phone's own kind of endpoint today: no relay, IP on loopback.
async fn at_home_endpoint(key: SecretKey) -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .relay_mode(RelayMode::Disabled)
        .clear_address_lookup()
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap()
}

/// What a sender got from the home.
#[derive(Debug)]
enum Dialled {
    /// Not a single answer: no handshake, no refusal.
    NoAnswer,
    /// The handshake failed for another reason (shown when a test fails).
    Failed(#[allow(dead_code)] String),
    /// The handshake completed, then the home hung up with this code.
    Refused(u64),
    /// Connected, and still connected a moment later.
    Open(Connection),
}

impl Dialled {
    fn open(self) -> Connection {
        match self {
            Self::Open(conn) => conn,
            other => panic!("expected an open connection, got {other:?}"),
        }
    }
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
    // The home decides right after the handshake; a refusal arrives as a
    // close.
    match tokio::time::timeout(Duration::from_millis(500), conn.closed()).await {
        Ok(reason) => match close_code(&reason) {
            Some(code) => Dialled::Refused(code),
            None => Dialled::Failed(format!("{reason:?}")),
        },
        Err(_) => Dialled::Open(conn),
    }
}

/// One pairing exchange, as the phone's app makes it. `Err` carries what
/// the sender got instead of an answer.
async fn pair(
    endpoint: &Endpoint,
    addr: EndpointAddr,
    secret: &PairingSecret,
) -> Result<PairResponse, Dialled> {
    let conn = match dial(endpoint, addr, ALPN_PAIR).await {
        Dialled::Open(conn) => conn,
        other => return Err(other),
    };
    let request = PairRequest {
        secret: secret.clone(),
        suggested_name: "Phone".to_owned(),
    }
    .encode();
    let exchange = async {
        let (mut send, mut recv) = conn.open_bi().await.ok()?;
        send.write_all(&request).await.ok()?;
        send.finish().ok()?;
        recv.read_to_end(MAX_RESPONSE_BYTES).await.ok()
    };
    let answer = tokio::time::timeout(Duration::from_secs(5), exchange)
        .await
        .ok()
        .flatten();
    let Some(bytes) = answer else {
        let reason = conn.closed().await;
        return Err(match close_code(&reason) {
            Some(code) => Dialled::Refused(code),
            None => Dialled::Failed(format!("{reason:?}")),
        });
    };
    conn.close(0u32.into(), b"");
    Ok(serde_json::from_slice(&bytes).unwrap())
}

/// A phone of the home reaches it through the relay alone, and its
/// requests reach the Hub's side as they do at home.
#[tokio::test]
async fn a_phone_reaches_its_home_through_the_relay_alone() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::AtHome).await;
    let mut streams = home.host.api_streams().unwrap();
    let key = home.add(PhoneRole::Member).await;

    let phone = relay_only(key, &relays).await;
    let conn = dial(&phone, home.through(&relay), ALPN_API).await.open();
    assert!(
        conn.paths().iter().all(|path| path.is_relay()),
        "everything went through the relay"
    );
    let (mut send, _recv) = conn.open_bi().await.unwrap();
    send.write_all(b"GET /api/v1/health HTTP/1.1\r\n\r\n")
        .await
        .unwrap();
    let stream = tokio::time::timeout(Duration::from_secs(5), streams.recv())
        .await
        .expect("the stream reaches the Hub's side")
        .unwrap();
    assert_eq!(stream.phone_id(), home.only_phone_id().await);
    assert!(PhoneLink::phones(&home.host).await[0].connected);

    phone.close().await;
    home.stop().await;
}

/// The measurement log of the owner's real test reads a real connection
/// through the relay (the path in use is the relay, with a round trip), and
/// its follower ends with the connection.
#[tokio::test]
async fn the_measurement_log_reads_a_connection_and_ends_with_it() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::Anywhere).await;
    let key = home.add(PhoneRole::Member).await;

    let phone = relay_only(key, &relays).await;
    let conn = dial(&phone, home.through(&relay), ALPN_API).await.open();
    let (path, rtt, paths) = crate::measure::selected(&conn, &[]);
    assert_eq!(path, Some(crate::measure::PathKind::Relay));
    assert!(rtt.is_some());
    assert!(paths >= 1);
    crate::measure::log_report("phone", "plan-b", &phone);
    let follow = tokio::spawn(crate::measure::follow(
        "phone",
        "plan-b",
        Some(phone.clone()),
        std::sync::Arc::new(Vec::new),
        conn.clone(),
    ));
    conn.close(0u32.into(), b"");
    tokio::time::timeout(Duration::from_secs(5), follow)
        .await
        .expect("the log ends with the connection")
        .unwrap();

    phone.close().await;
    home.stop().await;
}

/// A phone through the home's endpoint for away opens streams marked as
/// from away, and its admins hear of its first use from away once, not on
/// its next connection; at home its streams are not marked.
#[tokio::test]
async fn streams_from_away_say_so_and_the_first_use_is_told_once() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::Anywhere).await;
    let mut streams = home.host.api_streams().unwrap();
    let mut events = PhoneLink::subscribe(&home.host);
    let key = home.add(PhoneRole::Member).await;
    let id = home.only_phone_id().await;

    let mut used_away = 0;
    for _ in 0..2 {
        let phone = relay_only(key.clone(), &relays).await;
        let conn = dial(&phone, home.through(&relay), ALPN_API).await.open();
        let (mut send, _recv) = conn.open_bi().await.unwrap();
        send.write_all(b"GET /api/v1/health HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let stream = tokio::time::timeout(Duration::from_secs(5), streams.recv())
            .await
            .expect("the stream reaches the Hub's side")
            .unwrap();
        assert!(stream.is_from_away());
        phone.close().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        while let Ok(event) = events.try_recv() {
            if let LinkEvent::UsedAway(phone) = event {
                assert_eq!(phone.id, id);
                used_away += 1;
            }
        }
    }
    assert_eq!(used_away, 1, "told once");

    let phone = at_home_endpoint(key).await;
    let conn = dial(&phone, home.at_home(), ALPN_API).await.open();
    let (mut send, _recv) = conn.open_bi().await.unwrap();
    send.write_all(b"GET /api/v1/health HTTP/1.1\r\n\r\n")
        .await
        .unwrap();
    let stream = tokio::time::timeout(Duration::from_secs(5), streams.recv())
        .await
        .expect("the stream reaches the Hub's side")
        .unwrap();
    assert!(!stream.is_from_away());
    phone.close().await;
    home.stop().await;
}

/// A home whose household switched use away from home off starts without
/// its second endpoint (the relay never hears from it), says so, and comes
/// on when switched on; a home with no relay has nothing to switch.
#[tokio::test]
async fn a_home_switched_off_starts_off_and_switches_on() {
    let seen = Arc::new(Seen::default());
    let (relays, _relay, _relay_guard) =
        iroh::test_utils::run_relay_server_with_access(true, seen.clone())
            .await
            .unwrap();
    let mut options = options(&relays);
    options.away_switched_off = true;
    let dir = options.data_dir.clone();
    let host = LinkHost::start(options).await.unwrap();
    assert_eq!(
        PhoneLink::away(&host).await,
        AwayState::Switched { on: false }
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(seen.admitted.load(std::sync::atomic::Ordering::SeqCst), 0);

    PhoneLink::switch_away(&host, true).await.unwrap();
    assert_eq!(
        PhoneLink::away(&host).await,
        AwayState::Switched { on: true }
    );
    let away = host.away_endpoint().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), away.online())
        .await
        .expect("the home reaches the test relay");
    host.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);

    let plain = temp_dir();
    let mut options = LinkOptions::new(&plain, "Test home");
    options.bind = Some("127.0.0.1:0".parse().unwrap());
    let host = LinkHost::start(options).await.unwrap();
    assert_eq!(PhoneLink::away(&host).await, AwayState::NotOffered);
    assert_eq!(
        PhoneLink::switch_away(&host, true).await,
        Err(LinkError::AwayNotOffered)
    );
    host.shutdown().await;
    let _ = std::fs::remove_dir_all(plain);
}

/// Senders through a relay that are not the home's phones get nothing
/// back, not even a refusal, and take no room: more of them than the
/// relayed pool holds knock at once, and the home's phone still gets in,
/// through the relay and at home.
#[tokio::test]
async fn strangers_through_the_relay_get_no_answer_and_take_no_room() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::AtHome).await;
    let key = home.add(PhoneRole::Member).await;
    let secret = home.open(PhoneRole::Admin).await;

    let strangers = super::MAX_PENDING_RELAYED + 8;
    let mut knocking = Vec::new();
    for n in 0..strangers {
        let stranger = relay_only(SecretKey::generate(), &relays).await;
        let addr = home.through(&relay);
        let secret = secret.clone();
        knocking.push(tokio::spawn(async move {
            // Half try to join with the code on screen, half to use the
            // home: neither gets as far as a handshake.
            let got = if n % 2 == 0 {
                match pair(&stranger, addr, &secret).await {
                    Ok(answer) => panic!("a stranger was answered: {answer:?}"),
                    Err(got) => got,
                }
            } else {
                dial(&stranger, addr, ALPN_API).await
            };
            stranger.close().await;
            got
        }));
    }

    // Meanwhile the home's own phone, through the relay and at home.
    let phone = relay_only(key.clone(), &relays).await;
    dial(&phone, home.through(&relay), ALPN_API).await.open();
    let at_home = at_home_endpoint(key).await;
    dial(&at_home, home.at_home(), ALPN_API).await.open();

    for knock in knocking {
        let got = knock.await.unwrap();
        assert!(matches!(got, Dialled::NoAnswer), "{got:?}");
    }
    // Nobody joined with the code they could not use.
    assert_eq!(PhoneLink::phones(&home.host).await.len(), 1);

    phone.close().await;
    at_home.close().await;
    home.stop().await;
}

/// A removed phone is cut off at once, then hears nothing through the
/// relay (answering it would hand it the home's addresses); at home the
/// hook still tells it it is not part of the home any more.
#[tokio::test]
async fn a_removed_phone_hears_nothing_through_the_relay() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::AtHome).await;
    let key = home.add(PhoneRole::Member).await;
    let phone = relay_only(key.clone(), &relays).await;
    let conn = dial(&phone, home.through(&relay), ALPN_API).await.open();

    let id = home.only_phone_id().await;
    PhoneLink::remove_phone(&home.host, &id).await.unwrap();
    let reason = tokio::time::timeout(Duration::from_secs(5), conn.closed())
        .await
        .expect("cut off at once");
    assert_eq!(close_code(&reason), Some(u64::from(close::REMOVED)));

    let again = dial(&phone, home.through(&relay), ALPN_API).await;
    assert!(matches!(again, Dialled::NoAnswer), "{again:?}");
    let secret = home.open(PhoneRole::Member).await;
    let join = pair(&phone, home.through(&relay), &secret).await;
    assert!(matches!(join, Err(Dialled::NoAnswer)), "{join:?}");

    let at_home = at_home_endpoint(key).await;
    let refused = dial(&at_home, home.at_home(), ALPN_API).await;
    assert!(
        matches!(refused, Dialled::Refused(code) if code == u64::from(close::NOT_PAIRED)),
        "{refused:?}"
    );

    phone.close().await;
    at_home.close().await;
    home.stop().await;
}

/// Pairing through the relay never works, on any path: a stranger gets no
/// answer; one of the home's own phones, whose key the gate lets through,
/// fails in the TLS handshake already, since the endpoint for away from
/// home has no pairing protocol at all (before that, the hook refused it as
/// "not on the home network"), even though its endpoint could add a direct
/// path; and the code on screen is still good for a phone at home.
#[tokio::test]
async fn pairing_through_the_relay_never_works() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::AtHome).await;
    let member = home.add(PhoneRole::Member).await;
    let secret = home.open(PhoneRole::Admin).await;

    let stranger = relay_only(SecretKey::generate(), &relays).await;
    let got = pair(&stranger, home.through(&relay), &secret).await;
    assert!(matches!(got, Err(Dialled::NoAnswer)), "{got:?}");

    let known = relay_and_ip(member, &relays).await;
    let got = pair(&known, home.through(&relay), &secret).await;
    assert!(matches!(got, Err(Dialled::Failed(_))), "{got:?}");

    let newcomer = at_home_endpoint(SecretKey::generate()).await;
    let got = pair(&newcomer, home.at_home(), &secret).await;
    assert!(
        matches!(
            got,
            Ok(PairResponse::Paired {
                role: PhoneRole::Admin,
                ..
            })
        ),
        "{got:?}"
    );

    stranger.close().await;
    known.close().await;
    newcomer.close().await;
    home.stop().await;
}

/// A radio is lent only at home: an admin's phone through the relay never
/// gets a radio connection (the endpoint for away does not offer the
/// protocol), while the same phone at home does, and a member at home is
/// told it is not an admin.
#[tokio::test]
async fn a_radio_is_never_lent_through_the_relay() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::Anywhere).await;
    let admin = home.add(PhoneRole::Admin).await;
    let member = home.add(PhoneRole::Member).await;

    // The endpoint for away does not offer the protocol at all (the TLS
    // handshake fails on it); the gate's own rule is `may_lend`'s test.
    let away = relay_and_ip(admin.clone(), &relays).await;
    let got = dial(&away, home.through(&relay), ALPN_RADIO).await;
    assert!(matches!(got, Dialled::Failed(_)), "{got:?}");

    let here = at_home_endpoint(admin).await;
    let got = dial(&here, home.at_home(), ALPN_RADIO).await;
    assert!(matches!(got, Dialled::Open(_)), "{got:?}");

    let not_admin = at_home_endpoint(member).await;
    let got = dial(&not_admin, home.at_home(), ALPN_RADIO).await;
    assert!(
        matches!(got, Dialled::Refused(code) if code == u64::from(close::NOT_ADMIN)),
        "{got:?}"
    );

    away.close().await;
    here.close().await;
    not_admin.close().await;
    home.stop().await;
}

/// Guests are kept at home unless the home says otherwise, both ways: with
/// `GuestReach::AtHome` a guest through the relay is ignored like a
/// stranger and a guest at home gets in; with `GuestReach::Anywhere` a
/// guest gets in through the relay like a member.
#[tokio::test]
async fn guests_follow_the_homes_rule_through_the_relay() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();

    let strict = Home::start(&relays, GuestReach::AtHome).await;
    let guest = strict.add(PhoneRole::Guest).await;
    let away = relay_only(guest.clone(), &relays).await;
    let got = dial(&away, strict.through(&relay), ALPN_API).await;
    assert!(matches!(got, Dialled::NoAnswer), "{got:?}");
    let at_home = at_home_endpoint(guest).await;
    dial(&at_home, strict.at_home(), ALPN_API).await.open();
    away.close().await;
    at_home.close().await;
    strict.stop().await;

    let open = Home::start(&relays, GuestReach::Anywhere).await;
    let guest = open.add(PhoneRole::Guest).await;
    let away = relay_only(guest, &relays).await;
    dial(&away, open.through(&relay), ALPN_API).await.open();
    away.close().await;
    open.stop().await;
}

/// A phone connected at home, guest or member, that also knows the relay
/// keeps its connection and never gains a relayed path on it: the endpoint
/// it reached at home has no relay (the relay is the second endpoint's),
/// so nothing about a connection at home depends on one.
#[tokio::test]
async fn a_connection_at_home_never_gains_a_relayed_path() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::AtHome).await;
    let guest = home.add(PhoneRole::Guest).await;
    let member = home.add(PhoneRole::Member).await;

    // At home, and also knowing the relay.
    let both = |home: &Home| {
        let mut addr = home.at_home();
        addr.addrs.insert(TransportAddr::Relay(relay.clone()));
        addr
    };
    for key in [guest, member] {
        let phone = relay_and_ip(key, &relays).await;
        let conn = dial(&phone, both(&home), ALPN_API).await.open();
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(conn.close_reason().is_none(), "still connected");
        assert!(
            conn.paths().iter().all(|path| path.is_ip()),
            "only paths at home"
        );
        phone.close().await;
    }
    home.stop().await;
}

/// A pairing request sent as early data (0-RTT) from outside, by one of the
/// home's own phones (whose key the gate lets through) holding a session
/// ticket from the endpoint for away from home: that endpoint has no
/// pairing protocol, so the phone either cannot send early data for it at
/// all (its ticket is for the other protocol) or sends it into a handshake
/// that fails. Nobody joins either way, and the code on screen still works
/// at home.
#[tokio::test]
async fn early_data_through_the_relay_never_pairs() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::AtHome).await;
    let member = home.add(PhoneRole::Member).await;
    let secret = home.open(PhoneRole::Admin).await;

    // A connection that completes first, so the phone holds a ticket.
    let phone = relay_only(member, &relays).await;
    let first = dial(&phone, home.through(&relay), ALPN_API).await.open();
    tokio::time::sleep(Duration::from_millis(300)).await;
    first.close(0u32.into(), b"");

    let connecting = phone
        .connect_with_opts(home.through(&relay), ALPN_PAIR, Default::default())
        .await
        .unwrap();
    let request = PairRequest {
        secret: secret.clone(),
        suggested_name: "Phone".to_owned(),
    }
    .encode();
    match connecting.into_0rtt() {
        Ok(early) => {
            let (mut send, _recv) = early.open_bi().await.unwrap();
            let _ = send.write_all(&request).await;
            let _ = send.finish();
            let done = tokio::time::timeout(NO_ANSWER, early.handshake_completed()).await;
            assert!(
                !matches!(done, Ok(Ok(_))),
                "no handshake for pairing completes there"
            );
        }
        Err(connecting) => {
            let done = tokio::time::timeout(NO_ANSWER, connecting).await;
            assert!(
                !matches!(done, Ok(Ok(_))),
                "no handshake for pairing completes there"
            );
        }
    }
    assert_eq!(
        PhoneLink::phones(&home.host).await.len(),
        1,
        "nobody joined"
    );

    let newcomer = at_home_endpoint(SecretKey::generate()).await;
    let got = pair(&newcomer, home.at_home(), &secret).await;
    assert!(
        matches!(
            got,
            Ok(PairResponse::Paired {
                role: PhoneRole::Admin,
                ..
            })
        ),
        "{got:?}"
    );

    phone.close().await;
    newcomer.close().await;
    home.stop().await;
}

/// The phone's plan-B endpoint keeps no TLS session tickets
/// (`away-from-home.md`, CI test 15): its second connection to the home can
/// never carry early data (0-RTT), which a recorded flight could replay.
/// The same two connections from an endpoint with iroh's default do get
/// early data, so the test can fail.
#[tokio::test]
async fn plan_b_never_sends_early_data() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::AtHome).await;
    let member = home.add(PhoneRole::Member).await;

    let list = RelayList::new(relays.urls::<Vec<RelayUrl>>()).unwrap();
    let options = crate::client::ClientOptions {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        test_relays: Some(relays.clone()),
    };
    // One endpoint at a time: two with one key on one relay would race for
    // the relay's route to that key.
    for keeps_tickets in [true, false] {
        let endpoint = if keeps_tickets {
            relay_only(member.clone(), &relays).await
        } else {
            crate::client::away_endpoint(member.clone(), &list, &options)
                .await
                .unwrap()
        };
        let first = dial(&endpoint, home.through(&relay), ALPN_API).await.open();
        // The home sends its tickets just after the handshake.
        tokio::time::sleep(Duration::from_millis(500)).await;
        first.close(0u32.into(), b"");
        let connecting = endpoint
            .connect_with_opts(home.through(&relay), ALPN_API, Default::default())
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

/// What iroh's QUIC layer still answers by itself, before any `Incoming`
/// exists and so before the gate (`away-from-home.md`, "What the gate
/// cannot stop yet"): through the relay, a stranger who knows the home's
/// key sends a packet of an unknown QUIC version, and a first packet with a
/// connection ID shorter than 8 bytes, and gets an answer to each. This
/// test pins iroh 1.5's behaviour: the day it fails, the design document
/// and the threat model must be corrected.
#[tokio::test]
async fn what_iroh_still_answers_before_the_gate() {
    use futures_util::{SinkExt, StreamExt};
    use iroh_relay::client::ClientBuilder;
    use iroh_relay::protos::relay::{ClientToRelayMsg, Datagrams, RelayToClientMsg};

    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::AtHome).await;

    let tls = iroh_relay::tls::CaTlsConfig::insecure_skip_verify()
        .client_config(iroh_relay::tls::default_provider())
        .unwrap();
    let stranger = ClientBuilder::new(
        relay.clone(),
        SecretKey::generate(),
        iroh::dns::DnsResolver::new(),
    )
    .tls_client_config(tls)
    .connect()
    .await
    .unwrap();
    let (mut answers, mut out) = stranger.split();

    let send = |packet: Vec<u8>| ClientToRelayMsg::Datagrams {
        dst_endpoint_id: home.host.id(),
        datagrams: Datagrams::from(packet),
    };
    let mut answer = async || loop {
        let msg = tokio::time::timeout(NO_ANSWER, answers.next())
            .await
            .expect("an answer through the relay")
            .unwrap()
            .unwrap();
        if let RelayToClientMsg::Datagrams {
            remote_endpoint_id,
            datagrams,
        } = msg
        {
            assert_eq!(remote_endpoint_id, home.host.id());
            return datagrams.contents.to_vec();
        }
    };

    // A long header with a version nobody speaks: a version negotiation.
    let mut unknown_version = vec![0xc3, 0x1a, 0x2a, 0x3a, 0x4a, 8];
    unknown_version.extend_from_slice(&[0x11; 8]);
    unknown_version.push(8);
    unknown_version.extend_from_slice(&[0x22; 8]);
    unknown_version.resize(1200, 0);
    out.send(send(unknown_version)).await.unwrap();
    let got = answer().await;
    assert_eq!(got[0] & 0x80, 0x80, "a long header");
    assert_eq!(&got[1..5], &[0, 0, 0, 0], "version 0: version negotiation");

    // A QUIC v1 Initial whose connection ID is 4 bytes: a close.
    let mut short_id = vec![0xc0, 0, 0, 0, 1, 4, 0x33, 0x33, 0x33, 0x33, 8];
    short_id.extend_from_slice(&[0x44; 8]);
    short_id.push(0); // no token
    let rest = 1200 - short_id.len() - 2;
    short_id.extend_from_slice(&(0x4000u16 | u16::try_from(rest).unwrap()).to_be_bytes());
    short_id.resize(1200, 0x55);
    out.send(send(short_id)).await.unwrap();
    let got = answer().await;
    assert_eq!(got[0] & 0xf0, 0xc0, "a long-header Initial");
    assert_eq!(&got[1..5], &[0, 0, 0, 1], "QUIC v1: the close");

    home.stop().await;
}

/// A home that cannot be reached away from home (no relay given) never
/// contacts the relay, through joining a phone and using the home; switched
/// on, it connects to the relay; switched off again, every connected phone
/// is told it has no relay any more and the relay stops hearing from the
/// home, while connections at home stay. A removal made just before stays.
#[tokio::test]
async fn a_home_switched_off_never_contacts_the_relay() {
    let seen = Arc::new(Seen::default());
    let (relays, relay_url, _relay) =
        iroh::test_utils::run_relay_server_with_access(true, seen.clone())
            .await
            .unwrap();
    let mut options = options(&relays);
    options.away = None;
    let dir = options.data_dir.clone();
    let host = LinkHost::start(options).await.unwrap();
    let home = Home { host, dir };
    let member = home.add(PhoneRole::Member).await;
    let leaving = home.add(PhoneRole::Member).await;

    let phone = at_home_endpoint(member.clone()).await;
    let conn = dial(&phone, home.at_home(), ALPN_API).await.open();
    assert!(next_info(&conn).await.relays.is_empty());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(seen.count(), 0, "the relay never heard from the home");
    assert!(!home.host.is_away_on().await);

    // Switched on: the connected phone is told where the home can be
    // reached, and the home connects to the relay.
    let list = RelayList::new([relay_url.clone()]).unwrap();
    home.host.set_away(Some(list.clone())).await.unwrap();
    assert_eq!(next_info(&conn).await.relays, list.to_strings());
    let away = home.host.away_endpoint().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), away.online())
        .await
        .unwrap();
    assert!(seen.count() >= 1);

    // A removal, then switched off: the phone at home stays connected and
    // is told there is no relay any more; the removed phone stays out.
    let leaving_id = {
        let phones = PhoneLink::phones(&home.host).await;
        phones[phones.len() - 1].id.clone()
    };
    PhoneLink::remove_phone(&home.host, &leaving_id)
        .await
        .unwrap();
    home.host.set_away(None).await.unwrap();
    assert!(next_info(&conn).await.relays.is_empty());
    assert!(
        conn.close_reason().is_none(),
        "the connection at home stays"
    );
    assert!(!home.host.is_away_on().await);
    tokio::time::timeout(Duration::from_secs(5), async {
        while seen.connected() > 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the relay stops hearing from the home");
    let removed = at_home_endpoint(leaving).await;
    let got = dial(&removed, home.at_home(), ALPN_API).await;
    assert!(
        matches!(got, Dialled::Refused(code) if code == u64::from(close::NOT_PAIRED)),
        "{got:?}"
    );

    phone.close().await;
    removed.close().await;
    home.stop().await;
}

/// The pairing answer carries the home's relays, so a phone that joins at
/// home can reach it from away.
#[tokio::test]
async fn a_phone_that_joins_is_told_the_relays() {
    let (relays, _relay, _relay_guard) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::Anywhere).await;
    let secret = home.open(PhoneRole::Member).await;
    let phone = at_home_endpoint(SecretKey::generate()).await;
    let got = pair(&phone, home.at_home(), &secret).await;
    let Ok(PairResponse::Paired { relays: told, .. }) = got else {
        panic!("{got:?}");
    };
    let expected = RelayList::new(relays.urls::<Vec<RelayUrl>>()).unwrap();
    assert_eq!(told, Some(expected.to_strings()));
    phone.close().await;
    home.stop().await;
}

/// A home with no internet: its relay unreachable (nobody listening on its
/// port), or its relay's name never resolving (a DNS server that never
/// answers). The home starts as fast as one without relays, its code
/// carries the same home-network addresses, and phones join and use it at
/// home.
#[tokio::test]
async fn a_home_without_internet_starts_and_works_at_home() {
    let unreachable = RelayList::parse(["https://127.0.0.1:1"]).unwrap();
    let unresolvable = RelayList::parse(["https://relay.vesta-test.invalid"]).unwrap();
    for (away, dns) in [
        (None, None),
        (Some(unreachable), None),
        (
            Some(unresolvable),
            // Nothing answers on the discard port: names never resolve, and
            // no question leaves this machine.
            Some(iroh::dns::DnsResolver::with_nameserver(
                "127.0.0.1:9".parse().unwrap(),
            )),
        ),
    ] {
        let dir = temp_dir();
        let mut options = LinkOptions::new(&dir, "Test home");
        options.bind = Some("127.0.0.1:0".parse().unwrap());
        options.away = away.clone();
        options.dns = dns;
        let started = std::time::Instant::now();
        let host = LinkHost::start(options).await.unwrap();
        let took = started.elapsed();
        assert!(took < Duration::from_secs(2), "{away:?} took {took:?}");
        assert_eq!(host.is_away_on().await, away.is_some());
        let home = Home { host, dir };
        assert!(
            home.host
                .local_addrs()
                .iter()
                .all(|addr| addr.ip().is_loopback())
        );

        let key = home.add(PhoneRole::Member).await;
        let phone = at_home_endpoint(key).await;
        dial(&phone, home.at_home(), ALPN_API).await.open();
        phone.close().await;
        home.stop().await;
    }
}

/// The next [`LinkInfo`] the home sends on `conn`.
async fn next_info(conn: &Connection) -> LinkInfo {
    let mut stream = tokio::time::timeout(Duration::from_secs(5), conn.accept_uni())
        .await
        .expect("the home says where it can be reached")
        .unwrap();
    serde_json::from_slice(&stream.read_to_end(4096).await.unwrap()).unwrap()
}

/// Counts the relay's clients: everyone it admitted, and who is connected.
#[derive(Debug, Default)]
struct Seen {
    admitted: std::sync::atomic::AtomicUsize,
    gone: std::sync::atomic::AtomicUsize,
}

impl Seen {
    fn count(&self) -> usize {
        self.admitted.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn connected(&self) -> usize {
        self.count() - self.gone.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl iroh_relay::server::AccessControl for Seen {
    async fn on_connect(
        &self,
        _request: &iroh_relay::server::ClientRequest,
    ) -> iroh_relay::server::Access {
        self.admitted
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        iroh_relay::server::Access::Allow
    }

    fn on_disconnect(
        &self,
        _endpoint_id: iroh::EndpointId,
        _connection_id: iroh_relay::server::ConnectionId,
    ) {
        self.gone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A phone connected through the relay when an admin switches the home's
/// away side off is told first (and has acknowledged it) and then hears
/// "switched off" as its connection's close code. The same list again
/// changes nothing for it.
#[tokio::test]
async fn phones_connected_away_hear_a_switch_before_their_connection_ends() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::Anywhere).await;
    let key = home.add(PhoneRole::Member).await;
    let list = RelayList::new([relay.clone()]).unwrap();

    // The same list again: nothing happens to the phone away.
    let phone = relay_only(key.clone(), &relays).await;
    let conn = dial(&phone, home.through(&relay), ALPN_API).await.open();
    assert_eq!(next_info(&conn).await.relays, list.to_strings());
    home.host.set_away(Some(list.clone())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(conn.close_reason().is_none());

    // Switched off.
    home.host.set_away(None).await.unwrap();
    let told = next_info(&conn).await;
    assert!(told.relays.is_empty());
    let reason = tokio::time::timeout(Duration::from_secs(5), conn.closed())
        .await
        .unwrap();
    assert_eq!(close_code(&reason), Some(u64::from(close::AWAY_OFF)));
    assert!(!home.host.is_away_on().await);
    phone.close().await;
    home.stop().await;
}

/// The link shut down: the second endpoint never starts again.
#[tokio::test]
async fn nothing_starts_after_the_link_is_shut_down() {
    let (relays, relay, _relay) = iroh::test_utils::run_relay_server().await.unwrap();
    let home = Home::start(&relays, GuestReach::Anywhere).await;
    home.host.shutdown().await;
    let list = RelayList::new([relay]).unwrap();
    assert!(home.host.set_away(Some(list)).await.is_err());
    assert!(!home.host.is_away_on().await);
}
