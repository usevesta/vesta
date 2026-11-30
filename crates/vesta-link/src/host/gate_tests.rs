//! The gate before the handshake, against real relayed packets: iroh's
//! relay for tests (`iroh::test_utils::run_relay_server`, on loopback with
//! a self-signed certificate, never n0's), a home whose endpoint uses it,
//! and phones and strangers that reach the home through it.
//!
//! A real home has no relay yet (`RelayMode::Disabled`); these tests give
//! the home one through `LinkOptions::relays`, which exists in tests only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::time::Duration;

use iroh::endpoint::{Connection, ConnectionError, ZeroRttStatus, presets};
use iroh::tls::CaTlsConfig;
use iroh::{Endpoint, EndpointAddr, RelayMap, RelayMode, RelayUrl, SecretKey, TransportAddr};
use jiff::{SignedDuration, Timestamp};
use vesta_core::pairing::{LinkEvent, PairingGrant, PhoneLink, PhoneRole};

use super::{GuestReach, LinkHost, LinkOptions};
use crate::payload::{PairingPayload, PairingSecret};
use crate::wire::{ALPN_API, ALPN_PAIR, MAX_RESPONSE_BYTES, PairRequest, PairResponse, close};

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
        let dir = temp_dir();
        let mut options = LinkOptions::new(&dir, "Test home");
        options.bind = Some("127.0.0.1:0".parse().unwrap());
        options.pair_timeout = Duration::from_secs(2);
        options.guests = guests;
        options.relays = Some(relays.clone());
        let host = LinkHost::start(options).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), host.endpoint.online())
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
/// is refused by the hook ("not on the home network") even though its
/// endpoint could add a direct path; and the code on screen is still good
/// for a phone at home afterwards.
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
    assert!(
        matches!(got, Err(Dialled::Refused(code)) if code == u64::from(close::NOT_DIRECT)),
        "{got:?}"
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

    stranger.close().await;
    known.close().await;
    newcomer.close().await;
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

/// A guest connected at home whose connection gains a path off the home
/// network (here a relayed one, which iroh adds next to the direct path
/// when the phone knows the relay) is cut off while guests are for use at
/// home only; a member in the same position is not.
#[tokio::test]
async fn a_guests_connection_that_leaves_the_home_network_is_cut_off() {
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

    // The hook sees only the path of the handshake, on the home network,
    // and lets the guest in: the home says so (`PhonesChanged`, sent once a
    // connection is admitted, never for one the hook refuses). Then the
    // relayed path opens and the guest is cut off.
    let mut events = PhoneLink::subscribe(&home.host);
    let guest_phone = relay_and_ip(guest, &relays).await;
    let conn = tokio::time::timeout(NO_ANSWER, guest_phone.connect(both(&home), ALPN_API))
        .await
        .expect("the guest's handshake completes at home")
        .unwrap();
    let reason = tokio::time::timeout(Duration::from_secs(10), conn.closed())
        .await
        .expect("the guest is cut off once a relayed path opens");
    assert_eq!(close_code(&reason), Some(u64::from(close::HOME_ONLY)));
    let admitted = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(LinkEvent::PhonesChanged) = events.recv().await {
                return true;
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        admitted,
        "the hook let the guest in: the cut came afterwards"
    );

    let member_phone = relay_and_ip(member, &relays).await;
    let conn = dial(&member_phone, both(&home), ALPN_API).await.open();
    let relayed = tokio::time::timeout(Duration::from_secs(10), async {
        let mut paths = conn.paths_stream();
        paths.wait_any(|path| path.is_relay()).await.is_some()
    })
    .await
    .unwrap_or(false);
    assert!(relayed, "the member's connection gained a relayed path too");
    assert!(conn.close_reason().is_none(), "and stays connected");

    guest_phone.close().await;
    member_phone.close().await;
    home.stop().await;
}

/// A pairing request sent as early data (0-RTT) from outside, by one of the
/// home's own phones (whose key the gate lets through) holding a session
/// ticket: the hook refuses the connection ("not on the home network")
/// before anything sent with it is read, nobody joins, and the code on
/// screen still works at home.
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
    let Ok(early) = connecting.into_0rtt() else {
        panic!("the phone holds a ticket, so early data is possible");
    };
    let (mut send, mut recv) = early.open_bi().await.unwrap();
    let request = PairRequest {
        secret: secret.clone(),
        suggested_name: "Phone".to_owned(),
    }
    .encode();
    send.write_all(&request).await.unwrap();
    send.finish().unwrap();
    match tokio::time::timeout(NO_ANSWER, early.handshake_completed()).await {
        // The handshake completed (iroh's TLS takes early data): the hook
        // then refuses before a byte is read.
        Ok(Ok(ZeroRttStatus::Accepted(conn) | ZeroRttStatus::Rejected(conn))) => {
            assert!(recv.read_to_end(MAX_RESPONSE_BYTES).await.is_err());
            let reason = tokio::time::timeout(NO_ANSWER, conn.closed())
                .await
                .expect("the home hangs up");
            assert_eq!(close_code(&reason), Some(u64::from(close::NOT_DIRECT)));
        }
        // Or the refusal arrived before the phone saw its handshake done.
        Ok(Err(err)) => assert!(format!("{err:?}").contains("ApplicationClosed"), "{err:?}"),
        Err(_) => panic!("the home's own phone gets a handshake through the relay"),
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
