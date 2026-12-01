//! The phone without a device: a real home on loopback (`vesta-link`'s
//! `LinkHost`, which answers pairing and refuses unknown keys), the real
//! proxy and the real list of homes, with this machine's file key store.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use vesta_core::pairing::PhoneLink;
use vesta_core::pairing::{PairingGrant, PhoneRole};
use vesta_link::client::{ClientOptions, FileKeyStore, KeyStore, KeyStoreError};
use vesta_link::homes::Homes;
use vesta_link::proxy::{PhoneProxy, ProxyOptions, Retry, UiFiles};
use vesta_link::{EndpointId, SecretKey};
use vesta_link::{LinkHost, LinkOptions};

use vesta_core::account::{RadioError, RadioFilter};
use vesta_link::radio::{Heard, Radio, RadioLink};

use super::radio::RadioLend;
use super::scan::{CodeReader, Read, SystemReader};
use super::state::{Camera, CameraAccess, HomeLink, JoinOutcome, JoinStatus, PhoneState, Scan};
use super::{Phone, PhoneError, Settings};

fn temp_dir(name: &str) -> PathBuf {
    let key = vesta_link::SecretKey::generate();
    let suffix: String = key.public().as_bytes()[..6]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dir = std::env::temp_dir().join(format!("vesta-app-phone-{name}-{suffix}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn loopback() -> std::net::SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

struct TestHome {
    host: LinkHost,
    dir: PathBuf,
}

impl TestHome {
    async fn start(name: &str) -> Self {
        let dir = temp_dir("home");
        let mut options = LinkOptions::new(&dir, name);
        options.bind = Some(loopback());
        options.pair_timeout = Duration::from_secs(1);
        let host = LinkHost::start(options).await.unwrap();
        Self { host, dir }
    }

    async fn code(&self, role: PhoneRole) -> String {
        self.host
            .open_window(PairingGrant {
                role,
                // Guests need an end time.
                guest_until: (role == PhoneRole::Guest).then(|| {
                    jiff::Timestamp::now()
                        .checked_add(jiff::SignedDuration::from_hours(1))
                        .unwrap()
                }),
            })
            .await
            .unwrap()
            .link
    }

    async fn stop(self) {
        self.host.shutdown().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn phone(dir: &std::path::Path) -> Arc<Phone> {
    phone_with(dir, FileKeyStore::new(dir.join("keys"))).await
}

async fn phone_with(dir: &std::path::Path, keys: impl KeyStore + 'static) -> Arc<Phone> {
    let homes = Arc::new(Homes::open(dir, keys).unwrap());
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
    phone
}

/// Waits until the view says `want`, or fails after 10 s.
async fn until(phone: &Phone, want: impl Fn(&PhoneState) -> bool) -> PhoneState {
    let mut state = phone.state();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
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

fn joined_home(outcome: &JoinOutcome) -> String {
    match outcome {
        JoinOutcome::Joined { home, .. } => home.clone(),
        other => panic!("not joined: {other:?}"),
    }
}

#[tokio::test]
async fn joining_with_the_code_and_every_way_it_can_fail() {
    let home = TestHome::start("Casa").await;
    let dir = temp_dir("phone");
    let phone = phone(&dir).await;

    let start = phone.state();
    assert!(start.homes.is_empty());
    assert_eq!(start.showing, None);
    assert_eq!(start.link, HomeLink::NoHome);
    assert_eq!(start.join, JoinStatus::Idle);
    assert_eq!(start.camera, Camera::App);

    // Not a VESTA code at all.
    assert_eq!(
        phone.join("https://example.com/menu".to_owned()).await,
        JoinOutcome::NotVesta
    );
    assert!(matches!(
        phone.state().join,
        JoinStatus::Done {
            outcome: JoinOutcome::NotVesta
        }
    ));
    phone.dismiss();
    assert_eq!(phone.state().join, JoinStatus::Idle);

    // The code on screen, on a host that is not the pairing domain: not
    // VESTA's, refused before anything is read from it or sent (the same
    // code joins below).
    let code = home.code(PhoneRole::Member).await;
    let elsewhere = code.replacen(vesta_link::PAIRING_DOMAIN, "pair.example.org", 1);
    assert_ne!(elsewhere, code);
    assert_eq!(phone.join(elsewhere).await, JoinOutcome::NotVesta);
    phone.dismiss();
    assert!(home.host.phones().await.is_empty());

    // The code on screen: "Casa is ready".
    let outcome = phone.join(code.clone()).await;
    assert!(matches!(&outcome, JoinOutcome::Joined { name, .. } if name == "Casa"));
    let id = joined_home(&outcome);
    let state = phone.state();
    assert_eq!(state.homes.len(), 1);
    assert_eq!(state.homes[0].id, id);
    assert_eq!(state.homes[0].role, PhoneRole::Member);
    assert_eq!(
        state.join,
        JoinStatus::Done {
            outcome: outcome.clone()
        }
    );
    // Not on screen until the person says so.
    assert_eq!(state.showing, None);

    // The same code again (a photo of it): "Someone else used this code".
    assert_eq!(phone.join(code).await, JoinOutcome::CodeUsed);

    // "Add a phone" closed on the wall panel: the code is gone.
    let old = home.code(PhoneRole::Member).await;
    home.host.close_window().await;
    assert_eq!(phone.join(old).await, JoinOutcome::CodeGone);

    // Showing it: the proxy connects to the home with this phone's key.
    phone.show(&id).await.unwrap();
    let state = until(&phone, |state| state.link == HomeLink::Connected).await;
    assert_eq!(state.showing.as_deref(), Some(id.as_str()));
    assert_eq!(state.join, JoinStatus::Idle);

    // The home goes away: the phone keeps trying, quietly.
    home.stop().await;
    until(
        &phone,
        |state| matches!(state.link, HomeLink::Unreachable { attempts } if attempts >= 1),
    )
    .await;

    // A code for a home that is not on this network.
    let away = TestHome::start("Pueblo").await;
    let code = away.code(PhoneRole::Guest).await;
    away.stop().await;
    let started = std::time::Instant::now();
    assert_eq!(phone.join(code).await, JoinOutcome::NotAtHome);
    assert!(started.elapsed() < Duration::from_secs(30));

    drop(phone);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn switching_and_removing_homes() {
    let casa = TestHome::start("Casa").await;
    let pueblo = TestHome::start("Pueblo").await;
    let dir = temp_dir("phone");
    let phone = phone(&dir).await;

    let a = joined_home(&phone.join(casa.code(PhoneRole::Admin).await).await);
    let b = joined_home(&phone.join(pueblo.code(PhoneRole::Guest).await).await);
    assert_ne!(a, b);
    let names: Vec<String> = phone.state().homes.into_iter().map(|h| h.name).collect();
    assert_eq!(names, ["Casa", "Pueblo"]);

    phone.show(&a).await.unwrap();
    until(&phone, |s| {
        s.showing.as_deref() == Some(a.as_str()) && s.link == HomeLink::Connected
    })
    .await;
    phone.show(&b).await.unwrap();
    until(&phone, |s| {
        s.showing.as_deref() == Some(b.as_str()) && s.link == HomeLink::Connected
    })
    .await;
    assert_eq!(
        phone.show("0000000000000000").await,
        Err(PhoneError::NotFound)
    );

    // Removing the home on screen shows the other one.
    assert!(phone.remove(&b).await.unwrap());
    let state = until(&phone, |s| s.link == HomeLink::Connected).await;
    assert_eq!(state.homes.len(), 1);
    assert_eq!(state.showing.as_deref(), Some(a.as_str()));
    // Its key went with it.
    let keys = std::fs::read_dir(dir.join("keys")).unwrap().count();
    assert_eq!(keys, 1);

    // The last one: nothing on screen.
    assert!(!phone.remove(&a).await.unwrap());
    let state = until(&phone, |s| s.link == HomeLink::NoHome).await;
    assert!(state.homes.is_empty());
    assert_eq!(state.showing, None);
    assert_eq!(phone.remove(&a).await, Err(PhoneError::NotFound));

    // The view only moves when something changed, and waiting answers
    // after the timeout anyway.
    let now = phone.state();
    let later = phone
        .wait(Some(now.version), Duration::from_millis(50))
        .await;
    assert_eq!(later, now);
    let at_once = phone.wait(None, Duration::from_secs(60)).await;
    assert_eq!(at_once, now);

    casa.stop().await;
    pueblo.stop().await;
    drop(phone);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_removed_phone_hears_it() {
    let home = TestHome::start("Casa").await;
    let dir = temp_dir("phone");
    let phone = phone(&dir).await;
    let id = joined_home(&phone.join(home.code(PhoneRole::Member).await).await);
    phone.show(&id).await.unwrap();
    until(&phone, |s| s.link == HomeLink::Connected).await;

    for listed in home.host.phones().await {
        home.host.remove_phone(&listed.id).await.unwrap();
    }
    until(&phone, |s| s.link == HomeLink::Removed).await;

    home.stop().await;
    drop(phone);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_page_gets_the_phone_commands_and_nothing_else() {
    let build = include_str!("../../build.rs");
    for command in super::COMMANDS {
        assert!(build.contains(&format!("\"{command}\"")), "{command}");
    }
    let common = [
        "allow-phone-state",
        "allow-phone-join",
        "allow-phone-show",
        "allow-phone-remove",
        "allow-phone-dismiss",
        "allow-phone-confirm-command",
        "allow-phone-tie-status",
        "allow-phone-tie",
        "allow-phone-vibrate",
    ];
    let own_scanner = [
        "allow-phone-camera",
        "allow-phone-camera-settings",
        "allow-phone-scan",
        "allow-phone-scan-cancel",
    ];
    // Invitations, on every phone ("I have an invitation" needs no camera).
    let invitations = [
        "allow-phone-invitation-paste",
        "allow-phone-invitation-open",
        "allow-phone-invitation-join",
        "allow-phone-invitation-dismiss",
    ];
    // A computer: no camera at all.
    let computer: Vec<&str> = common.iter().chain(&invitations).copied().collect();
    assert_eq!(super::permissions_with(false, &[], false), computer);
    // Android: the app's own scanner, and of the system's only a scan and
    // its cancel (the camera permission is the app's).
    // Android: lending its Bluetooth to the home, too (`radio.rs`).
    let android = super::permissions_with(true, &super::ANDROID_SYSTEM_SCANNER, true);
    let expected: Vec<&str> = common
        .iter()
        .chain(&own_scanner)
        .chain(&invitations)
        .copied()
        .chain(["allow-phone-radio-lend", "allow-phone-radio-stop"])
        .chain(["barcode-scanner:allow-scan", "barcode-scanner:allow-cancel"])
        .collect();
    assert_eq!(android, expected);
    // iOS: the system's scanner only, as before.
    let ios = super::permissions_with(false, &super::IOS_SYSTEM_SCANNER, false);
    assert_eq!(&ios[..9], common);
    assert_eq!(&ios[9..13], invitations);
    assert_eq!(ios.len(), 18);
    for permission in android.iter().chain(&ios) {
        assert!(!permission.contains("kiosk"), "{permission}");
        assert!(!permission.starts_with("core:"), "{permission}");
        assert_ne!(permission, "barcode-scanner:default");
        assert_ne!(permission, "barcode-scanner:allow-vibrate");
        // The prompt is shown from Rust only (`confirm.rs`): the page could
        // otherwise ask it for anything, or pretend it answered.
        assert!(!permission.starts_with("biometric:"), "{permission}");
    }
    // This build's own.
    let here = super::permissions();
    let expected_here = if cfg!(target_os = "android") {
        android
    } else if cfg!(target_os = "ios") {
        ios
    } else {
        super::permissions_with(false, &[], false)
    };
    assert_eq!(here, expected_here);
}

/// An OS keystore that refuses to keep keys while `refuse` is set (a locked
/// device, a denied prompt).
struct Refusing {
    files: FileKeyStore,
    refuse: Arc<std::sync::atomic::AtomicBool>,
}

impl KeyStore for Refusing {
    fn save(&self, hub: &EndpointId, key: &SecretKey) -> Result<(), KeyStoreError> {
        if self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(KeyStoreError::Io(std::io::Error::other("refused")));
        }
        self.files.save(hub, key)
    }
    fn load(&self, hub: &EndpointId) -> Result<Option<SecretKey>, KeyStoreError> {
        self.files.load(hub)
    }
    fn remove(&self, hub: &EndpointId) -> Result<(), KeyStoreError> {
        self.files.remove(hub)
    }
}

#[tokio::test]
async fn a_key_the_phone_cannot_keep_leaves_nothing_on_the_home() {
    let home = TestHome::start("Casa").await;
    let dir = temp_dir("phone");
    let refuse = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let phone = phone_with(
        &dir,
        Refusing {
            files: FileKeyStore::new(dir.join("keys")),
            refuse: refuse.clone(),
        },
    )
    .await;

    // The keystore refuses: the home is never asked.
    let code = home.code(PhoneRole::Member).await;
    assert_eq!(phone.join(code.clone()).await, JoinOutcome::NotKept);
    assert!(
        home.host.phones().await.is_empty(),
        "no phone left on the home"
    );
    assert!(phone.state().homes.is_empty());

    // So the code is still unused: the same one works once the keystore does.
    refuse.store(false, std::sync::atomic::Ordering::SeqCst);
    let outcome = phone.join(code).await;
    assert!(matches!(outcome, JoinOutcome::Joined { .. }), "{outcome:?}");
    assert_eq!(home.host.phones().await.len(), 1);

    home.stop().await;
    drop(phone);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_list_the_phone_cannot_save_after_the_home_accepted_is_said_plainly() {
    let home = TestHome::start("Casa").await;
    let dir = temp_dir("phone");
    let phone = phone(&dir).await;

    // The list of homes cannot be saved (here: damaged on disk).
    std::fs::write(dir.join(vesta_link::homes::HOMES_FILE), b"{ damaged").unwrap();
    let code = home.code(PhoneRole::Member).await;
    assert_eq!(phone.join(code).await, JoinOutcome::NotKeptListed);
    // This phone keeps nothing of it, no key either...
    assert!(phone.state().homes.is_empty());
    let keys = std::fs::read_dir(dir.join("keys")).map_or(0, |entries| entries.count());
    assert_eq!(keys, 0);
    // ...but the home accepted it and lists it, which only the home's side
    // can undo (the page says to remove it from the panel's list).
    assert_eq!(home.host.phones().await.len(), 1);

    home.stop().await;
    drop(phone);
    let _ = std::fs::remove_dir_all(dir);
}

/// The app's own scanner without a camera: it "reads" what the test hands
/// it, or waits until cancelled, and says how it was used.
struct FakeReader {
    access: CameraAccess,
    system: SystemReader,
    /// How long Play services takes to answer.
    system_delay: Duration,
    forced: bool,
    /// What the next read gives; none: it waits until cancelled.
    next: Mutex<Option<Read>>,
    /// Scans cancelled up to this ticket.
    cancelled: (Mutex<u64>, Condvar),
    asked_system: AtomicUsize,
    reads: AtomicUsize,
}

impl FakeReader {
    fn new(system: SystemReader, next: Option<Read>) -> Arc<Self> {
        Arc::new(Self::plain(system, next))
    }

    fn plain(system: SystemReader, next: Option<Read>) -> Self {
        Self {
            access: CameraAccess::Granted,
            system,
            system_delay: Duration::ZERO,
            forced: false,
            next: Mutex::new(next),
            cancelled: (Mutex::new(0), Condvar::new()),
            asked_system: AtomicUsize::new(0),
            reads: AtomicUsize::new(0),
        }
    }

    fn reading(&self, next: Read) {
        *self.next.lock().unwrap() = Some(next);
    }
}

impl CodeReader for FakeReader {
    fn camera(&self, _ask: bool) -> CameraAccess {
        self.access
    }

    fn open_settings(&self) -> bool {
        true
    }

    fn forced_own(&self) -> bool {
        self.forced
    }

    fn system_reader(&self) -> SystemReader {
        self.asked_system.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.system_delay);
        self.system
    }

    fn read(&self, ticket: u64) -> Read {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Some(read) = self.next.lock().unwrap().take() {
            return read;
        }
        let (cancelled, changed) = &self.cancelled;
        let mut upto = cancelled.lock().unwrap();
        while *upto < ticket {
            upto = changed.wait(upto).unwrap();
        }
        Read::Cancelled
    }

    fn cancel(&self, ticket: u64) {
        let (cancelled, changed) = &self.cancelled;
        let mut upto = cancelled.lock().unwrap();
        *upto = (*upto).max(ticket);
        changed.notify_all();
    }
}

/// Everything logged anywhere in this test binary, from the first call on
/// (also `invite_tests.rs`'s: one global subscriber per binary).
pub(super) fn captured_log() -> &'static Arc<Mutex<Vec<u8>>> {
    static LOG: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOG.get_or_init(|| {
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || Capture(sink.clone()))
            .finish();
        tracing::subscriber::set_global_default(subscriber)
            .expect("nothing else in this test binary sets a global subscriber");
        log
    })
}

struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn the_apps_own_scanner_reads_the_code_into_the_join_and_nowhere_else() {
    let log = captured_log();
    let home = TestHome::start("Casa").await;
    let dir = temp_dir("phone");
    let phone = phone(&dir).await;
    let link = home.code(PhoneRole::Member).await;

    // No Play services, or its part not downloaded: the app's own reads.
    let reader = FakeReader::new(SystemReader::NotDownloaded, Some(Read::Text(link.clone())));
    let scan = phone.scan(reader.clone(), false).await;
    let Scan::Read { outcome } = scan else {
        panic!("not read: {scan:?}");
    };
    let id = joined_home(&outcome);
    assert_eq!(reader.asked_system.load(Ordering::SeqCst), 1);
    assert_eq!(reader.reads.load(Ordering::SeqCst), 1);
    let state = until(&phone, |s| s.homes.len() == 1).await;
    assert_eq!(state.homes[0].id, id);
    assert_eq!(state.join, JoinStatus::Done { outcome });

    // The same code again: spent. The outcome the page already shows.
    reader.reading(Read::Text(link.clone()));
    assert_eq!(
        phone.scan(reader.clone(), false).await,
        Scan::Read {
            outcome: JoinOutcome::CodeUsed
        }
    );
    // Something that is not a code of a home.
    reader.reading(Read::Text("https://example.invalid/menu".to_owned()));
    assert_eq!(
        phone.scan(reader.clone(), false).await,
        Scan::Read {
            outcome: JoinOutcome::NotVesta
        }
    );

    // Neither the link nor its secret was ever logged, by anything.
    let secret = link.split('#').nth(1).unwrap();
    let logged = String::from_utf8_lossy(&log.lock().unwrap()).into_owned();
    assert!(!logged.is_empty(), "the log was captured");
    assert!(!logged.contains(secret), "the link's secret was logged");
    assert!(!logged.contains(&link));
    home.stop().await;
}

#[tokio::test]
async fn the_system_reads_only_when_it_can_and_never_after_it_failed() {
    let dir = temp_dir("phone");
    let forced_phone = phone(&temp_dir("phone")).await;
    let phone = phone(&dir).await;

    let ready = FakeReader::new(SystemReader::Ready, None);
    assert_eq!(phone.scan(ready.clone(), false).await, Scan::UseSystem);
    assert_eq!(ready.reads.load(Ordering::SeqCst), 0, "the page starts it");
    assert_eq!(ready.asked_system.load(Ordering::SeqCst), 1);

    // The system's scanner did not start: ours reads at once, and from then
    // on, without asking Play services again.
    ready.reading(Read::Failed);
    assert_eq!(phone.scan(ready.clone(), true).await, Scan::Failed);
    ready.reading(Read::Refused);
    assert_eq!(phone.scan(ready.clone(), false).await, Scan::Refused);
    assert_eq!(ready.reads.load(Ordering::SeqCst), 2);
    assert_eq!(ready.asked_system.load(Ordering::SeqCst), 1);

    // The debug switch: ours, and Play services is never asked.
    let forced = Arc::new(FakeReader {
        forced: true,
        ..FakeReader::plain(SystemReader::Ready, Some(Read::Refused))
    });
    let scan = forced_phone.scan(forced.clone(), false).await;
    if cfg!(debug_assertions) {
        assert_eq!(scan, Scan::Refused);
        assert_eq!(forced.asked_system.load(Ordering::SeqCst), 0);
    } else {
        // Release builds have no such switch.
        assert_eq!(scan, Scan::UseSystem);
    }
}

#[tokio::test]
async fn a_scan_ends_when_cancelled_even_before_the_camera_is_up() {
    let dir = temp_dir("phone");
    let phone = phone(&dir).await;

    // Cancelled while it reads.
    let reader = FakeReader::new(SystemReader::Absent, None);
    let scanning = {
        let (phone, reader) = (phone.clone(), reader.clone());
        tokio::spawn(async move { phone.scan(reader, false).await })
    };
    while reader.reads.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    phone.cancel_scan(reader.clone()).await;
    assert_eq!(scanning.await.unwrap(), Scan::Cancelled);

    // Cancelled while the phone is still asking Play services, before the
    // camera even started: it never starts.
    let slow = Arc::new(FakeReader {
        system_delay: Duration::from_millis(300),
        ..FakeReader::plain(SystemReader::NotDownloaded, None)
    });
    let scanning = {
        let (phone, slow) = (phone.clone(), slow.clone());
        tokio::spawn(async move { phone.scan(slow, false).await })
    };
    while slow.asked_system.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    phone.cancel_scan(slow.clone()).await;
    assert_eq!(slow.reads.load(Ordering::SeqCst), 0);
    assert_eq!(scanning.await.unwrap(), Scan::Cancelled);

    // A camera that may not be used, or does not start: said as such.
    let refused = FakeReader::new(SystemReader::Absent, Some(Read::Refused));
    assert_eq!(phone.scan(refused, false).await, Scan::Refused);
    let broken = FakeReader::new(SystemReader::Absent, Some(Read::Failed));
    assert_eq!(phone.scan(broken, false).await, Scan::Failed);
    assert_eq!(phone.state().join, JoinStatus::Idle, "nothing was joined");
}

/// A phone's Bluetooth that hears nothing and reaches nothing.
struct QuietBluetooth;

#[vesta_core::async_trait]
impl Radio for QuietBluetooth {
    async fn scan(
        &self,
        _filter: &RadioFilter,
        _listen: Duration,
    ) -> Result<Vec<Heard>, RadioError> {
        Ok(Vec::new())
    }

    async fn connect(&self, _device: &str) -> Result<Box<dyn RadioLink>, RadioError> {
        Err(RadioError::OutOfReach)
    }
}

/// Plays the Hub: the next radio a phone lends.
async fn next(
    radios: &mut tokio::sync::mpsc::Receiver<vesta_core::pairing::LentRadio>,
) -> vesta_core::pairing::LentRadio {
    tokio::time::timeout(Duration::from_secs(5), radios.recv())
        .await
        .expect("a radio is lent")
        .expect("the link is up")
}

/// Lends the quiet Bluetooth to the flow `session` of `home`, in the
/// background.
fn lend(
    phone: &Arc<Phone>,
    home: &str,
    session: &str,
) -> tokio::task::JoinHandle<Result<RadioLend, PhoneError>> {
    let phone = Arc::clone(phone);
    let home = home.to_owned();
    let session = session.to_owned();
    tokio::spawn(async move {
        let begin = async { Ok(Arc::new(QuietBluetooth) as Arc<dyn Radio>) };
        phone.lend_radio(&home, &session, begin).await
    })
}

#[tokio::test]
async fn lending_the_bluetooth_to_the_home_and_taking_it_back() {
    let home = TestHome::start("Casa").await;
    let mut radios = home.host.take_radios().unwrap();
    let dir = temp_dir("phone");
    let phone = phone(&dir).await;
    let id = joined_home(&phone.join(home.code(PhoneRole::Admin).await).await);
    let filter = || RadioFilter {
        manufacturer_ids: vec![0x0BA9],
        services: Vec::new(),
    };

    assert_eq!(
        lend(&phone, "0000000000000000", "session-0").await.unwrap(),
        Err(PhoneError::NotFound)
    );

    // Lent to the flow it names, until the page stops it.
    let lending = lend(&phone, &id, "session-1");
    let lent = next(&mut radios).await;
    assert_eq!(lent.session(), "session-1");
    let (radio, lease) = lent.accept(filter()).unwrap();
    assert_eq!(lending.await.unwrap(), Ok(RadioLend::Lent));
    assert!(phone.radio.running());
    assert_eq!(radio.scan(Duration::from_millis(10)).await, Ok(Vec::new()));
    phone.radio.stop().await;
    assert!(!phone.radio.running());
    tokio::time::timeout(Duration::from_secs(5), lease.ended())
        .await
        .expect("the home hears it");
    assert_eq!(
        radio.scan(Duration::from_millis(10)).await,
        Err(RadioError::Gone)
    );

    // Stopped (the app left the screen) while the home was taking it: let
    // go as soon as it arrives.
    let lending = lend(&phone, &id, "session-2");
    let lent = next(&mut radios).await;
    drop(phone.radio.stop_now());
    let (radio, lease) = lent.accept(filter()).unwrap();
    assert_eq!(lending.await.unwrap(), Ok(RadioLend::Stopped));
    assert!(!phone.radio.running());
    tokio::time::timeout(Duration::from_secs(5), lease.ended())
        .await
        .expect("the home hears it");
    assert_eq!(
        radio.scan(Duration::from_millis(10)).await,
        Err(RadioError::Gone)
    );

    // A new one lets the last go first.
    let lending = lend(&phone, &id, "session-3");
    let (first, first_lease) = next(&mut radios).await.accept(filter()).unwrap();
    assert_eq!(lending.await.unwrap(), Ok(RadioLend::Lent));
    let lending = lend(&phone, &id, "session-4");
    let (_second, _second_lease) = next(&mut radios).await.accept(filter()).unwrap();
    assert_eq!(lending.await.unwrap(), Ok(RadioLend::Lent));
    tokio::time::timeout(Duration::from_secs(5), first_lease.ended())
        .await
        .expect("the first is over");
    assert_eq!(
        first.scan(Duration::from_millis(10)).await,
        Err(RadioError::Gone)
    );
    phone.radio.stop().await;

    // A home that does not take it says so, and nothing runs.
    let lending = lend(&phone, &id, "session-5");
    drop(next(&mut radios).await);
    assert_eq!(lending.await.unwrap(), Ok(RadioLend::NotTaken));
    assert!(!phone.radio.running());

    // Bluetooth not allowed yet: said so, and the home hears nothing.
    let refused = async { Err(RadioLend::Ask) };
    assert_eq!(
        phone.lend_radio(&id, "session-6", refused).await,
        Ok(RadioLend::Ask)
    );
    // Stopped while the phone's question was open: the home hears nothing.
    let stopping = Arc::clone(&phone);
    let stopped = async move {
        drop(stopping.radio.stop_now());
        Ok(Arc::new(QuietBluetooth) as Arc<dyn Radio>)
    };
    assert_eq!(
        phone.lend_radio(&id, "session-7", stopped).await,
        Ok(RadioLend::Stopped)
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(radios.try_recv().is_err(), "nothing reached the home");
    assert!(!phone.radio.running());

    home.stop().await;
    let _ = std::fs::remove_dir_all(dir);
}
