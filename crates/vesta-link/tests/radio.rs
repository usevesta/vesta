//! A phone lends its Bluetooth to a flow of its home (`vesta/radio/1`), on
//! loopback: a real home and a real phone, a pretend Bluetooth on the
//! phone, and the Hub played by the test. Then a home that asks for more
//! than the phone ever lends.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use iroh::endpoint::{QuicTransportConfig, VarInt, presets};
use iroh::{Endpoint, RelayMode, SecretKey};
use support::{TestClock, temp_dir};
use tokio::sync::mpsc;
use vesta_core::account::{GattUuid, NearbyRadio, RadioError, RadioFilter};
use vesta_core::pairing::{LentRadio, PairingGrant, PhoneLink, PhoneRole, RadioLease};
use vesta_link::client::{self, ClientOptions, Home, Joined};
use vesta_link::radio::{FoundService, Heard, LendEnd, LendError, LendLimits, Radio, RadioLink};
use vesta_link::{ALPN_RADIO, LinkHost, LinkOptions};

/// Allterco's company id (Shelly), as a vendor filter names it.
const VENDOR_ID: u16 = 0x0BA9;
/// Someone else's.
const OTHER_ID: u16 = 0x004C;
const SECRET: &[u8] = b"WIFI-PASSWORD-SECRET";

fn vendor_service() -> GattUuid {
    "5f6d4f53-5f52-5043-5f53-56435f49445f".parse().unwrap()
}

fn data_char() -> GattUuid {
    "5f6d4f53-5f52-5043-5f64-6174615f5f5f".parse().unwrap()
}

fn notify_char() -> GattUuid {
    "5f6d4f53-5f52-5043-5f72-785f63746c5f".parse().unwrap()
}

fn filter() -> RadioFilter {
    RadioFilter {
        manufacturer_ids: vec![VENDOR_ID],
        services: vec![vendor_service()],
    }
}

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

fn phone_options() -> ClientOptions {
    ClientOptions {
        bind: Some(loopback()),
    }
}

// ---------------------------------------------------------------------------
// A pretend Bluetooth on the phone
// ---------------------------------------------------------------------------

/// What the pretend Bluetooth saw done, for the test to check.
#[derive(Default)]
struct Seen {
    writes: Vec<(GattUuid, GattUuid, Vec<u8>)>,
    connected: Vec<String>,
    closed: usize,
    notify: Option<mpsc::Sender<Vec<u8>>>,
    listened: Vec<Duration>,
}

struct PretendBluetooth {
    seen: Arc<Mutex<Seen>>,
}

impl PretendBluetooth {
    fn new() -> (Arc<Self>, Arc<Mutex<Seen>>) {
        let seen = Arc::new(Mutex::new(Seen::default()));
        (
            Arc::new(Self {
                seen: Arc::clone(&seen),
            }),
            seen,
        )
    }

    /// The devices around, by their platform handle: what they advertise
    /// and the services they offer.
    fn devices() -> Vec<(Heard, Vec<FoundService>)> {
        let vendor = FoundService {
            uuid: vendor_service(),
            characteristics: vec![data_char(), notify_char()],
        };
        let generic = FoundService {
            uuid: GattUuid::assigned(0x1801),
            characteristics: vec![GattUuid::assigned(0x2A05)],
        };
        vec![
            (
                Heard {
                    device: "AA:BB:CC:00:00:01".to_owned(),
                    manufacturer_data: vec![(VENDOR_ID, vec![1, 2, 3]), (OTHER_ID, vec![9, 9])],
                    // Another company's service beside the vendor's: not told.
                    services: vec![vendor_service(), GattUuid::assigned(0xFE95)],
                    rssi: -50,
                },
                vec![vendor.clone(), generic.clone()],
            ),
            (
                // Says it is the vendor's, and is a keyboard.
                Heard {
                    device: "AA:BB:CC:00:00:02".to_owned(),
                    manufacturer_data: vec![(VENDOR_ID, vec![4])],
                    services: vec![],
                    rssi: -40,
                },
                vec![
                    vendor.clone(),
                    FoundService {
                        uuid: GattUuid::assigned(0x1812),
                        characteristics: vec![GattUuid::assigned(0x2A4D)],
                    },
                ],
            ),
            (
                // Someone else's device: never told to the home.
                Heard {
                    device: "AA:BB:CC:00:00:03".to_owned(),
                    manufacturer_data: vec![(OTHER_ID, vec![7])],
                    services: vec![GattUuid::assigned(0x180D)],
                    rssi: -30,
                },
                vec![],
            ),
            (
                // Says it is the vendor's, and says it is a keyboard in
                // its advertisement: never even connected to.
                Heard {
                    device: "AA:BB:CC:00:00:04".to_owned(),
                    manufacturer_data: vec![(VENDOR_ID, vec![5])],
                    services: vec![GattUuid::assigned(0x1812)],
                    rssi: -60,
                },
                vec![vendor.clone()],
            ),
            (
                // More manufacturer data than an advertisement holds: left
                // out, and with it the device.
                Heard {
                    device: "AA:BB:CC:00:00:05".to_owned(),
                    manufacturer_data: vec![(VENDOR_ID, vec![0; 70])],
                    services: vec![],
                    rssi: -20,
                },
                vec![vendor.clone()],
            ),
        ]
    }
}

#[async_trait]
impl Radio for PretendBluetooth {
    async fn scan(
        &self,
        _filter: &RadioFilter,
        listen: Duration,
    ) -> Result<Vec<Heard>, RadioError> {
        self.seen.lock().unwrap().listened.push(listen);
        // Everything it hears, as a careless platform layer would: the link
        // narrows it.
        Ok(Self::devices()
            .into_iter()
            .map(|(heard, _)| heard)
            .collect())
    }

    async fn connect(&self, device: &str) -> Result<Box<dyn RadioLink>, RadioError> {
        let (_, services) = Self::devices()
            .into_iter()
            .find(|(heard, _)| heard.device == device)
            .ok_or(RadioError::OutOfReach)?;
        self.seen.lock().unwrap().connected.push(device.to_owned());
        Ok(Box::new(PretendLink {
            services,
            seen: Arc::clone(&self.seen),
        }))
    }
}

struct PretendLink {
    services: Vec<FoundService>,
    seen: Arc<Mutex<Seen>>,
}

#[async_trait]
impl RadioLink for PretendLink {
    fn services(&self) -> &[FoundService] {
        &self.services
    }

    fn mtu(&self) -> usize {
        185
    }

    async fn write(
        &mut self,
        service: GattUuid,
        characteristic: GattUuid,
        bytes: &[u8],
    ) -> Result<(), RadioError> {
        self.seen
            .lock()
            .unwrap()
            .writes
            .push((service, characteristic, bytes.to_vec()));
        Ok(())
    }

    async fn read(
        &mut self,
        _service: GattUuid,
        _characteristic: GattUuid,
    ) -> Result<Vec<u8>, RadioError> {
        Ok(b"an answer".to_vec())
    }

    async fn subscribe(
        &mut self,
        _service: GattUuid,
        _characteristic: GattUuid,
    ) -> Result<mpsc::Receiver<Vec<u8>>, RadioError> {
        let (sender, receiver) = mpsc::channel(8);
        self.seen.lock().unwrap().notify = Some(sender);
        Ok(receiver)
    }

    async fn close(self: Box<Self>) {
        self.seen.lock().unwrap().closed += 1;
    }
}

// ---------------------------------------------------------------------------
// A real home, and its phones
// ---------------------------------------------------------------------------

struct House {
    host: LinkHost,
    radios: mpsc::Receiver<LentRadio>,
}

impl House {
    async fn start() -> Self {
        let mut options = LinkOptions::new(temp_dir("vesta-radio-home"), "Test home");
        options.bind = Some(loopback());
        options.clock = TestClock::new();
        let host = LinkHost::start(options).await.unwrap();
        let radios = host.take_radios().unwrap();
        Self { host, radios }
    }

    async fn join(&self, role: PhoneRole) -> Joined {
        let ticket = self
            .host
            .open_window(PairingGrant {
                role,
                guest_until: None,
            })
            .await
            .unwrap();
        let joined = client::pair(&ticket.link, "Test phone", &phone_options())
            .await
            .unwrap();
        self.host.close_window().await;
        joined
    }

    /// Plays the Hub: the next radio lent, which must be for `session`.
    async fn next_radio(&mut self, session: &str) -> LentRadio {
        let lent = tokio::time::timeout(Duration::from_secs(5), self.radios.recv())
            .await
            .expect("a radio is lent")
            .expect("the link is up");
        assert_eq!(lent.session(), session);
        lent
    }
}

/// Lends the pretend Bluetooth to `session`, with the Hub (the test)
/// taking it with the vendor filter.
async fn lend_and_take(
    house: &mut House,
    joined: &Joined,
    session: &str,
) -> (
    vesta_link::radio::Lending,
    Arc<dyn NearbyRadio>,
    RadioLease,
    Arc<Mutex<Seen>>,
) {
    let (bluetooth, seen) = PretendBluetooth::new();
    let lending = {
        let home = joined.home.clone();
        let key = joined.key.clone();
        let session = session.to_owned();
        tokio::spawn(async move {
            vesta_link::radio::lend(
                &home,
                key,
                &phone_options(),
                &session,
                bluetooth,
                LendLimits::default(),
            )
            .await
        })
    };
    let lent = house.next_radio(session).await;
    let (radio, lease) = lent.accept(filter()).unwrap();
    let lending = lending.await.unwrap().unwrap();
    (lending, radio, lease, seen)
}

/// Everything every test in this file logs, to check nothing secret is in
/// it. One subscriber for the whole process: one per thread would miss what
/// tracing decided nobody listens to while another test ran without one.
struct CapturedLog;

#[derive(Clone)]
struct Writer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

static LOG: std::sync::OnceLock<Arc<Mutex<Vec<u8>>>> = std::sync::OnceLock::new();

impl CapturedLog {
    fn start() -> Self {
        LOG.get_or_init(|| {
            let lines = Arc::new(Mutex::new(Vec::new()));
            let writer = Writer(Arc::clone(&lines));
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::DEBUG)
                .with_writer(move || writer.clone())
                .init();
            lines
        });
        Self
    }

    fn text(&self) -> String {
        LOG.get()
            .map(|lines| String::from_utf8_lossy(&lines.lock().unwrap()).into_owned())
            .unwrap_or_default()
    }
}

#[tokio::test]
async fn a_lent_radio_carries_a_flow_within_the_phones_rules() {
    let log = CapturedLog::start();
    let mut house = House::start().await;
    let joined = house.join(PhoneRole::Admin).await;
    let (lending, radio, lease, seen) = lend_and_take(&mut house, &joined, "session-1").await;

    // Only what the filter names, under ids of the lending's own.
    let adverts = radio.scan(Duration::from_millis(100)).await.unwrap();
    assert_eq!(
        adverts.len(),
        3,
        "someone else's device, and one with too much data, are never told"
    );
    for advert in &adverts {
        assert!(!advert.id.contains(':'), "never the phone's handle");
        assert!(
            advert
                .manufacturer_data
                .iter()
                .all(|(id, _)| *id == VENDOR_ID)
        );
        assert!(advert.services.iter().all(|uuid| *uuid == vendor_service()));
    }
    // Strongest first: the "keyboard" (-40), the device (-50), the one
    // that says it is a keyboard (-60).
    let (keyboard, device, announced) = (&adverts[0], &adverts[1], &adverts[2]);
    assert!(announced.services.is_empty(), "its profile is not told");
    assert_eq!(
        radio.connect(&announced.id).await.err(),
        Some(RadioError::Refused)
    );
    assert_eq!(device.manufacturer_data, vec![(VENDOR_ID, vec![1, 2, 3])]);
    assert_eq!(device.services, vec![vendor_service()]);

    // Never a device offering something standard beyond the generic.
    assert_eq!(
        radio.connect(&keyboard.id).await.err(),
        Some(RadioError::Refused)
    );
    // Never one it did not hear in this lending.
    assert_eq!(radio.connect("99").await.err(), Some(RadioError::Refused));

    let mut link = radio.connect(&device.id).await.unwrap();
    assert!(link.mtu() <= vesta_link::radio::MAX_OP_BYTES);
    // One device at a time.
    assert_eq!(
        radio.connect(&device.id).await.err(),
        Some(RadioError::Refused)
    );
    link.write(vendor_service(), data_char(), SECRET)
        .await
        .unwrap();
    assert_eq!(
        link.read(vendor_service(), data_char()).await.unwrap(),
        b"an answer"
    );
    // Only the filter's services, and only characteristics they offer.
    assert_eq!(
        link.write(GattUuid::assigned(0x1801), GattUuid::assigned(0x2A05), b"x")
            .await
            .err(),
        Some(RadioError::Refused)
    );
    assert_eq!(
        link.write(vendor_service(), GattUuid::assigned(0x2A00), b"x")
            .await
            .err(),
        Some(RadioError::Refused)
    );
    assert_eq!(
        link.write(vendor_service(), data_char(), &[0; 513])
            .await
            .err(),
        Some(RadioError::Refused)
    );

    let mut notified = link
        .subscribe(vendor_service(), notify_char())
        .await
        .unwrap();
    let sender = seen.lock().unwrap().notify.clone().unwrap();
    sender.send(b"it changed".to_vec()).await.unwrap();
    let got = tokio::time::timeout(Duration::from_secs(5), notified.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, b"it changed");
    // Once per characteristic, and only within the filter.
    assert_eq!(
        link.subscribe(vendor_service(), notify_char()).await.err(),
        Some(RadioError::Refused)
    );
    assert_eq!(
        link.subscribe(GattUuid::assigned(0x1801), GattUuid::assigned(0x2A05))
            .await
            .err(),
        Some(RadioError::Refused)
    );

    link.close().await;
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.writes.len(), 1, "nothing refused reached the radio");
        assert_eq!(seen.writes[0].2, SECRET);
        assert_eq!(
            seen.connected,
            vec!["AA:BB:CC:00:00:02", "AA:BB:CC:00:00:01"]
        );
        assert_eq!(seen.closed, 2, "the keyboard was let go at once");
    }

    // A link the flow drops without closing is closed all the same: the
    // phone is free for the next device.
    drop(radio.connect(&device.id).await.unwrap());
    let mut again = None;
    for _ in 0..100 {
        if let Ok(link) = radio.connect(&device.id).await {
            again = Some(link);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    again.expect("connected again").close().await;
    assert_eq!(seen.lock().unwrap().closed, 4);

    // The Hub lets it go: the phone hears it, and the radio is gone.
    drop(lease);
    let mut lending = lending;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), lending.ended())
            .await
            .unwrap(),
        LendEnd::HomeEnded
    );
    assert_eq!(
        radio.scan(Duration::from_millis(10)).await.err(),
        Some(RadioError::Gone)
    );

    // What was carried is in no log, on either side.
    let text = log.text();
    assert!(text.contains("lends its radio"), "{text}");
    assert!(!text.contains("WIFI-PASSWORD-SECRET"), "{text}");
    assert!(!text.contains(&base64_of(SECRET)), "{text}");
    assert!(!text.contains("AA:BB:CC"), "{text}");
    assert!(!text.contains("session-1"), "{text}");
    house.host.shutdown().await;
}

#[tokio::test]
async fn the_phone_stopping_tells_the_home() {
    let _log = CapturedLog::start();
    let mut house = House::start().await;
    let joined = house.join(PhoneRole::Admin).await;
    let (lending, radio, lease, seen) = lend_and_take(&mut house, &joined, "session-2").await;
    let adverts = radio.scan(Duration::from_millis(10)).await.unwrap();
    let _link = radio.connect(&adverts[1].id).await.unwrap();
    assert_eq!(lending.stop().await, LendEnd::Stopped);
    tokio::time::timeout(Duration::from_secs(5), lease.ended())
        .await
        .expect("the home hears it");
    assert_eq!(seen.lock().unwrap().closed, 1, "the device was let go");
    assert_eq!(
        radio.scan(Duration::from_millis(10)).await.err(),
        Some(RadioError::Gone)
    );
    house.host.shutdown().await;
}

#[tokio::test]
async fn only_the_flow_the_home_takes_gets_the_radio() {
    let _log = CapturedLog::start();
    let mut house = House::start().await;
    let joined = house.join(PhoneRole::Admin).await;
    let (bluetooth, _) = PretendBluetooth::new();
    let lending = {
        let (home, key) = (joined.home.clone(), joined.key.clone());
        tokio::spawn(async move {
            vesta_link::radio::lend(
                &home,
                key,
                &phone_options(),
                "not-yours",
                bluetooth,
                LendLimits::default(),
            )
            .await
        })
    };
    // The Hub finds no such flow of this phone's: it says no.
    drop(house.next_radio("not-yours").await);
    assert_eq!(lending.await.unwrap().err(), Some(LendError::NotLent));
    house.host.shutdown().await;
}

/// A crowd of made-up devices, all carrying the vendor's id, the
/// strongest the first heard; it remembers what it was asked to connect.
struct Crowd {
    connected: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl Radio for Crowd {
    async fn scan(
        &self,
        _filter: &RadioFilter,
        _listen: Duration,
    ) -> Result<Vec<Heard>, RadioError> {
        Ok((0..300i16)
            .map(|n| Heard {
                device: format!("crowd-{n}"),
                manufacturer_data: vec![(VENDOR_ID, vec![1])],
                services: Vec::new(),
                rssi: -100 - n,
            })
            .collect())
    }

    async fn connect(&self, device: &str) -> Result<Box<dyn RadioLink>, RadioError> {
        self.connected.lock().unwrap().push(device.to_owned());
        Err(RadioError::OutOfReach)
    }
}

#[tokio::test]
async fn a_crowd_of_devices_cannot_push_out_the_ones_answered() {
    let _log = CapturedLog::start();
    let mut house = House::start().await;
    let joined = house.join(PhoneRole::Admin).await;
    let connected = Arc::new(Mutex::new(Vec::new()));
    let crowd = Arc::new(Crowd {
        connected: Arc::clone(&connected),
    });
    let lending = {
        let (home, key) = (joined.home.clone(), joined.key.clone());
        tokio::spawn(async move {
            vesta_link::radio::lend(
                &home,
                key,
                &phone_options(),
                "session-crowd",
                crowd,
                LendLimits::default(),
            )
            .await
        })
    };
    let lent = house.next_radio("session-crowd").await;
    let (radio, _lease) = lent.accept(filter()).unwrap();
    let lending = lending.await.unwrap().unwrap();
    let adverts = radio.scan(Duration::from_millis(10)).await.unwrap();
    assert_eq!(adverts.len(), 64, "only as many as are answered");
    // The strongest, and its id still names it.
    assert_eq!(
        radio.connect(&adverts[0].id).await.err(),
        Some(RadioError::OutOfReach)
    );
    assert_eq!(*connected.lock().unwrap(), ["crowd-0"]);
    assert_eq!(lending.stop().await, LendEnd::Stopped);
    house.host.shutdown().await;
}

#[tokio::test]
async fn only_an_admins_phone_lends_its_radio() {
    let _log = CapturedLog::start();
    let house = House::start().await;
    let joined = house.join(PhoneRole::Member).await;
    let (bluetooth, _) = PretendBluetooth::new();
    let got = vesta_link::radio::lend(
        &joined.home,
        joined.key.clone(),
        &phone_options(),
        "session",
        bluetooth,
        LendLimits::default(),
    )
    .await;
    assert_eq!(got.err(), Some(LendError::NotAdmin));
    house.host.shutdown().await;
}

#[tokio::test]
async fn removing_the_phone_ends_its_lending() {
    let _log = CapturedLog::start();
    let mut house = House::start().await;
    let joined = house.join(PhoneRole::Admin).await;
    let (mut lending, _radio, lease, _) = lend_and_take(&mut house, &joined, "session-3").await;
    let phone = house.host.phones().await.into_iter().next().unwrap();
    house.host.remove_phone(&phone.id).await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), lending.ended())
            .await
            .unwrap(),
        LendEnd::HomeEnded
    );
    tokio::time::timeout(Duration::from_secs(5), lease.ended())
        .await
        .expect("the home hears it");
    house.host.shutdown().await;
}

// ---------------------------------------------------------------------------
// A home that asks for more than the phone lends
// ---------------------------------------------------------------------------

/// A "home" that speaks the protocol by hand: what a compromised home, or a
/// fake one a phone was tricked into joining, could send.
struct RogueHome {
    endpoint: Endpoint,
}

impl RogueHome {
    async fn start() -> Self {
        Self::start_with(QuicTransportConfig::builder().build()).await
    }

    /// One that reads almost nothing of what the phone sends.
    async fn deaf() -> Self {
        Self::start_with(
            QuicTransportConfig::builder()
                .stream_receive_window(VarInt::from_u32(64))
                .receive_window(VarInt::from_u32(256))
                .build(),
        )
        .await
    }

    async fn start_with(transport: QuicTransportConfig) -> Self {
        let endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::generate())
            .relay_mode(RelayMode::Disabled)
            .clear_address_lookup()
            .alpns(vec![ALPN_RADIO.to_vec()])
            .transport_config(transport)
            .clear_ip_transports()
            .bind_addr(loopback())
            .unwrap()
            .bind()
            .await
            .unwrap();
        Self { endpoint }
    }

    /// The phone's idea of this home.
    fn home(&self) -> Home {
        let addrs: Vec<SocketAddr> = self.endpoint.addr().ip_addrs().copied().collect();
        Home {
            hub: self.endpoint.id(),
            home_id: "rogue".to_owned(),
            home_name: "Rogue".to_owned(),
            role: PhoneRole::Admin,
            expires_at: None,
            addrs,
            lookup: None,
            relays: None,
        }
    }

    /// Takes the phone's connection and hello, and answers with `welcome`
    /// (raw JSON).
    async fn welcome(
        &self,
        welcome: &str,
    ) -> (
        iroh::endpoint::Connection,
        iroh::endpoint::SendStream,
        iroh::endpoint::RecvStream,
    ) {
        let incoming = self.endpoint.accept().await.unwrap();
        let conn = incoming.accept().unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let hello = read(&mut recv).await.unwrap();
        assert_eq!(hello["t"], "hello");
        write(&mut send, welcome).await;
        (conn, send, recv)
    }
}

async fn write(send: &mut iroh::endpoint::SendStream, json: &str) {
    let len = u16::try_from(json.len()).unwrap();
    send.write_all(&len.to_be_bytes()).await.unwrap();
    send.write_all(json.as_bytes()).await.unwrap();
}

async fn read(recv: &mut iroh::endpoint::RecvStream) -> Option<serde_json::Value> {
    let mut len = [0u8; 2];
    recv.read_exact(&mut len).await.ok()?;
    let mut body = vec![0u8; usize::from(u16::from_be_bytes(len))];
    recv.read_exact(&mut body).await.ok()?;
    serde_json::from_slice(&body).ok()
}

const VENDOR_FILTER: &str = r#"{"t":"welcome","filter":{"manufacturer_ids":[2985],"services":["5f6d4f53-5f52-5043-5f53-56435f49445f"]}}"#;

/// Asks `op` (raw JSON) as operation `id` and returns the phone's answer.
async fn ask(
    send: &mut iroh::endpoint::SendStream,
    recv: &mut iroh::endpoint::RecvStream,
    id: u32,
    op: &str,
) -> serde_json::Value {
    write(send, &format!(r#"{{"t":"ask","id":{id},"op":{op}}}"#)).await;
    let answer = tokio::time::timeout(Duration::from_secs(5), read(recv))
        .await
        .unwrap()
        .expect("an answer");
    assert_eq!(answer["id"], id);
    answer
}

fn refused(answer: &serde_json::Value) -> bool {
    answer["t"] == "failed" && answer["error"] == "refused"
}

#[tokio::test]
async fn a_filter_naming_something_standard_ends_the_lending() {
    let _log = CapturedLog::start();
    let rogue = RogueHome::start().await;
    let (bluetooth, _) = PretendBluetooth::new();
    let home = rogue.home();
    let phone = tokio::spawn(async move {
        vesta_link::radio::lend(
            &home,
            SecretKey::generate(),
            &phone_options(),
            "session",
            bluetooth,
            LendLimits::default(),
        )
        .await
    });
    // A keyboard's service, beside the vendor's.
    let (conn, _send, _recv) = rogue
        .welcome(r#"{"t":"welcome","filter":{"manufacturer_ids":[2985],"services":["5f6d4f53-5f52-5043-5f53-56435f49445f","00001812-0000-1000-8000-00805f9b34fb"]}}"#)
        .await;
    assert_eq!(phone.await.unwrap().err(), Some(LendError::OutsideRules));
    conn.close(VarInt::from_u32(0), b"");
    rogue.endpoint.close().await;
}

#[tokio::test]
async fn a_filter_naming_the_phones_people_carry_ends_the_lending() {
    let _log = CapturedLog::start();
    let rogue = RogueHome::start().await;
    let (bluetooth, _) = PretendBluetooth::new();
    let home = rogue.home();
    let phone = tokio::spawn(async move {
        vesta_link::radio::lend(
            &home,
            SecretKey::generate(),
            &phone_options(),
            "session",
            bluetooth,
            LendLimits::default(),
        )
        .await
    });
    // Apple's company id (76), beside the vendor's.
    let (conn, _send, _recv) = rogue
        .welcome(r#"{"t":"welcome","filter":{"manufacturer_ids":[2985,76],"services":[]}}"#)
        .await;
    assert_eq!(phone.await.unwrap().err(), Some(LendError::OutsideRules));
    conn.close(VarInt::from_u32(0), b"");
    rogue.endpoint.close().await;
}

/// What a rogue home keeps open so the phone cannot see it go.
type Held = (
    iroh::endpoint::Connection,
    iroh::endpoint::SendStream,
    iroh::endpoint::RecvStream,
);

/// Lends to `rogue` and keeps asking for scans it never reads the answers
/// of, until the phone can write no more.
async fn wedged(rogue: &RogueHome, limits: LendLimits) -> (vesta_link::radio::Lending, Held) {
    let (bluetooth, _) = PretendBluetooth::new();
    let home = rogue.home();
    let phone = tokio::spawn(async move {
        vesta_link::radio::lend(
            &home,
            SecretKey::generate(),
            &phone_options(),
            "session",
            bluetooth,
            limits,
        )
        .await
    });
    let (conn, mut send, recv) = rogue.welcome(VENDOR_FILTER).await;
    let lending = phone.await.unwrap().unwrap();
    for id in 1..=200 {
        write(
            &mut send,
            &format!(r#"{{"t":"ask","id":{id},"op":{{"op":"scan","listen_ms":1}}}}"#),
        )
        .await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Kept open by the caller: the phone must end it by itself.
    (lending, (conn, send, recv))
}

#[tokio::test]
async fn a_home_that_stops_reading_cannot_keep_the_phone_lending() {
    let _log = CapturedLog::start();
    let rogue = RogueHome::deaf().await;
    let (lending, _held) = wedged(&rogue, LendLimits::default()).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), lending.stop())
            .await
            .expect("stopping is never held up by the home"),
        LendEnd::Stopped
    );

    let rogue = RogueHome::deaf().await;
    let (mut lending, _held) = wedged(
        &rogue,
        LendLimits {
            lasts: Duration::from_secs(1),
            ..LendLimits::default()
        },
    )
    .await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(4), lending.ended())
            .await
            .expect("the time limit is never held up by the home"),
        LendEnd::TimeUp
    );
}

#[tokio::test]
async fn whatever_the_home_asks_the_phone_keeps_to_its_rules() {
    let _log = CapturedLog::start();
    let rogue = RogueHome::start().await;
    let (bluetooth, seen) = PretendBluetooth::new();
    let home = rogue.home();
    let limits = LendLimits {
        ops: 12,
        ..LendLimits::default()
    };
    let phone = tokio::spawn(async move {
        vesta_link::radio::lend(
            &home,
            SecretKey::generate(),
            &phone_options(),
            "session",
            bluetooth,
            limits,
        )
        .await
    });
    let (_conn, mut send, mut recv) = rogue.welcome(VENDOR_FILTER).await;
    let mut lending = phone.await.unwrap().unwrap();

    let data = r#""5f6d4f53-5f52-5043-5f64-6174615f5f5f""#;
    let vendor = r#""5f6d4f53-5f52-5043-5f53-56435f49445f""#;
    // 1. Connecting to a device never heard.
    let answer = ask(&mut send, &mut recv, 1, r#"{"op":"connect","advert":"1"}"#).await;
    assert!(refused(&answer), "{answer}");
    // 2. A scan of an hour listens at most what the phone allows, and
    //    tells only the filter's devices.
    let answer = ask(
        &mut send,
        &mut recv,
        2,
        r#"{"op":"scan","listen_ms":3600000}"#,
    )
    .await;
    let adverts = answer["reply"]["adverts"].as_array().unwrap().clone();
    assert_eq!(adverts.len(), 3, "{answer}");
    assert_eq!(
        seen.lock().unwrap().listened,
        vec![vesta_link::radio::MAX_SCAN]
    );
    let device = adverts.iter().find(|advert| advert["rssi"] == -50).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // 3. Connected.
    let answer = ask(
        &mut send,
        &mut recv,
        3,
        &format!(r#"{{"op":"connect","advert":"{device}"}}"#),
    )
    .await;
    assert_eq!(answer["reply"]["r"], "connected", "{answer}");
    let link = answer["reply"]["link"].as_u64().unwrap();
    // 4. A standard service, though the device offers it.
    let answer = ask(
        &mut send,
        &mut recv,
        4,
        &format!(
            r#"{{"op":"write","link":{link},"service":"00001801-0000-1000-8000-00805f9b34fb","characteristic":"00002a05-0000-1000-8000-00805f9b34fb","bytes":"eA=="}}"#
        ),
    )
    .await;
    assert!(refused(&answer), "{answer}");
    // 5. More than an attribute holds.
    let big = base64_of(&[7; 600]);
    let answer = ask(
        &mut send,
        &mut recv,
        5,
        &format!(
            r#"{{"op":"write","link":{link},"service":{vendor},"characteristic":{data},"bytes":"{big}"}}"#
        ),
    )
    .await;
    assert!(refused(&answer), "{answer}");
    // 6. A link that is not the open one.
    let answer = ask(
        &mut send,
        &mut recv,
        6,
        &format!(
            r#"{{"op":"read","link":{},"service":{vendor},"characteristic":{data}}}"#,
            link + 1
        ),
    )
    .await;
    assert!(refused(&answer), "{answer}");
    // 7. A second device while one is open.
    let answer = ask(
        &mut send,
        &mut recv,
        7,
        &format!(r#"{{"op":"connect","advert":"{device}"}}"#),
    )
    .await;
    assert!(refused(&answer), "{answer}");
    // 8. What the rules allow still works.
    let answer = ask(
        &mut send,
        &mut recv,
        8,
        &format!(
            r#"{{"op":"write","link":{link},"service":{vendor},"characteristic":{data},"bytes":"eA=="}}"#
        ),
    )
    .await;
    assert_eq!(answer["t"], "done", "{answer}");
    assert_eq!(
        seen.lock().unwrap().writes.len(),
        1,
        "only the allowed write"
    );
    // 9.–12. Until the operations run out; the thirteenth ends it.
    for id in 9..=12 {
        let answer = ask(&mut send, &mut recv, id, r#"{"op":"scan","listen_ms":1}"#).await;
        assert_eq!(answer["t"], "done", "{answer}");
    }
    let answer = ask(&mut send, &mut recv, 13, r#"{"op":"scan","listen_ms":1}"#).await;
    assert!(refused(&answer), "{answer}");
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), lending.ended())
            .await
            .unwrap(),
        LendEnd::TooMany
    );
    assert_eq!(seen.lock().unwrap().closed, 1, "the device was let go");
    rogue.endpoint.close().await;
}

#[tokio::test]
async fn a_lending_lasts_what_the_phone_allows() {
    let _log = CapturedLog::start();
    let rogue = RogueHome::start().await;
    let (bluetooth, _) = PretendBluetooth::new();
    let home = rogue.home();
    let limits = LendLimits {
        lasts: Duration::from_millis(500),
        ..LendLimits::default()
    };
    let phone = tokio::spawn(async move {
        vesta_link::radio::lend(
            &home,
            SecretKey::generate(),
            &phone_options(),
            "session",
            bluetooth,
            limits,
        )
        .await
    });
    let (_conn, _send, _recv) = rogue.welcome(VENDOR_FILTER).await;
    let mut lending = phone.await.unwrap().unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), lending.ended())
            .await
            .unwrap(),
        LendEnd::TimeUp
    );
    rogue.endpoint.close().await;
}

fn base64_of(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
