//! An invitation on the phone, end to end without a device: a real home
//! (`vesta-link`'s `LinkHost`) whose doors and endpoint for away are on
//! iroh's relay for tests (loopback, `vesta_link::testing`), the real proxy,
//! the real list of homes and this machine's file key store. Nothing is
//! sent to anyone's relays.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use vesta_core::pairing::{PhoneLink, PhoneRole};
use vesta_link::away::RelayList;
use vesta_link::client::{ClientOptions, FileKeyStore};
use vesta_link::homes::Homes;
use vesta_link::proxy::{PhoneProxy, ProxyOptions, Retry, UiFiles};
use vesta_link::{Clock, Invite, Inviter, LetInOutcome, LinkHost, LinkOptions, MadeInvitation};

use super::state::{
    Arrival, Camera, HomeLink, InvitationStep, JoinOutcome, JoinStatus, PhoneState,
};
use super::{Phone, Settings};

fn temp_dir(name: &str) -> PathBuf {
    let suffix: String = vesta_link::SecretKey::generate().public().as_bytes()[..6]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dir = std::env::temp_dir().join(format!("vesta-app-invite-{name}-{suffix}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn loopback() -> std::net::SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

/// The relay for tests, for every endpoint of this process.
fn relays() -> RelayList {
    vesta_link::testing::relay()
}

/// A wall clock the test moves (the home's), and a monotonic one with it.
struct TestClock(Mutex<(vesta_core::Timestamp, Duration)>);

impl TestClock {
    fn advance(&self, by: Duration) {
        let mut now = self.0.lock().unwrap();
        now.0 = now.0.checked_add(by).unwrap();
        now.1 += by;
    }
}

impl Clock for TestClock {
    fn now(&self) -> vesta_core::Timestamp {
        self.0.lock().unwrap().0
    }

    fn monotonic(&self) -> Duration {
        self.0.lock().unwrap().1
    }
}

/// A home that can be reached away from home through the relay for tests,
/// whose doors use it.
struct TestHome {
    host: LinkHost,
    dir: PathBuf,
    clock: Arc<TestClock>,
}

impl TestHome {
    async fn start() -> Self {
        let dir = temp_dir("home");
        let clock = Arc::new(TestClock(Mutex::new((
            vesta_core::Timestamp::now(),
            Duration::from_secs(1),
        ))));
        let mut options = LinkOptions::new(&dir, "Casa");
        options.bind = Some(loopback());
        options.pair_timeout = Duration::from_secs(1);
        options.away = Some(relays());
        options.clock = clock.clone();
        let host = LinkHost::start(options).await.unwrap();
        Self { host, dir, clock }
    }

    async fn invite(&self, role: PhoneRole) -> MadeInvitation {
        self.host
            .invite(Invite {
                name: "Sam".to_owned(),
                role,
                guest_until: (role == PhoneRole::Guest).then(|| {
                    self.clock
                        .now()
                        .checked_add(jiff::SignedDuration::from_hours(48))
                        .unwrap()
                }),
                by: Inviter::Panel,
            })
            .await
            .unwrap()
    }

    async fn stop(self) {
        self.host.shutdown().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct TestPhone {
    phone: Arc<Phone>,
    dir: PathBuf,
}

impl TestPhone {
    async fn start() -> Self {
        let dir = temp_dir("phone");
        let homes = Arc::new(Homes::open(&dir, FileKeyStore::new(dir.join("keys"))).unwrap());
        let mut ui = UiFiles::new();
        ui.insert("index.html", "<!doctype html><title>VESTA</title>");
        let mut options = ProxyOptions::new(Arc::new(ui));
        options.client = ClientOptions {
            bind: Some(loopback()),
        };
        options.connect_timeout = Duration::from_secs(2);
        options.retry = Retry {
            first: Duration::from_millis(100),
            max: Duration::from_millis(400),
            min_gap: Duration::from_millis(50),
        };
        let proxy = PhoneProxy::start(options, homes).await.unwrap();
        let phone = Phone::new(
            proxy,
            Settings {
                name: "Test phone".to_owned(),
                client: ClientOptions {
                    bind: Some(loopback()),
                },
                camera: Camera::App,
                dev_join: false,
            },
        );
        drop(phone.follow());
        Self { phone, dir }
    }

    fn reached(&self) -> usize {
        self.phone.invitations.reached.load(Ordering::SeqCst)
    }

    fn homes_file(&self) -> String {
        std::fs::read_to_string(self.dir.join("homes.json")).unwrap_or_default()
    }

    async fn stop(self) {
        self.phone.proxy().shutdown().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The step of invitation `id` in the view (`None`: not there).
fn step(state: &PhoneState, id: &str) -> Option<InvitationStep> {
    state
        .invitations
        .iter()
        .flatten()
        .find(|invitation| invitation.id == id)
        .map(|invitation| invitation.step.clone())
}

/// Waits (as a page on screen does) until the view says `want`, or fails
/// after 20 s.
async fn until(phone: &Phone, want: impl Fn(&PhoneState) -> bool) -> PhoneState {
    let mut state = phone.wait(None, Duration::ZERO).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !want(&state) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the phone never got there: {state:?}"
        );
        state = phone
            .wait(Some(state.version), Duration::from_millis(500))
            .await;
    }
    state
}

fn arrived(arrival: Arrival) -> String {
    match arrival {
        Arrival::Arrived { id } => id,
        other => panic!("did not arrive: {other:?}"),
    }
}

/// "Open", again while the door is not on its relay yet.
async fn open(phone: &Phone, id: &str) -> InvitationStep {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        phone.open_invitation(id).await.unwrap();
        let now = step(&phone.wait(None, Duration::ZERO).await, id).unwrap();
        if now != InvitationStep::Unreachable || tokio::time::Instant::now() > deadline {
            return now;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// "Join", then the number on screen.
async fn join(phone: &Phone, id: &str) -> String {
    phone.join_invitation(id).await.unwrap();
    let state = until(phone, |state| {
        matches!(
            step(state, id),
            Some(InvitationStep::Waiting {
                number: Some(_),
                ..
            })
        )
    })
    .await;
    match step(&state, id) {
        Some(InvitationStep::Waiting {
            number: Some(number),
            home,
            unreachable: false,
        }) => {
            assert_eq!(home, "Casa");
            number
        }
        other => panic!("not waiting: {other:?}"),
    }
}

/// Every log line of the process's thread, at every level.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Self;
    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

/// The whole story: arrived (nothing sent), "Open", "Join", the number
/// typed at the home, let in, the home kept, and then the home as usual
/// through its relay. Nothing of the invitation is logged at any level or
/// kept on the phone but what the design keeps.
#[tokio::test]
async fn joined_after_the_number_and_then_the_home_as_usual() {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(captured.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let home = TestHome::start().await;
    let phone = TestPhone::start().await;
    // Other tests' threads with no subscriber: every log line counts here too.
    tracing::callsite::rebuild_interest_cache();

    let made = home.invite(PhoneRole::Member).await;
    // From the system (Android's intent, a development build's terminal):
    // only read.
    phone.phone.receive(made.link.clone()).await;
    let state = phone.phone.wait(None, Duration::ZERO).await;
    let invitations = state.invitations.unwrap_or_default();
    assert_eq!(invitations.len(), 1);
    assert_eq!(invitations[0].step, InvitationStep::Arrived);
    assert_eq!(state.join, JoinStatus::Idle, "not a join with a code");
    let id = invitations[0].id.clone();
    // The same link again, from the person: the same invitation.
    assert_eq!(
        phone.phone.arrive(&made.link),
        Arrival::Arrived { id: id.clone() }
    );
    // Nothing goes out before "Open", however long the page is on screen.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let _ = phone.phone.wait(None, Duration::ZERO).await;
    assert_eq!(phone.reached(), 0, "nothing is sent before \"Open\"");
    assert!(
        !phone.homes_file().contains("invitations\": ["),
        "nothing is kept before \"Join\""
    );

    assert_eq!(
        open(&phone.phone, &id).await,
        InvitationStep::Offer {
            home: "Casa".to_owned(),
            role: PhoneRole::Member,
            guest_until: None,
        }
    );
    assert!(phone.reached() >= 1);
    let number = join(&phone.phone, &id).await;
    assert_eq!(number.len(), 7, "read out as \"481 273\"");

    // Kept without the secret: the claim, its door and its relays.
    let file = phone.homes_file();
    assert!(file.contains("\"invitations\""));
    for secret in vesta_link::testing::secret_forms(&made.link) {
        assert!(!file.contains(&secret), "the secret is kept");
    }
    let fragment = made.link.split_once('#').unwrap().1;
    assert!(!file.contains(fragment));

    // A wrong number typed at the home: the phone keeps waiting.
    let wrong = if number == "000 000" {
        "000001"
    } else {
        "000000"
    };
    assert!(matches!(
        home.host.let_in(&made.id, wrong).unwrap(),
        LetInOutcome::WrongNumber { tries_left: 2 }
    ));
    // The right one, as an admin types it from what was read out.
    assert!(matches!(
        home.host.let_in(&made.id, &number).unwrap(),
        LetInOutcome::LetIn(_)
    ));
    let state = until(&phone.phone, |state| {
        matches!(step(state, &id), Some(InvitationStep::LetIn { .. }))
    })
    .await;
    let Some(InvitationStep::LetIn { home: kept, name }) = step(&state, &id) else {
        unreachable!()
    };
    assert_eq!(name, "Casa");
    assert_eq!(state.homes.len(), 1);
    assert_eq!(state.homes[0].id, kept);
    assert_eq!(state.homes[0].role, PhoneRole::Member);
    let file = phone.homes_file();
    assert!(!file.contains(fragment));
    assert!(
        file.contains("\"invitations\": []") || !file.contains("\"invitations\""),
        "the answer is forgotten once let in"
    );

    // "Show Casa": the home as usual, through its relay.
    phone.phone.show(&kept).await.unwrap();
    until(&phone.phone, |state| state.link == HomeLink::Connected).await;
    phone.phone.dismiss_invitation(&id).await.unwrap();
    assert!(
        phone
            .phone
            .wait(None, Duration::ZERO)
            .await
            .invitations
            .is_none()
    );

    // Opened again from the message afterwards: done with, nothing sent.
    let reached = phone.reached();
    let again = arrived(phone.phone.arrive(&made.link));
    assert_eq!(
        step(&phone.phone.wait(None, Duration::ZERO).await, &again),
        Some(InvitationStep::Spent)
    );
    assert_eq!(phone.reached(), reached);

    phone.stop().await;
    home.stop().await;

    let logged = String::from_utf8_lossy(&captured.0.lock().unwrap()).into_owned();
    assert!(logged.len() > 1000, "the log was captured");
    assert!(!logged.contains(fragment), "the link was logged");
    for secret in vesta_link::testing::secret_forms(&made.link) {
        assert!(!logged.contains(&secret), "the secret was logged");
    }
    let digits: String = number.chars().filter(char::is_ascii_digit).collect();
    assert!(!logged.contains(&number), "the number was logged");
    assert!(!logged.contains(&digits), "the number was logged");
}

/// Every other ending, in the page's words, each forgetting the
/// invitation and its key.
#[tokio::test]
async fn every_way_an_invitation_ends() {
    let home = TestHome::start().await;

    // Refused by an admin.
    let phone = TestPhone::start().await;
    let made = home.invite(PhoneRole::Member).await;
    let id = arrived(phone.phone.arrive(&made.link));
    assert!(matches!(
        open(&phone.phone, &id).await,
        InvitationStep::Offer { .. }
    ));
    join(&phone.phone, &id).await;
    home.host.refuse_invitation(&made.id).unwrap();
    until(&phone.phone, |state| {
        step(state, &id)
            == Some(InvitationStep::NotLetIn {
                home: "Casa".to_owned(),
            })
    })
    .await;
    assert!(phone.phone.proxy().homes().claims().is_empty());
    phone.phone.dismiss_invitation(&id).await.unwrap();

    // Three wrong numbers.
    let made = home.invite(PhoneRole::Guest).await;
    let id = arrived(phone.phone.arrive(&made.link));
    let offer = open(&phone.phone, &id).await;
    assert!(matches!(
        offer,
        InvitationStep::Offer {
            role: PhoneRole::Guest,
            guest_until: Some(_),
            ..
        }
    ));
    let number = join(&phone.phone, &id).await;
    for wrong in ["000001", "000002", "000003"] {
        if number.replace(' ', "") != wrong {
            let _ = home.host.let_in(&made.id, wrong);
        }
    }
    until(&phone.phone, |state| {
        matches!(step(state, &id), Some(InvitationStep::NotLetIn { .. }))
    })
    .await;
    phone.phone.dismiss_invitation(&id).await.unwrap();

    // Its time over while waiting (the home's clock).
    let made = home.invite(PhoneRole::Member).await;
    let id = arrived(phone.phone.arrive(&made.link));
    assert!(matches!(
        open(&phone.phone, &id).await,
        InvitationStep::Offer { .. }
    ));
    join(&phone.phone, &id).await;
    home.clock.advance(Duration::from_secs(49 * 3600));
    until(&phone.phone, |state| {
        matches!(step(state, &id), Some(InvitationStep::Ended { .. }))
    })
    .await;
    phone.phone.dismiss_invitation(&id).await.unwrap();

    // Someone else answered first.
    let first = TestPhone::start().await;
    let made = home.invite(PhoneRole::Member).await;
    let theirs = arrived(first.phone.arrive(&made.link));
    assert!(matches!(
        open(&first.phone, &theirs).await,
        InvitationStep::Offer { .. }
    ));
    let id = arrived(phone.phone.arrive(&made.link));
    let mine = open(&phone.phone, &id).await;
    join(&first.phone, &theirs).await;
    if matches!(mine, InvitationStep::Offer { .. }) {
        phone.phone.join_invitation(&id).await.unwrap();
    }
    let state = until(&phone.phone, |state| {
        step(state, &id) == Some(InvitationStep::Used)
    })
    .await;
    assert!(state.homes.is_empty());
    assert!(phone.phone.proxy().homes().claims().is_empty());
    home.host.cancel_invitation(&made.id).unwrap();
    first.stop().await;

    // A link this phone cannot read, or that is not an invitation.
    let made = home.invite(PhoneRole::Member).await;
    let damaged = format!("{}AAAA", &made.link[..made.link.len() - 8]);
    assert_eq!(phone.phone.arrive(&damaged), Arrival::Damaged);
    let mut newer = made.link.clone();
    let at = newer.find('#').unwrap() + 1;
    newer.replace_range(at..at + 2, "Aw");
    assert_eq!(phone.phone.arrive(&newer), Arrival::Outdated);
    assert_eq!(phone.phone.arrive("hello"), Arrival::NotVesta);
    let code = home
        .host
        .open_window(vesta_core::pairing::PairingGrant {
            role: PhoneRole::Member,
            guest_until: None,
        })
        .await
        .unwrap()
        .link;
    assert_eq!(phone.phone.arrive(&code), Arrival::Code);

    // "Not now" after "Join" never reached the door: the key goes, and the
    // same link can be answered later.
    home.host.close_window().await;
    let id = arrived(phone.phone.arrive(&made.link));
    assert!(matches!(
        open(&phone.phone, &id).await,
        InvitationStep::Offer { .. }
    ));
    phone.phone.dismiss_invitation(&id).await.unwrap();
    assert!(
        !phone
            .phone
            .proxy()
            .homes()
            .opened_before(&door_of(&made.link))
    );
    let id = arrived(phone.phone.arrive(&made.link));
    assert_eq!(
        step(&phone.phone.wait(None, Duration::ZERO).await, &id),
        Some(InvitationStep::Arrived)
    );
    phone.phone.dismiss_invitation(&id).await.unwrap();
    home.host.cancel_invitation(&made.id).unwrap();

    // A phone that already uses the home, from its code: told so.
    let link = home
        .host
        .open_window(vesta_core::pairing::PairingGrant {
            role: PhoneRole::Member,
            guest_until: None,
        })
        .await
        .unwrap()
        .link;
    assert!(matches!(
        phone.phone.join(link).await,
        JoinOutcome::Joined { .. }
    ));
    home.host.close_window().await;
    let made = home.invite(PhoneRole::Member).await;
    let id = arrived(phone.phone.arrive(&made.link));
    assert_eq!(
        open(&phone.phone, &id).await,
        InvitationStep::AlreadyHere {
            home: "Casa".to_owned()
        }
    );

    phone.stop().await;
    home.stop().await;
}

fn door_of(link: &str) -> vesta_link::EndpointId {
    vesta_link::client::invitation::Invitation::read(link)
        .unwrap()
        .door()
}
