//! The phone without a device: a real home on loopback (`vesta-link`'s
//! `LinkHost`, which answers pairing and refuses unknown keys), the real
//! proxy and the real list of homes, with this machine's file key store.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use vesta_core::pairing::PhoneLink;
use vesta_core::pairing::{PairingGrant, PhoneRole};
use vesta_link::client::{ClientOptions, FileKeyStore, KeyStore, KeyStoreError};
use vesta_link::homes::Homes;
use vesta_link::proxy::{PhoneProxy, ProxyOptions, Retry, UiFiles};
use vesta_link::{EndpointId, SecretKey};
use vesta_link::{LinkHost, LinkOptions};

use super::state::{HomeLink, JoinOutcome, JoinStatus, PhoneState};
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
            camera: true,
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
    assert!(start.camera);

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

    // The code on screen: "Casa is ready".
    let code = home.code(PhoneRole::Member).await;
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
    let permissions = super::permissions();
    let own: Vec<&String> = permissions
        .iter()
        .filter(|p| !p.starts_with("barcode-scanner:"))
        .collect();
    assert_eq!(
        own,
        [
            "allow-phone-state",
            "allow-phone-join",
            "allow-phone-show",
            "allow-phone-remove",
            "allow-phone-dismiss",
        ]
    );
    // On a phone, the scanner's camera permission and scanning; never its
    // other commands, never Tauri's own, never the kiosk.
    for permission in &permissions {
        assert!(!permission.contains("kiosk"), "{permission}");
        assert!(!permission.starts_with("core:"), "{permission}");
        assert_ne!(permission, "barcode-scanner:default");
        assert_ne!(permission, "barcode-scanner:allow-vibrate");
    }
    assert_eq!(permissions.len(), if cfg!(mobile) { 10 } else { 5 });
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
