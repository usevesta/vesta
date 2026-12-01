//! "Add a phone" end to end: a home and phones as iroh endpoints in one
//! process, on loopback. No relays, no internet, no sleeping on the wall
//! clock for protocol rules (the home's clock is moved by hand).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::broadcast;
use vesta_core::pairing::{LinkError, LinkEvent, PairingGrant, PhoneLink, PhoneRole};
use vesta_link::client::{self, ClientOptions, ConnectError, FileKeyStore, KeyStore, PairError};
use vesta_link::{Clock, LinkHost, LinkOptions, PairingPayload, PairingSecret};

/// The wall clock and the monotonic clock, both moved by hand.
struct TestClock(Mutex<(Timestamp, Duration)>);

impl TestClock {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new((
            Timestamp::now(),
            Duration::from_secs(1_000),
        ))))
    }

    /// Time passes.
    fn forward(&self, secs: i64) {
        let mut now = self.0.lock().unwrap();
        now.0 = now.0.checked_add(SignedDuration::from_secs(secs)).unwrap();
        now.1 += Duration::from_secs(u64::try_from(secs).unwrap());
    }

    /// Someone (or a forged time server) sets the wall clock back. No
    /// time passes.
    fn back(&self, secs: i64) {
        let mut now = self.0.lock().unwrap();
        now.0 = now.0.checked_sub(SignedDuration::from_secs(secs)).unwrap();
    }

    /// The wall clock is put right again after [`TestClock::back`].
    fn set_right(&self, secs: i64) {
        let mut now = self.0.lock().unwrap();
        now.0 = now.0.checked_add(SignedDuration::from_secs(secs)).unwrap();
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

struct Home {
    host: LinkHost,
    clock: Arc<TestClock>,
    dir: PathBuf,
    events: broadcast::Receiver<LinkEvent>,
}

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

fn temp_dir() -> PathBuf {
    let mut suffix = [0u8; 8];
    getrandom_fill(&mut suffix);
    let name: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
    let dir = std::env::temp_dir().join(format!("vesta-link-test-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn getrandom_fill(buf: &mut [u8]) {
    // A fresh key's public half is as random as anything else here.
    let key = vesta_link::SecretKey::generate();
    buf.copy_from_slice(&key.public().as_bytes()[..buf.len()]);
}

async fn start_in(dir: PathBuf, clock: Arc<TestClock>) -> Home {
    let mut options = LinkOptions::new(&dir, "Test home");
    options.bind = Some(loopback());
    options.clock = clock.clone();
    // A silent phone is dropped quickly, so the tests for it are quick.
    options.pair_timeout = Duration::from_secs(1);
    let host = LinkHost::start(options).await.unwrap();
    let events = host.subscribe();
    Home {
        host,
        clock,
        dir,
        events,
    }
}

async fn start() -> Home {
    start_in(temp_dir(), TestClock::new()).await
}

fn phone() -> ClientOptions {
    ClientOptions {
        bind: Some(loopback()),
    }
}

fn grant(role: PhoneRole) -> PairingGrant {
    PairingGrant {
        role,
        guest_until: None,
    }
}

impl Home {
    async fn open(&self, role: PhoneRole) -> String {
        self.host.open_window(grant(role)).await.unwrap().link
    }

    async fn event(&mut self) -> LinkEvent {
        tokio::time::timeout(Duration::from_secs(5), self.events.recv())
            .await
            .expect("an event within 5 s")
            .unwrap()
    }

    /// Waits for an event that matches, skipping others.
    async fn event_where(&mut self, want: impl Fn(&LinkEvent) -> bool) -> LinkEvent {
        loop {
            let event = self.event().await;
            if want(&event) {
                return event;
            }
        }
    }

    async fn stop(self) {
        self.host.shutdown().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn a_phone_joins_by_scanning_the_code() {
    let mut home = start().await;
    assert!(home.host.window().await.is_none());
    assert!(home.host.phones().await.is_empty());

    let ticket = home
        .host
        .open_window(grant(PhoneRole::Member))
        .await
        .unwrap();
    assert!(ticket.link.starts_with("https://pair.usevesta.com/p#"));
    assert!(!format!("{ticket:?}").contains(&ticket.link));
    let payload = PairingPayload::from_link(&ticket.link).unwrap();
    assert_eq!(payload.hub, home.host.id());
    assert_eq!(payload.addrs, home.host.local_addrs());
    assert!(!payload.addrs.is_empty());

    let joined = client::pair(&ticket.link, "Hall phone", &phone())
        .await
        .unwrap();
    assert_eq!(joined.home.hub, home.host.id());
    assert_eq!(joined.home.home_name, "Test home");
    assert_eq!(joined.home.role, PhoneRole::Member);
    assert_eq!(joined.home.expires_at, None);
    assert_eq!(joined.home.addrs, payload.addrs);
    assert!(!joined.home.home_id.is_empty());

    let phones = home.host.phones().await;
    assert_eq!(phones.len(), 1);
    assert_eq!(phones[0].name, "Hall phone");
    assert_eq!(phones[0].role, PhoneRole::Member);
    assert!(!phones[0].connected);
    // The API's id is opaque: it is not the phone's key in any spelling.
    assert_ne!(phones[0].id, joined.key.public().to_string());
    assert_eq!(home.event().await, LinkEvent::PhoneAdded(phones[0].clone()));

    // The window stays open with a fresh code for the next phone.
    let next = home.host.window().await.unwrap();
    assert_ne!(next.link, ticket.link);

    // The app keeps the key per home, in a private file for now.
    let keys = FileKeyStore::new(home.dir.join("phone-keys"));
    keys.save(&joined.home.hub, &joined.key).unwrap();
    let key = keys.load(&joined.home.hub).unwrap().unwrap();
    assert_eq!(key.public(), joined.key.public());
    home.stop().await;
}

#[tokio::test]
async fn a_phone_that_joins_hears_the_name_the_home_has_now() {
    // Started before the home had a name (the first run names it later).
    let home = start().await;
    let first = client::pair(&home.open(PhoneRole::Member).await, "Hall phone", &phone())
        .await
        .unwrap();
    assert_eq!(first.home.home_name, "Test home");

    home.host.set_home_name("  Casa de prueba ");
    let next = home.host.window().await.unwrap().link;
    let second = client::pair(&next, "Kitchen phone", &phone())
        .await
        .unwrap();
    assert_eq!(second.home.home_name, "Casa de prueba");

    // Through the trait the Hub holds; a name with nothing to show changes
    // nothing.
    let link: &dyn PhoneLink = &home.host;
    link.set_home_name("Casa de la playa");
    link.set_home_name(" \u{200B} ");
    let next = home.host.window().await.unwrap().link;
    let third = client::pair(&next, "Hall tablet", &phone()).await.unwrap();
    assert_eq!(third.home.home_name, "Casa de la playa");
    home.stop().await;
}

#[tokio::test]
async fn a_wrong_code_is_refused_and_does_not_block_the_right_one() {
    let home = start().await;
    let link = home.open(PhoneRole::Member).await;

    let forged = PairingPayload {
        hub: home.host.id(),
        secret: PairingSecret::generate().unwrap(),
        addrs: home.host.local_addrs(),
    }
    .to_link("pair.usevesta.com")
    .unwrap();
    for _ in 0..3 {
        let err = client::pair(&forged, "Stranger", &phone())
            .await
            .unwrap_err();
        assert_eq!(err, PairError::Refused);
    }
    assert!(home.host.phones().await.is_empty());
    // No failure counter: the window is still open and the real code works.
    assert_eq!(home.host.window().await.unwrap().link, link);
    client::pair(&link, "Hall phone", &phone()).await.unwrap();
    assert_eq!(home.host.phones().await.len(), 1);
    home.stop().await;
}

#[tokio::test]
async fn a_used_code_tells_both_sides() {
    let mut home = start().await;
    let link = home.open(PhoneRole::Member).await;

    client::pair(&link, "First phone", &phone()).await.unwrap();
    let first = home.host.phones().await.remove(0);
    assert_eq!(home.event().await, LinkEvent::PhoneAdded(first.clone()));

    // A second phone with a photo of the same code.
    let err = client::pair(&link, "Second phone", &phone())
        .await
        .unwrap_err();
    assert_eq!(err, PairError::AlreadyUsed);
    assert_eq!(
        home.event().await,
        LinkEvent::CodeReused {
            first: Some(first.clone())
        }
    );
    assert_eq!(home.host.phones().await, vec![first.clone()]);

    // The panel removes the phone that used it; a later reuse still
    // answers loudly, with nobody left to point at.
    home.host.remove_phone(&first.id).await.unwrap();
    assert_eq!(home.event().await, LinkEvent::PhonesChanged);
    let err = client::pair(&link, "Third phone", &phone())
        .await
        .unwrap_err();
    assert_eq!(err, PairError::AlreadyUsed);
    assert_eq!(home.event().await, LinkEvent::CodeReused { first: None });
    home.stop().await;
}

#[tokio::test]
async fn a_rotated_code_works_once_more_and_older_ones_do_not() {
    let home = start().await;
    let first = home.open(PhoneRole::Member).await;
    let ticket = home.host.window().await.unwrap();
    assert_eq!(ticket.link, first);

    home.clock.forward(30);
    let second = home.host.window().await.unwrap().link;
    assert_ne!(second, first);
    // One rotation ago: still accepted.
    client::pair(&first, "Slow scanner", &phone())
        .await
        .unwrap();

    home.clock.forward(30);
    let third = home.host.window().await.unwrap().link;
    home.clock.forward(30);
    let fourth = home.host.window().await.unwrap().link;
    // `second` is now two rotations old.
    let err = client::pair(&second, "Too late", &phone())
        .await
        .unwrap_err();
    assert_eq!(err, PairError::Refused);
    client::pair(&third, "Previous code", &phone())
        .await
        .unwrap();
    client::pair(&fourth, "Current code", &phone())
        .await
        .unwrap();

    let names: Vec<String> = home
        .host
        .phones()
        .await
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names.len(), 3);
    assert!(!names.contains(&"Too late".to_owned()));
    home.stop().await;
}

#[tokio::test]
async fn without_an_open_window_nobody_joins() {
    let mut home = start().await;

    // Never opened: a made-up code for the right home.
    let forged = PairingPayload {
        hub: home.host.id(),
        secret: PairingSecret::generate().unwrap(),
        addrs: home.host.local_addrs(),
    }
    .to_link("pair.usevesta.com")
    .unwrap();
    let err = client::pair(&forged, "Stranger", &phone())
        .await
        .unwrap_err();
    assert_eq!(err, PairError::WindowClosed);

    // Closed by leaving the screen: the code that was on it is dead.
    let link = home.open(PhoneRole::Member).await;
    home.host.close_window().await;
    assert!(home.host.window().await.is_none());
    let err = client::pair(&link, "Late phone", &phone())
        .await
        .unwrap_err();
    assert_eq!(err, PairError::WindowClosed);

    // Closed by the time limit, with nobody asking: the admins are told.
    let link = home.open(PhoneRole::Member).await;
    home.clock.forward(600);
    assert_eq!(home.event().await, LinkEvent::WindowClosed);
    assert!(home.host.window().await.is_none());
    let err = client::pair(&link, "Late phone", &phone())
        .await
        .unwrap_err();
    assert_eq!(err, PairError::WindowClosed);

    // A replaced window: the old code stops working, the role is the new one.
    let old = home.open(PhoneRole::Admin).await;
    let new = home.open(PhoneRole::Member).await;
    let err = client::pair(&old, "Old code", &phone()).await.unwrap_err();
    assert_eq!(err, PairError::Refused);
    let joined = client::pair(&new, "New code", &phone()).await.unwrap();
    assert_eq!(joined.home.role, PhoneRole::Member);
    assert_eq!(home.host.phones().await.len(), 1);
    home.stop().await;
}

#[tokio::test]
async fn guests_need_an_end_time_and_lose_access_at_it() {
    let mut home = start().await;
    let guest = |until| PairingGrant {
        role: PhoneRole::Guest,
        guest_until: until,
    };
    assert_eq!(
        home.host.open_window(guest(None)).await.unwrap_err(),
        LinkError::InvalidGrant
    );
    assert_eq!(
        home.host
            .open_window(guest(Some(home.clock.now())))
            .await
            .unwrap_err(),
        LinkError::InvalidGrant
    );

    let until = home
        .clock
        .now()
        .checked_add(SignedDuration::from_secs(3_600))
        .unwrap();
    let link = home
        .host
        .open_window(guest(Some(until)))
        .await
        .unwrap()
        .link;
    let joined = client::pair(&link, "Visitor", &phone()).await.unwrap();
    assert_eq!(joined.home.role, PhoneRole::Guest);
    assert_eq!(joined.home.expires_at, Some(until));
    home.host.close_window().await;

    let conn = client::connect(&joined.home, joined.key.clone(), &phone())
        .await
        .unwrap();
    home.event_where(|e| *e == LinkEvent::PhonesChanged).await;
    assert!(home.host.phones().await[0].connected);

    // The hour is over: the connection ends and the guest is gone.
    home.clock.forward(3_600);
    let why = tokio::time::timeout(Duration::from_secs(5), conn.closed())
        .await
        .unwrap();
    assert_eq!(why, ConnectError::NotPaired);
    assert!(home.host.phones().await.is_empty());
    let err = client::connect(&joined.home, joined.key, &phone())
        .await
        .unwrap_err();
    assert_eq!(err, ConnectError::NotPaired);
    home.stop().await;
}

#[tokio::test]
async fn a_paired_phone_connects_and_a_removed_one_is_cut_off() {
    let mut home = start().await;
    let mut streams = home.host.api_streams().unwrap();
    assert!(home.host.api_streams().is_none(), "one receiver only");

    let link = home.open(PhoneRole::Admin).await;
    let joined = client::pair(&link, "Hall phone", &phone()).await.unwrap();
    home.host.close_window().await;
    let added = home.host.phones().await.remove(0);
    assert_eq!(added.last_seen_at, None);

    // A key the home has never seen is closed right after the handshake.
    let stranger = vesta_link::SecretKey::generate();
    let err = client::connect(&joined.home, stranger, &phone())
        .await
        .unwrap_err();
    assert_eq!(err, ConnectError::NotPaired);

    let conn = client::connect(&joined.home, joined.key.clone(), &phone())
        .await
        .unwrap();
    home.event_where(|e| *e == LinkEvent::PhonesChanged).await;
    let listed = home.host.phones().await.remove(0);
    assert!(listed.connected);
    assert!(listed.last_seen_at.is_some());
    assert!(home.host.phone(&added.id).unwrap().connected);

    // One stream carries plain bytes both ways, tagged with the phone's id.
    let (mut send, mut recv) = conn.open_stream().await.unwrap();
    send.write_all(b"ping").await.unwrap();
    let mut stream = tokio::time::timeout(Duration::from_secs(5), streams.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stream.phone_id(), added.id);
    let mut buf = [0u8; 4];
    stream.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"ping");
    stream.write_all(b"pong").await.unwrap();
    recv.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"pong");

    // Renaming is a label change only.
    let renamed = home
        .host
        .rename_phone(&added.id, "  Dad's phone ")
        .await
        .unwrap();
    assert_eq!(renamed.name, "Dad's phone");
    assert!(renamed.connected);
    assert_eq!(
        home.host.rename_phone(&added.id, " ").await.unwrap_err(),
        LinkError::InvalidName
    );
    assert_eq!(
        home.host.rename_phone("nobody", "Name").await.unwrap_err(),
        LinkError::UnknownPhone
    );

    // Removing it closes its connection at once and refuses the next.
    home.host.remove_phone(&added.id).await.unwrap();
    let why = tokio::time::timeout(Duration::from_secs(5), conn.closed())
        .await
        .unwrap();
    assert_eq!(why, ConnectError::NotPaired);
    assert!(home.host.phones().await.is_empty());
    assert!(home.host.phone(&added.id).is_none());
    assert_eq!(
        home.host.remove_phone(&added.id).await.unwrap_err(),
        LinkError::UnknownPhone
    );
    let err = client::connect(&joined.home, joined.key, &phone())
        .await
        .unwrap_err();
    assert_eq!(err, ConnectError::NotPaired);
    home.stop().await;
}

/// `pairing.md`, threat model: someone on the home network cannot block
/// pairing. There is no shared counter or bucket for junk to use up.
#[tokio::test]
async fn junk_from_strangers_never_blocks_a_real_phone() {
    let home = start().await;
    let link = home.open(PhoneRole::Member).await;
    let forged = forged_link(&home);

    // Far more wrong codes than any limit there ever was, with the clock
    // standing still: each is simply refused.
    for _ in 0..40 {
        let err = client::pair(&forged, "Junk", &phone()).await.unwrap_err();
        assert_eq!(err, PairError::Refused);
    }
    // Junk keeps arriving from other keys while the real phone joins.
    let junk: Vec<_> = (0..4)
        .map(|_| {
            let forged = forged.clone();
            tokio::spawn(async move {
                for _ in 0..10 {
                    let _ = client::pair(&forged, "Junk", &phone()).await;
                }
            })
        })
        .collect();
    assert_eq!(home.host.window().await.unwrap().link, link, "same code");
    client::pair(&link, "Hall phone", &phone()).await.unwrap();
    for task in junk {
        task.await.unwrap();
    }
    let phones = home.host.phones().await;
    assert_eq!(phones.len(), 1);
    assert_eq!(phones[0].name, "Hall phone");
    home.stop().await;
}

/// A removal must hold even when the list of phones cannot be saved (disk
/// full, read-only): the phone is cut off and refused first, the caller is
/// told the save failed, and the save is repeated until it works.
#[tokio::test]
async fn a_removed_phone_stays_out_even_when_the_save_fails() {
    let home = start().await;
    let link = home.open(PhoneRole::Member).await;
    let joined = client::pair(&link, "Lost phone", &phone()).await.unwrap();
    home.host.close_window().await;
    let added = home.host.phones().await.remove(0);
    let conn = client::connect(&joined.home, joined.key.clone(), &phone())
        .await
        .unwrap();

    // The disk stops taking writes.
    std::fs::remove_dir_all(&home.dir).unwrap();
    assert_eq!(
        home.host.remove_phone(&added.id).await.unwrap_err(),
        LinkError::Storage
    );
    let why = tokio::time::timeout(Duration::from_secs(5), conn.closed())
        .await
        .unwrap();
    assert_eq!(why, ConnectError::NotPaired);
    assert!(home.host.phones().await.is_empty());
    assert!(home.host.phone(&added.id).is_none());
    let err = client::connect(&joined.home, joined.key.clone(), &phone())
        .await
        .unwrap_err();
    assert_eq!(err, ConnectError::NotPaired);

    // The disk works again: the removal reaches the file by itself.
    std::fs::create_dir_all(&home.dir).unwrap();
    let file = home.dir.join("clients.json");
    for _ in 0..50 {
        if file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains(&joined.key.public().to_string()));
    home.stop().await;
}

/// Setting the hub's clock back (by hand, a dead clock battery, a forged
/// time server) must not give an expired guest its access back, in this
/// run or after a restart.
#[tokio::test]
async fn setting_the_clock_back_does_not_bring_a_guest_back() {
    let home = start().await;
    let until = home
        .clock
        .now()
        .checked_add(SignedDuration::from_secs(3_600))
        .unwrap();
    let link = home
        .host
        .open_window(PairingGrant {
            role: PhoneRole::Guest,
            guest_until: Some(until),
        })
        .await
        .unwrap()
        .link;
    let joined = client::pair(&link, "Visitor", &phone()).await.unwrap();
    home.host.close_window().await;
    let conn = client::connect(&joined.home, joined.key.clone(), &phone())
        .await
        .unwrap();

    home.clock.forward(3_600);
    let why = tokio::time::timeout(Duration::from_secs(5), conn.closed())
        .await
        .unwrap();
    assert_eq!(why, ConnectError::NotPaired);
    // The guest is deleted from the file, not just hidden.
    let file = home.dir.join("clients.json");
    let key = joined.key.public().to_string();
    for _ in 0..50 {
        if !std::fs::read_to_string(&file).unwrap().contains(&key) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!std::fs::read_to_string(&file).unwrap().contains(&key));

    // Back to "half an hour before the end".
    home.clock.back(5_400);
    assert!(home.host.phones().await.is_empty());
    let err = client::connect(&joined.home, joined.key.clone(), &phone())
        .await
        .unwrap_err();
    assert_eq!(err, ConnectError::NotPaired);

    // And after a restart with the stale clock.
    let (dir, clock) = (home.dir.clone(), home.clock.clone());
    home.host.shutdown().await;
    drop(home);
    let home = start_in(dir, clock).await;
    assert!(home.host.phones().await.is_empty());
    let mut known = joined.home.clone();
    known.addrs = home.host.local_addrs();
    let err = client::connect(&known, joined.key, &phone())
        .await
        .unwrap_err();
    assert_eq!(err, ConnectError::NotPaired);
    home.stop().await;
}

/// While the clock reads earlier than a time the home has already seen,
/// nobody knows what time it is: guests wait (`pairing.md`, "Roles"),
/// everyone else carries on.
#[tokio::test]
async fn guests_wait_while_the_clock_cannot_be_trusted() {
    let mut home = start().await;
    let until = home
        .clock
        .now()
        .checked_add(SignedDuration::from_secs(7 * 86_400))
        .unwrap();
    let link = home
        .host
        .open_window(PairingGrant {
            role: PhoneRole::Guest,
            guest_until: Some(until),
        })
        .await
        .unwrap()
        .link;
    let guest = client::pair(&link, "Visitor", &phone()).await.unwrap();
    let link = home.open(PhoneRole::Member).await;
    let member = client::pair(&link, "Hall phone", &phone()).await.unwrap();
    home.host.close_window().await;
    let guest_conn = client::connect(&guest.home, guest.key.clone(), &phone())
        .await
        .unwrap();
    let member_conn = client::connect(&member.home, member.key.clone(), &phone())
        .await
        .unwrap();

    home.clock.back(86_400);
    let why = tokio::time::timeout(Duration::from_secs(5), guest_conn.closed())
        .await
        .unwrap();
    assert_eq!(why, ConnectError::NotPaired);
    let names: Vec<String> = home
        .host
        .phones()
        .await
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names, ["Hall phone"]);
    // The member's connection is untouched.
    let (mut send, _recv) = member_conn.open_stream().await.unwrap();
    send.write_all(b"still here").await.unwrap();

    // The clock is right again: the guest has its remaining days.
    home.clock.set_right(86_400);
    while home.event().await != LinkEvent::PhonesChanged {}
    for _ in 0..50 {
        if home.host.phones().await.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(home.host.phones().await.len(), 2);
    client::connect(&guest.home, guest.key, &phone())
        .await
        .unwrap()
        .close()
        .await;
    home.stop().await;
}

/// Setting the wall clock back while "Add a phone" is on screen must not
/// keep a code alive or the window open (they also run on time that only
/// moves forward).
#[tokio::test]
async fn the_window_keeps_time_when_the_wall_clock_is_set_back() {
    let mut home = start().await;
    let first = home.open(PhoneRole::Member).await;
    home.clock.back(7_200);
    assert_eq!(home.host.window().await.unwrap().link, first);

    home.clock.forward(30);
    let ticket = home.host.window().await.unwrap();
    assert_ne!(ticket.link, first, "rotated on time");
    // The panel is told times by the clock people see now.
    assert!(ticket.rotates_at > home.clock.now());
    assert!(
        ticket.closes_at
            <= home
                .clock
                .now()
                .checked_add(SignedDuration::from_secs(570))
                .unwrap()
    );

    home.clock.forward(60);
    let err = client::pair(&first, "Too late", &phone())
        .await
        .unwrap_err();
    assert_eq!(err, PairError::Refused);

    home.clock.forward(510);
    assert_eq!(home.event().await, LinkEvent::WindowClosed);
    assert!(home.host.window().await.is_none());
    home.stop().await;
}

/// The close code the home sends when a pairing request is unusable.
const BAD_REQUEST: u64 = 5;

async fn raw_pair_connection(home: &Home) -> (iroh::Endpoint, iroh::endpoint::Connection) {
    let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
        .relay_mode(iroh::RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap();
    let addr = iroh::EndpointAddr::from_parts(
        home.host.id(),
        home.host
            .local_addrs()
            .into_iter()
            .map(iroh::TransportAddr::Ip),
    );
    let conn = endpoint.connect(addr, vesta_link::ALPN_PAIR).await.unwrap();
    (endpoint, conn)
}

async fn close_code(conn: &iroh::endpoint::Connection) -> u64 {
    let reason = tokio::time::timeout(Duration::from_secs(5), conn.closed())
        .await
        .expect("the home hangs up on its own");
    match reason {
        iroh::endpoint::ConnectionError::ApplicationClosed(frame) => frame.error_code.into_inner(),
        other => panic!("unexpected close: {other:?}"),
    }
}

/// A peer that connects and then says nothing, or starts a request and
/// never finishes it, is dropped after `pair_timeout` and changes nothing.
#[tokio::test]
async fn a_silent_peer_is_dropped() {
    let home = start().await;
    let link = home.open(PhoneRole::Member).await;

    let (endpoint, conn) = raw_pair_connection(&home).await;
    assert_eq!(close_code(&conn).await, BAD_REQUEST);
    endpoint.close().await;

    let (endpoint, conn) = raw_pair_connection(&home).await;
    let (mut send, _recv) = conn.open_bi().await.unwrap();
    send.write_all(b"abc").await.unwrap(); // never finished
    assert_eq!(close_code(&conn).await, BAD_REQUEST);
    endpoint.close().await;

    assert!(home.host.phones().await.is_empty());
    assert_eq!(
        home.host.window().await.unwrap().link,
        link,
        "code untouched"
    );
    client::pair(&link, "Hall phone", &phone()).await.unwrap();
    home.stop().await;
}

/// A request longer than the protocol allows is refused without being
/// read to its end, and a request that is too short is not a request.
#[tokio::test]
async fn an_oversized_or_truncated_request_is_refused() {
    let home = start().await;
    let link = home.open(PhoneRole::Member).await;
    let secret_and_too_much = vec![0x41u8; 64 * 1024];
    let too_short = vec![0x41u8; 15];
    for request in [secret_and_too_much, too_short] {
        let (endpoint, conn) = raw_pair_connection(&home).await;
        let (mut send, _recv) = conn.open_bi().await.unwrap();
        // The home may stop reading before everything is sent.
        let _ = send.write_all(&request).await;
        let _ = send.finish();
        assert_eq!(close_code(&conn).await, BAD_REQUEST);
        endpoint.close().await;
    }
    assert!(home.host.phones().await.is_empty());
    assert_eq!(
        home.host.window().await.unwrap().link,
        link,
        "code untouched"
    );
    home.stop().await;
}

/// `pairing.md`: pairing only on the home network. The phone does not
/// even dial an address that is not a home-network one, and the home
/// never puts one in the code.
#[tokio::test]
async fn pairing_is_only_tried_at_home_network_addresses() {
    let home = start().await;
    home.open(PhoneRole::Member).await;
    for addr in home.host.local_addrs() {
        assert!(vesta_link::is_home_network(addr.ip()), "{addr}");
    }
    let secret = PairingPayload::from_link(&home.host.window().await.unwrap().link)
        .unwrap()
        .secret;
    // The right home and the right code, but reached "from outside".
    let outside = PairingPayload {
        hub: home.host.id(),
        secret,
        addrs: vec![
            "203.0.113.5:4433".parse().unwrap(),
            "[2001:db8::5]:4433".parse().unwrap(),
        ],
    }
    .to_link("pair.usevesta.com")
    .unwrap();
    let err = client::pair(&outside, "Far away", &phone())
        .await
        .unwrap_err();
    assert_eq!(err, PairError::NotDirect);
    assert!(home.host.phones().await.is_empty());
    home.stop().await;
}

/// Scanning a code never takes rights away from a phone of this home, and
/// a change of role ends the connections made under the old one.
#[tokio::test]
async fn pairing_again_never_demotes_and_a_new_role_drops_old_connections() {
    let home = start().await;
    let link = home.open(PhoneRole::Member).await;
    let joined = client::pair(&link, "Hall phone", &phone()).await.unwrap();
    let id = home.host.phones().await.remove(0).id;
    let conn = client::connect(&joined.home, joined.key.clone(), &phone())
        .await
        .unwrap();

    // The same phone (same key) scans a guest's code: refused, still a
    // member, and the code is left for the guest it was meant for.
    let until = home
        .clock
        .now()
        .checked_add(SignedDuration::from_secs(3_600))
        .unwrap();
    let guest_link = home
        .host
        .open_window(PairingGrant {
            role: PhoneRole::Guest,
            guest_until: Some(until),
        })
        .await
        .unwrap()
        .link;
    let err = pair_with_key(&home, &guest_link, &joined.key).await;
    assert_eq!(err, Some("refused"));
    assert_eq!(home.host.phone(&id).unwrap().role, PhoneRole::Member);
    assert_eq!(home.host.window().await.unwrap().link, guest_link);
    client::pair(&guest_link, "Visitor", &phone())
        .await
        .unwrap();

    // It scans an admin's code: same phone, new role, old connection gone.
    let admin_link = home.open(PhoneRole::Admin).await;
    assert_eq!(pair_with_key(&home, &admin_link, &joined.key).await, None);
    let phone_now = home.host.phone(&id).unwrap();
    assert_eq!(phone_now.role, PhoneRole::Admin);
    assert_eq!(phone_now.name, "Hall phone");
    let why = tokio::time::timeout(Duration::from_secs(5), conn.closed())
        .await
        .unwrap();
    assert_eq!(why, ConnectError::NotPaired);
    client::connect(&joined.home, joined.key, &phone())
        .await
        .unwrap()
        .close()
        .await;
    home.stop().await;
}

/// Sends a pairing request with an existing key (the client API always
/// makes a new one). `None`: paired; otherwise the home's `result`.
async fn pair_with_key(
    home: &Home,
    link: &str,
    key: &vesta_link::SecretKey,
) -> Option<&'static str> {
    let payload = PairingPayload::from_link(link).unwrap();
    let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
        .secret_key(key.clone())
        .relay_mode(iroh::RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap();
    let addr = iroh::EndpointAddr::from_parts(
        home.host.id(),
        payload.addrs.iter().copied().map(iroh::TransportAddr::Ip),
    );
    let conn = endpoint.connect(addr, vesta_link::ALPN_PAIR).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    // secret (16 bytes) ‖ name: the secret is the tail of the fixed part
    // of the payload (version 1 ‖ key 32 ‖ secret 16).
    send.write_all(&payload.to_bytes()[33..49]).await.unwrap();
    send.write_all(b"Hall phone").await.unwrap();
    send.finish().unwrap();
    let answer = recv.read_to_end(4096).await.unwrap();
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    endpoint.close().await;
    match answer["result"].as_str().unwrap() {
        "paired" => None,
        "refused" => Some("refused"),
        "already_used" => Some("already_used"),
        other => panic!("unexpected answer {other}"),
    }
}

fn forged_link(home: &Home) -> String {
    PairingPayload {
        hub: home.host.id(),
        secret: PairingSecret::generate().unwrap(),
        addrs: home.host.local_addrs(),
    }
    .to_link("pair.usevesta.com")
    .unwrap()
}

#[tokio::test]
async fn the_home_keeps_its_identity_and_phones_across_restarts() {
    let home = start().await;
    let link = home.open(PhoneRole::Member).await;
    let joined = client::pair(&link, "Hall phone", &phone()).await.unwrap();
    let id = home.host.id();
    let phones = home.host.phones().await;
    let (dir, clock) = (home.dir.clone(), home.clock.clone());
    home.host.shutdown().await;
    drop(home);

    let home = start_in(dir, clock).await;
    assert_eq!(home.host.id(), id);
    // A second hub on the same directory would overwrite this one's list.
    let mut options = LinkOptions::new(&home.dir, "Second hub");
    options.bind = Some(loopback());
    assert!(matches!(
        LinkHost::start(options).await,
        Err(vesta_link::LinkHostError::Store(
            vesta_link::store::StoreError::InUse
        ))
    ));
    assert_eq!(home.host.phones().await, phones);
    // Pairing secrets live in memory only: no window after a restart.
    assert!(home.host.window().await.is_none());
    // The address hints are stale (new port), the key still opens the door.
    let mut known = joined.home.clone();
    known.addrs = home.host.local_addrs();
    let conn = client::connect(&known, joined.key, &phone()).await.unwrap();
    conn.close().await;
    home.stop().await;
}

/// Stands in for the Android Keystore's key (`KeySeal.kt`): seals with a
/// pad and a check byte; `gone` is the keystore's key lost.
struct TestKeystore {
    pad: u8,
    gone: bool,
}

impl vesta_link::seal::KeySealer for TestKeystore {
    fn seal(&self, key: &[u8; 32]) -> Result<Vec<u8>, vesta_link::seal::KeyStoreError> {
        let mut sealed: Vec<u8> = key.iter().map(|b| b ^ self.pad).collect();
        sealed.push(self.pad);
        Ok(sealed)
    }
    fn open(&self, sealed: &[u8]) -> Result<[u8; 32], vesta_link::seal::KeyStoreError> {
        match sealed.split_last() {
            Some((check, body)) if !self.gone && *check == self.pad && body.len() == 32 => {
                let mut key = [0u8; 32];
                for (out, b) in key.iter_mut().zip(body) {
                    *out = b ^ self.pad;
                }
                Ok(key)
            }
            _ => Err(vesta_link::seal::KeyStoreError::Damaged),
        }
    }
}

fn sealed_options(dir: &std::path::Path, clock: &Arc<TestClock>, gone: bool) -> LinkOptions {
    let mut options = LinkOptions::new(dir, "Test home");
    options.bind = Some(loopback());
    options.clock = clock.clone();
    options.sealer = Some(Arc::new(TestKeystore { pad: 0x5a, gone }));
    options
}

/// The wall tablet after the update that seals its key (`pairing.md`,
/// "Identities"): a home made by an earlier version, with a phone, comes
/// back with the same identity, its key sealed and no plain copy left, and
/// the phone connects without being added again.
#[tokio::test]
async fn a_home_from_before_sealing_keeps_its_identity_and_its_phones() {
    let home = start().await;
    let link = home.open(PhoneRole::Member).await;
    let joined = client::pair(&link, "Hall phone", &phone()).await.unwrap();
    let id = home.host.id();
    let (dir, clock) = (home.dir.clone(), home.clock.clone());
    assert!(dir.join(vesta_link::store::IDENTITY_FILE).exists());
    home.host.shutdown().await;
    drop(home);

    let host = LinkHost::start(sealed_options(&dir, &clock, false))
        .await
        .unwrap();
    assert_eq!(host.id(), id);
    assert!(!dir.join(vesta_link::store::IDENTITY_FILE).exists());
    assert!(dir.join(vesta_link::store::IDENTITY_SEALED_FILE).exists());
    let mut known = joined.home.clone();
    known.addrs = host.local_addrs();
    let conn = client::connect(&known, joined.key, &phone()).await.unwrap();
    conn.close().await;
    host.shutdown().await;

    // Started again: the sealed key alone is the same home.
    let host = LinkHost::start(sealed_options(&dir, &clock, false))
        .await
        .unwrap();
    assert_eq!(host.id(), id);
    host.shutdown().await;
}

/// The keystore's key is gone: the link does not start, and no new home is
/// made over the old one (the sealed key and the phones stay as they were).
#[tokio::test]
async fn a_sealed_key_that_cannot_be_opened_never_becomes_a_new_home() {
    let clock = TestClock::new();
    let dir = temp_dir();
    let host = LinkHost::start(sealed_options(&dir, &clock, false))
        .await
        .unwrap();
    let link = host
        .open_window(grant(PhoneRole::Member))
        .await
        .unwrap()
        .link;
    client::pair(&link, "Hall phone", &phone()).await.unwrap();
    host.shutdown().await;
    drop(host);
    let sealed = std::fs::read(dir.join(vesta_link::store::IDENTITY_SEALED_FILE)).unwrap();
    let phones = std::fs::read(dir.join(vesta_link::store::CLIENTS_FILE)).unwrap();

    assert!(matches!(
        LinkHost::start(sealed_options(&dir, &clock, true)).await,
        Err(vesta_link::LinkHostError::Store(
            vesta_link::store::StoreError::SealedKeyGone
        ))
    ));
    assert_eq!(
        std::fs::read(dir.join(vesta_link::store::IDENTITY_SEALED_FILE)).unwrap(),
        sealed
    );
    assert_eq!(
        std::fs::read(dir.join(vesta_link::store::CLIENTS_FILE)).unwrap(),
        phones
    );
    assert!(!dir.join(vesta_link::store::IDENTITY_FILE).exists());
}

/// `pairing.md`, "Window rules": requests are never accepted as QUIC early
/// data.
///
/// What this test does: it reads every `.rs` file under `src/`
/// (recursively) and fails if the text of iroh's call that turns a
/// connection in progress into an early-data one appears anywhere, in the
/// hub's or the phone's code.
///
/// What that proves: this crate cannot hand a connection to a request
/// handler before the handshake has finished, because the only other way
/// to obtain one is to await the handshake (`host::handshake`).
///
/// What it does **not** prove: it is a text search, not a network test.
/// It does not replay a captured first flight against the hub, it would
/// miss the call if it were made through a renamed import or from another
/// crate, and it says nothing about iroh's own behaviour (iroh allows
/// early data at the TLS layer; see "Implementation status" in
/// `pairing.md`).
#[test]
fn early_data_is_never_taken() {
    fn sources(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }
    let needle = ["into", "0rtt"].join("_");
    let mut files = Vec::new();
    sources(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    assert!(files.len() >= 7, "the sources were found");
    // The relay tests' phones take early data on their *outgoing*
    // connections: to try a 0-RTT pairing from outside, and to show that
    // the phone's own endpoints never can. The home and its doors never do.
    let phone_side_tests = ["gate_tests.rs", "invite_tests.rs"].map(|file| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("host")
            .join(file)
    });
    for path in files {
        if phone_side_tests.contains(&path) {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains(&needle),
            "{} takes early data",
            path.display()
        );
    }
}

/// The configuration the Hub really uses: every interface, any port. The
/// link must carry addresses a phone can dial (never `0.0.0.0`), and
/// pairing must work through them.
#[tokio::test]
async fn the_default_endpoint_offers_dialable_addresses() {
    let dir = temp_dir();
    let host = LinkHost::start(LinkOptions::new(&dir, "Test home"))
        .await
        .unwrap();
    // Interface addresses are learned a moment after binding.
    let mut addrs = Vec::new();
    for _ in 0..50 {
        addrs = host.local_addrs();
        if !addrs.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!addrs.is_empty(), "no address hints for the pairing link");
    for addr in &addrs {
        assert!(vesta_link::is_home_network(addr.ip()), "{addr}");
        assert_ne!(addr.port(), 0);
    }

    let link = host
        .open_window(grant(PhoneRole::Member))
        .await
        .unwrap()
        .link;
    let payload = PairingPayload::from_link(&link).unwrap();
    assert!(!payload.addrs.is_empty());
    let joined = client::pair(&link, "Hall phone", &ClientOptions::default())
        .await
        .unwrap();
    assert_eq!(joined.home.home_name, "Test home");
    host.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

/// A home of an older version answers without the lookup secret: this
/// phone refuses to join it, with the error that says "the home answered
/// something this version does not understand", instead of joining a home
/// it could never find again by name.
#[tokio::test]
async fn an_older_home_without_a_lookup_secret_is_refused_clearly() {
    let older = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
        .secret_key(vesta_link::SecretKey::generate())
        .relay_mode(iroh::RelayMode::Disabled)
        .alpns(vec![vesta_link::ALPN_PAIR.to_vec()])
        .clear_ip_transports()
        .bind_addr(loopback())
        .unwrap()
        .bind()
        .await
        .unwrap();
    let addr = older
        .bound_sockets()
        .into_iter()
        .find(|addr| addr.port() != 0)
        .unwrap();
    let answering = older.clone();
    tokio::spawn(async move {
        let conn = answering.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        recv.read_to_end(4096).await.unwrap();
        let answer = br#"{"result":"paired","home_id":"h","home_name":"Home","role":"member"}"#;
        send.write_all(answer).await.unwrap();
        send.finish().unwrap();
        conn.closed().await;
    });
    let link = PairingPayload {
        hub: older.id(),
        secret: PairingSecret::generate().unwrap(),
        addrs: vec![addr],
    }
    .to_link("pair.usevesta.com")
    .unwrap();
    let err = client::pair(&link, "Hall phone", &phone())
        .await
        .unwrap_err();
    assert_eq!(err, PairError::Protocol);
    older.close().await;
}
