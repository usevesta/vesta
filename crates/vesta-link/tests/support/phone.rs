//! A phone for the lookup tests (`tests/lookup.rs`, `tests/mdns.rs`): its
//! homes in a temporary folder, its proxy with short waits, and the checks
//! both files make.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use vesta_core::pairing::{PairingGrant, PhoneLink, PhoneRole};
use vesta_link::client::{self, ClientOptions, FileKeyStore};
use vesta_link::homes::{HOMES_FILE, HomeEntry, Homes};
use vesta_link::lookup::{Finder, LookupName};
use vesta_link::proxy::{LinkState, LinkStatus, PhoneProxy, ProxyOptions, Retry, UiFiles};

use super::{HomeDouble, temp_dir};

pub fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

/// Proxy options for tests: short waits, and `finder` to look homes up.
pub fn options(finder: Arc<dyn Finder>) -> ProxyOptions {
    let mut files = UiFiles::new();
    files.insert(
        "index.html",
        "<!doctype html><title>the app's own UI</title>",
    );
    let mut options = ProxyOptions::new(Arc::new(files));
    options.connect_timeout = Duration::from_millis(500);
    options.retry = Retry {
        first: Duration::from_millis(100),
        max: Duration::from_millis(400),
        min_gap: Duration::from_millis(50),
    };
    options.finder = Some(finder);
    options.lookup_timeout = Duration::from_secs(1);
    options.lookup_retry = Retry {
        first: Duration::from_millis(100),
        max: Duration::from_millis(400),
        min_gap: Duration::from_millis(50),
    };
    options
}

/// An address on this machine where nobody answers.
pub fn nobody_there() -> SocketAddr {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.local_addr().unwrap()
}

pub struct Phone {
    pub dir: PathBuf,
    pub homes: Arc<Homes>,
    pub client: ClientOptions,
}

impl Phone {
    /// A phone on every interface (it may be told about any address).
    pub fn new() -> Self {
        let dir = temp_dir("vesta-phone");
        Self {
            homes: Arc::new(Self::open(&dir)),
            dir,
            client: ClientOptions::default(),
        }
    }

    pub fn open(dir: &std::path::Path) -> Homes {
        Homes::open(dir, FileKeyStore::new(dir.join("keys"))).unwrap()
    }

    pub async fn join(&self, home: &HomeDouble) -> HomeEntry {
        let ticket = home
            .host
            .open_window(PairingGrant {
                role: PhoneRole::Member,
                guest_until: None,
            })
            .await
            .unwrap();
        let joined = client::pair(&ticket.link, "Test phone", &self.client)
            .await
            .unwrap();
        home.host.close_window().await;
        self.homes.add(joined).unwrap()
    }

    /// Changes this phone's stored entry for its one home, as if it had
    /// been written that way (the program that reads it is started again).
    pub fn rewrite(&mut self, change: impl FnOnce(&mut serde_json::Value)) {
        let path = self.dir.join(HOMES_FILE);
        let mut file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(&mut file["homes"][0]);
        std::fs::write(&path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
        self.homes = Arc::new(Self::open(&self.dir));
    }

    /// The cached addresses are all wrong: nobody answers there.
    pub fn forget_where(&mut self) {
        let wrong = nobody_there();
        self.rewrite(|home| home["addrs"] = serde_json::json!([wrong.to_string()]));
    }

    pub async fn proxy(&self, options: ProxyOptions) -> PhoneProxy {
        let mut options = options;
        options.client = self.client.clone();
        PhoneProxy::start(options, self.homes.clone())
            .await
            .unwrap()
    }

    pub fn cached(&self, entry: &HomeEntry) -> Vec<SocketAddr> {
        self.homes.get(&entry.home.hub).unwrap().home.addrs
    }

    /// Right after the phone is connected again: the first address it
    /// will try next time is one where `home` answers now, so nothing
    /// stale is tried before it. Whatever the address family, the port, or
    /// the order the home lists its addresses in.
    pub fn tries_the_home_first(&self, entry: &HomeEntry, home: &HomeDouble) {
        let cached = self.cached(entry);
        let current = home.host.local_addrs();
        assert!(
            cached.first().is_some_and(|first| current.contains(first)),
            "the phone would try {cached:?} in that order; the home answers at {current:?}"
        );
    }

    /// The phone knows none of the addresses where `home` answers now.
    pub fn knows_none_of(&self, entry: &HomeEntry, home: &HomeDouble) {
        let cached = self.cached(entry);
        let current = home.host.local_addrs();
        assert!(
            !cached.iter().any(|addr| current.contains(addr)),
            "the phone already knows {cached:?}; the home answers at {current:?}"
        );
    }
}

pub fn name_of(entry: &HomeEntry) -> LookupName {
    entry
        .home
        .lookup
        .as_ref()
        .expect("joined with a secret")
        .name()
}

pub async fn wait_for(proxy: &PhoneProxy, want: impl Fn(&LinkStatus) -> bool) -> LinkStatus {
    let mut status = proxy.status();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            {
                let now = status.borrow_and_update();
                if want(&now) {
                    return now.clone();
                }
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("status now: {:?}", proxy.status().borrow().clone()))
}

pub async fn connected(proxy: &PhoneProxy) {
    wait_for(proxy, |s| s.state == LinkState::Connected).await;
}

/// Every state the proxy reports from now on.
pub fn record(proxy: &PhoneProxy) -> Arc<Mutex<Vec<LinkState>>> {
    let seen = Arc::new(Mutex::new(vec![proxy.status().borrow().state]));
    let mut status = proxy.status();
    let log = seen.clone();
    tokio::spawn(async move {
        while status.changed().await.is_ok() {
            let state = status.borrow_and_update().state;
            log.lock().unwrap().push(state);
        }
    });
    seen
}

/// The home sees this phone connected.
pub async fn home_sees_the_phone(home: &HomeDouble) {
    for _ in 0..100 {
        if home.host.phones().await.iter().any(|phone| phone.connected) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the home never saw the phone");
}
