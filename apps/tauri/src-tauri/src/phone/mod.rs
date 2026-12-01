//! The app on a phone: built without `hub`, it is a thin client of the
//! homes this device was added to (`AGENTS.md`, "Thin clients" and rule 2;
//! `pairing.md`, "Connecting after pairing", the "Phone:" and "Multiple
//! homes" paragraphs).
//!
//! - It starts `vesta-link`'s local proxy on `127.0.0.1` (the port of the
//!   last run when it is free, so the page's origin and what it keeps per
//!   origin survive a restart). The proxy serves the UI embedded in the app
//!   and forwards only `/api/*` to the home on screen, over the encrypted
//!   link: the frontend is byte for byte the wall panel's.
//! - The window signs in exactly as the hub's shell does
//!   (`local-session.md`): it opens the proxy's one-time sign-in URL, and
//!   after the proxy switched homes (which ends every session) it is sent to
//!   a fresh one. The code never reaches the page.
//! - The page gets IPC only for the exact origin of the proxy and only for
//!   the phone commands below (plus, on mobile, the system scanner's own:
//!   on iOS its camera permission, scan and cancel; on Android only its
//!   scan and cancel); navigation anywhere else is blocked (`panel.rs`).
//! - Cryptography and the link stay in Rust. The link in the code reaches
//!   Rust from the app's own scanner on Android (straight from Kotlin,
//!   never through the page: `scan.rs`), from the system's scanner (through
//!   the page, which hands it over at once and keeps nothing), from Android
//!   when the phone's camera app opens it (never through the page), or, in
//!   a development build on a computer, from the terminal. It is never
//!   logged.
//! - The page learns how things are going from [`PhoneState`] (the homes,
//!   the home on screen, the link's typed outcome, a join under way), which
//!   it waits on with `phone_state`.
//!
//! [`Phone`] is the part without Tauri (tested here); [`PhoneShell`] adds
//! the window.

#[cfg(target_os = "android")]
mod android;
pub mod confirm;
#[cfg(all(desktop, debug_assertions))]
mod dev;
#[cfg(any(all(target_os = "ios", debug_assertions), test))]
mod dev_ios;
mod invite;
#[cfg(target_os = "ios")]
mod ios;
mod keys;
#[cfg(mobile)]
mod network;
pub mod radio;
mod scan;
pub mod state;
mod ui;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::Context;
use serde::Serialize;
use tauri::async_runtime;
use tauri::{AppHandle, Manager, Runtime, State, Url};
use tokio::sync::watch;
use vesta_link::EndpointId;
use vesta_link::client::{self, ClientOptions};
use vesta_link::homes::{HomeEntry, Homes, HomesError};
use vesta_link::proxy::{LinkState, PhoneProxy, ProxyError, ProxyOptions};

use crate::panel::{self, Panel};
use scan::CodeReader;
use state::{Arrival, Camera, CameraAccess, Handles, JoinOutcome, JoinStatus, PhoneState, Scan};

/// The phone commands; each gets an `allow-…` permission from `build.rs`.
pub const COMMANDS: [&str; 19] = [
    "phone_state",
    "phone_join",
    "phone_show",
    "phone_remove",
    "phone_dismiss",
    "phone_confirm_command",
    "phone_tie_status",
    "phone_tie",
    "phone_vibrate",
    "phone_camera",
    "phone_camera_settings",
    "phone_scan",
    "phone_scan_cancel",
    "phone_invitation_paste",
    "phone_invitation_open",
    "phone_invitation_join",
    "phone_invitation_dismiss",
    "phone_radio_lend",
    "phone_radio_stop",
];

/// Lending the phone's Bluetooth to its home (`radio.rs`): granted only
/// where it exists (Android).
const RADIO: [&str; 2] = ["phone_radio_lend", "phone_radio_stop"];

/// The app's own scanner's commands (`scan.rs`): granted only where it
/// exists (Android).
const OWN_SCANNER: [&str; 4] = [
    "phone_camera",
    "phone_camera_settings",
    "phone_scan",
    "phone_scan_cancel",
];

/// The system scanner's commands the page may call on Android: one scan at
/// a time and its cancel, when Google's can read right now. The camera
/// permission goes through the app's own commands.
const ANDROID_SYSTEM_SCANNER: [&str; 2] =
    ["barcode-scanner:allow-scan", "barcode-scanner:allow-cancel"];

/// On iOS the system's scanner (Apple's) is the only one: its camera
/// permission (ask, check, the app's settings after a "no") and one scan at
/// a time. Not the scanner's `vibrate` (the phone's own is `phone_vibrate`).
const IOS_SYSTEM_SCANNER: [&str; 5] = [
    "barcode-scanner:allow-check-permissions",
    "barcode-scanner:allow-request-permissions",
    "barcode-scanner:allow-open-app-settings",
    "barcode-scanner:allow-scan",
    "barcode-scanner:allow-cancel",
];

/// What the page on a phone may call: the phone commands (the app's own
/// scanner's only on Android), and on mobile the system scanner's. Never
/// the kiosk commands (a phone is not a wall panel) and nothing of Tauri's
/// own.
pub fn permissions() -> Vec<String> {
    let system: &[&str] = if cfg!(target_os = "android") {
        &ANDROID_SYSTEM_SCANNER
    } else if cfg!(target_os = "ios") {
        &IOS_SYSTEM_SCANNER
    } else {
        &[]
    };
    permissions_with(
        cfg!(target_os = "android"),
        system,
        cfg!(target_os = "android"),
    )
}

fn permissions_with(own_scanner: bool, system_scanner: &[&str], radio: bool) -> Vec<String> {
    COMMANDS
        .iter()
        .filter(|command| own_scanner || !OWN_SCANNER.contains(command))
        .filter(|command| radio || !RADIO.contains(command))
        .map(|command| format!("allow-{}", command.replace('_', "-")))
        .chain(
            system_scanner
                .iter()
                .map(|permission| (*permission).to_owned()),
        )
        .collect()
}

/// How long `phone_state` waits for a change before answering anyway.
const WAIT: Duration = Duration::from_secs(25);
/// How often the view is worked out again besides the link's own changes
/// (the home's name, learned after each connection, changes nothing else).
const REFRESH: Duration = Duration::from_secs(2);
/// Remembers the proxy's port between runs.
const PORT_FILE: &str = "phone-port";
/// Where the dev proxy listens unless `VESTA_HUB_ORIGIN` says otherwise:
/// where Vite proxies `/api` (`web/vite.config.ts`), as for the hub.
const DEV_ORIGIN: &str = "http://127.0.0.1:8181";

/// Why a phone command did nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum PhoneError {
    /// No home with that id on this phone (removed meanwhile).
    #[error("this phone has no such home")]
    NotFound,
    #[error("this phone could not do that")]
    Failed,
}

/// What the phone is, besides its homes.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Suggested to a home when joining it (the panel asks for a friendly
    /// name anyway).
    pub name: String,
    pub client: ClientOptions,
    /// How this device reads the code itself, if it can.
    pub camera: Camera,
    /// A development build that also takes links from its terminal.
    pub dev_join: bool,
}

/// The phone's homes and link, without the window.
pub struct Phone {
    proxy: PhoneProxy,
    handles: Handles,
    settings: Settings,
    join: Mutex<JoinStatus>,
    /// One join at a time.
    joining: tokio::sync::Mutex<()>,
    view: watch::Sender<PhoneState>,
    /// The app's own scanner (`scan.rs`).
    scans: scan::Scans,
    /// Invitations this phone was handed (`invite.rs`).
    invitations: invite::Invitations,
    /// Its Bluetooth, lent to a home (`radio.rs`).
    radio: radio::Lendings,
}

impl Phone {
    pub fn new(proxy: PhoneProxy, settings: Settings) -> Arc<Self> {
        // A "Join" that a run left before reaching the door (closed or
        // killed meanwhile): its key is let go, so the link can be
        // answered again (`invite.rs`).
        match proxy.homes().drop_all_unanswered() {
            Ok(0) => {}
            Ok(_) => tracing::info!("let go of keys kept for invitations never answered"),
            Err(error) => tracing::warn!("could not tidy keys kept for invitations: {error}"),
        }
        let handles = Handles::default();
        let initial = state::view(
            &handles,
            &[],
            None,
            LinkState::NoHome,
            false,
            &JoinStatus::Idle,
            settings.camera,
            settings.dev_join,
        );
        let phone = Arc::new(Self {
            proxy,
            handles,
            settings,
            join: Mutex::new(JoinStatus::Idle),
            joining: tokio::sync::Mutex::new(()),
            view: watch::channel(initial).0,
            scans: scan::Scans::default(),
            invitations: invite::Invitations::default(),
            radio: radio::Lendings::default(),
        });
        phone.refresh();
        phone
    }

    /// Keeps the view up to date while the phone lives (call it inside the
    /// async runtime).
    pub fn follow(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        // The answers to invitations waiting to be let in, alongside.
        drop(tokio::spawn(invite::follow(Arc::downgrade(self))));
        let phone = Arc::downgrade(self);
        let mut status = self.proxy.status();
        tokio::spawn(async move {
            loop {
                let changed = tokio::time::timeout(REFRESH, status.changed()).await;
                if matches!(changed, Ok(Err(_))) {
                    return;
                }
                let Some(phone) = phone.upgrade() else {
                    return;
                };
                phone.refresh();
            }
        })
    }

    fn join_status(&self) -> MutexGuard<'_, JoinStatus> {
        self.join.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_join(&self, status: JoinStatus) {
        *self.join_status() = status;
        self.refresh();
    }

    /// Works the view out again; the version moves only when it changed.
    fn refresh(&self) {
        let (hub, link, long_way) = {
            let status = self.proxy.status();
            let now = status.borrow();
            (now.hub, now.state, now.long_way)
        };
        let join = self.join_status().clone();
        let mut next = state::view(
            &self.handles,
            &self.proxy.homes().list(),
            hub.as_ref(),
            link,
            long_way,
            &join,
            self.settings.camera,
            self.settings.dev_join,
        );
        let invitations = self.invitations.views();
        next.invitations = (!invitations.is_empty()).then_some(invitations);
        self.view.send_if_modified(|current| {
            next.version = current.version;
            if *current == next {
                return false;
            }
            next.version += 1;
            *current = next;
            true
        });
    }

    /// The view now.
    #[cfg(test)]
    pub fn state(&self) -> PhoneState {
        self.view.borrow().clone()
    }

    /// The view once its version is no longer `after` (at once without
    /// one), or after `timeout` anyway.
    pub async fn wait(&self, after: Option<u64>, timeout: Duration) -> PhoneState {
        // Asked by the page: VESTA is on screen.
        self.invitations.page_seen();
        let mut view = self.view.subscribe();
        if let Some(after) = after
            && view.borrow_and_update().version == after
        {
            let _ = tokio::time::timeout(timeout, view.changed()).await;
        }
        view.borrow().clone()
    }

    /// Joins the home in `link` (the text of the code) and keeps it. The
    /// outcome is also in the view until it is shown or dismissed.
    pub async fn join(&self, link: String) -> JoinOutcome {
        let _one = self.joining.lock().await;
        self.set_join(JoinStatus::Joining);
        let outcome = self.join_with(link.trim()).await;
        // The single-use secret is spent or refused by now; nothing keeps it.
        drop(link);
        self.set_join(JoinStatus::Done {
            outcome: outcome.clone(),
        });
        outcome
    }

    /// A link from the system (Android's intent when a message or the
    /// camera app opens it) or a development build's terminal or file: an
    /// invitation arrives and waits for "Open" (nothing is sent), a code
    /// joins its home.
    #[cfg_attr(
        not(any(debug_assertions, target_os = "android", test)),
        allow(dead_code)
    )]
    pub async fn receive(&self, link: String) {
        if vesta_link::payload::is_invitation(link.trim()) {
            let arrival = self.arrive(&link);
            drop(link);
            if !matches!(arrival, Arrival::Arrived { .. }) {
                tracing::info!(?arrival, "an invitation from the system did not read");
            }
            return;
        }
        self.join(link).await;
    }

    /// The home lists a phone as soon as it accepts it, and a phone cannot
    /// withdraw (`pairing.md`). So this phone's key is kept in its keystore
    /// first, before the home is asked: a keystore that refuses leaves
    /// nothing on the home. Only the list of homes is saved after the home
    /// accepted; if even that fails, the page says to remove the phone from
    /// the panel's list.
    async fn join_with(&self, link: &str) -> JoinOutcome {
        let pending = match client::prepare(link) {
            Ok(pending) => pending,
            Err(error) => return failed_join(&error),
        };
        let hub = pending.hub();
        let homes = self.proxy.homes().clone();
        let key = pending.key().clone();
        let kept = match blocking(move || homes.keep_key_first(&hub, &key)).await {
            Ok(kept) => kept,
            Err(error) => {
                tracing::warn!("could not keep this phone's key for the home: {error}");
                return JoinOutcome::NotKept;
            }
        };
        let joined = match client::pair_prepared(
            pending,
            &self.settings.name,
            &self.settings.client,
        )
        .await
        {
            Ok(joined) => joined,
            Err(error) => {
                let homes = self.proxy.homes().clone();
                if let Err(error) = blocking(move || homes.restore_key(kept)).await {
                    tracing::warn!("could not put this phone's key back as it was: {error}");
                }
                return failed_join(&error);
            }
        };
        let homes = self.proxy.homes().clone();
        match blocking(move || homes.add_kept(joined, kept)).await {
            Ok(entry) => JoinOutcome::Joined {
                home: self.handles.of(&hub),
                name: entry.display_name().to_owned(),
            },
            Err(error) => {
                tracing::warn!(
                    "the home accepted this phone, but it could not keep the home: {error}"
                );
                JoinOutcome::NotKeptListed
            }
        }
    }

    fn hub(&self, id: &str) -> Result<EndpointId, PhoneError> {
        self.entry(id).map(|entry| entry.home.hub)
    }

    /// The home the page calls `id`.
    fn entry(&self, id: &str) -> Result<HomeEntry, PhoneError> {
        let homes = self.proxy.homes().list();
        self.handles
            .find(&homes, id)
            .cloned()
            .ok_or(PhoneError::NotFound)
    }

    /// The home on screen now, if any.
    fn on_screen(&self) -> Option<HomeEntry> {
        let hub = self.showing()?;
        self.proxy.homes().get(&hub)
    }

    fn showing(&self) -> Option<EndpointId> {
        self.proxy.status().borrow().hub
    }

    /// Puts the home `id` on screen. The proxy ends every session: the
    /// window must sign in again.
    pub async fn show(&self, id: &str) -> Result<(), PhoneError> {
        let hub = self.hub(id)?;
        self.proxy
            .switch_home(Some(hub))
            .await
            .map_err(failed("show the home"))?;
        self.set_join(JoinStatus::Idle);
        Ok(())
    }

    /// "Remove this home": deletes this phone's key for it and its entry.
    /// When it was on screen, the next home (if any) is shown instead.
    /// `true` when another home is on screen now: the window must sign in
    /// again.
    pub async fn remove(&self, id: &str) -> Result<bool, PhoneError> {
        let hub = self.hub(id)?;
        let was_showing = self.showing() == Some(hub);
        self.proxy
            .remove_home(hub)
            .await
            .map_err(failed("remove the home"))?;
        let next = self
            .proxy
            .homes()
            .list()
            .first()
            .map(|entry| entry.home.hub);
        let switched = match (was_showing, next) {
            (true, Some(next)) => {
                self.proxy
                    .switch_home(Some(next))
                    .await
                    .map_err(failed("show the next home"))?;
                true
            }
            _ => false,
        };
        if matches!(&*self.join_status(), JoinStatus::Done { outcome: JoinOutcome::Joined { home, .. } } if home == id)
        {
            self.set_join(JoinStatus::Idle);
        }
        self.refresh();
        Ok(switched)
    }

    /// Forgets how the last join went (the page showed it).
    pub fn dismiss(&self) {
        let done = matches!(&*self.join_status(), JoinStatus::Done { .. });
        if done {
            self.set_join(JoinStatus::Idle);
        }
    }

    pub fn proxy(&self) -> &PhoneProxy {
        &self.proxy
    }
}

/// What the page is told when joining failed, said once in the log.
fn failed_join(error: &client::PairError) -> JoinOutcome {
    // The error's own words never carry the link or its secret.
    tracing::info!("joining a home did not work: {error}");
    state::outcome_of(error)
}

/// Runs a store operation (the keystore may block) off the async threads.
async fn blocking<T: Send + 'static>(
    op: impl FnOnce() -> Result<T, HomesError> + Send + 'static,
) -> Result<T, HomesError> {
    tokio::task::spawn_blocking(op)
        .await
        .unwrap_or_else(|error| Err(HomesError::Io(std::io::Error::other(error))))
}

fn failed(what: &'static str) -> impl Fn(ProxyError) -> PhoneError {
    move |error| {
        tracing::warn!("could not {what}: {error}");
        PhoneError::Failed
    }
}

/// Where the window signs in.
enum SignIn {
    /// The proxy's own origin (release).
    Proxy,
    /// The app's dev server, which proxies `/api` to the proxy.
    DevServer(Url),
}

/// The running phone, kept as app state.
pub struct PhoneShell {
    phone: Arc<Phone>,
    sign_in: SignIn,
}

impl PhoneShell {
    /// For the links that do not come through the page: Android's camera
    /// app, and the development builds' terminal (desktop) or file (iOS).
    #[cfg_attr(not(any(debug_assertions, target_os = "android")), allow(dead_code))]
    pub fn phone(&self) -> &Arc<Phone> {
        &self.phone
    }

    /// The page a window opens to sign in, with a fresh single-use code.
    pub fn panel(&self) -> anyhow::Result<Panel> {
        let login = self.phone.proxy.login_url()?;
        let url = Url::parse(login.as_str())?;
        Ok(match &self.sign_in {
            SignIn::Proxy => Panel::Local(url),
            SignIn::DevServer(dev_url) => {
                let mut dev = dev_url.join(url.path())?;
                dev.set_query(url.query());
                Panel::DevServer(dev)
            }
        })
    }

    /// Sends the open window to a fresh sign-in (the proxy switched homes,
    /// which ended every session). Same origin, so the window's grant and
    /// navigation rule still apply.
    pub fn sign_in_again<R: Runtime>(&self, app: &AppHandle<R>) -> anyhow::Result<()> {
        let url = match self.panel()? {
            Panel::Local(url) | Panel::DevServer(url) => url,
            Panel::Bundled => anyhow::bail!("the phone's page is never the bundled one"),
        };
        let window = app
            .get_webview_window(panel::MAIN_WINDOW)
            .context("the window is gone")?;
        window.navigate(url)?;
        Ok(())
    }
}

/// Opens the homes, starts the proxy and the phone, opens the window.
pub fn start<R: Runtime>(app: &AppHandle<R>) -> anyhow::Result<()> {
    let (dir, keys) = keys::for_platform(app)?;
    let homes = Arc::new(Homes::open(&dir, keys).context("could not read this phone's homes")?);
    let dev_url = tauri::is_dev()
        .then(|| app.config().build.dev_url.clone())
        .flatten();
    // Tauri's mobile dev mode loads dev server pages through its own
    // proxy, which drops the sign-in path. Fail loudly, as the hub does.
    #[cfg(target_os = "android")]
    if dev_url.is_some() {
        anyhow::bail!(
            "`tauri android dev` does not work for the phone's app either: build and install a \
             debug APK instead (README, \"The phone's app\")"
        );
    }
    #[cfg(target_os = "ios")]
    if dev_url.is_some() {
        anyhow::bail!(
            "`tauri ios dev` does not work for the phone's app: build a debug app and install \
             it instead (README, \"iOS and iPadOS\")"
        );
    }

    let mut options = ProxyOptions::new(Arc::new(ui::EmbeddedUi::new(app.asset_resolver())));
    options.measure = crate::measure_for_this_build();
    // The kind of network before the proxy starts, so its first try at the
    // home already knows it (`network.rs`).
    #[cfg(target_os = "android")]
    {
        options.network = android::network_now(app);
    }
    #[cfg(target_os = "ios")]
    let network = ios::watch(app);
    #[cfg(target_os = "ios")]
    if let Some((_, kind)) = &network {
        options.network = *kind;
    }
    // Finding the home again on the Wi-Fi when its address changed. Not on
    // iOS: Bonjour goes through the system there (`pairing.md`).
    #[cfg(not(target_os = "ios"))]
    {
        options.finder = Some(Arc::new(vesta_link::lookup::Mdns::new()));
    }
    let data_dir = app.path().app_data_dir().context("no app data folder")?;
    let settings = Settings {
        name: suggested_name(app),
        client: ClientOptions::default(),
        // Android: the app's own commands, which pick who reads. iOS: the
        // system's scanner, but not on the simulator, which has no camera
        // (the scan screen says so instead of offering a scanner that
        // cannot start).
        camera: if cfg!(target_os = "android") {
            Camera::App
        } else if cfg!(all(target_os = "ios", not(target_abi = "sim"))) {
            Camera::System
        } else {
            Camera::None
        },
        dev_join: cfg!(all(desktop, debug_assertions)),
    };
    let (phone, sign_in) = async_runtime::block_on(async {
        let (proxy, sign_in) = match dev_url {
            Some(dev_url) => {
                options.port = dev_port()?;
                options.extra_origins = vec![dev_url.origin().ascii_serialization()];
                let proxy = PhoneProxy::start(options, homes).await.context(
                    "is another app or `vesta-hubd --port 8181` running? Stop it or set \
                     VESTA_HUB_ORIGIN for both the app and the dev server",
                )?;
                (proxy, SignIn::DevServer(dev_url))
            }
            None => (
                start_remembered(options, homes, &data_dir).await?,
                SignIn::Proxy,
            ),
        };
        let phone = Phone::new(proxy, settings);
        drop(phone.follow());
        anyhow::Ok((phone, sign_in))
    })?;
    tracing::info!(origin = %phone.proxy().origin(), "the phone's local endpoint is up");

    let shell = PhoneShell { phone, sign_in };
    let first = shell.panel()?;
    app.manage(shell);
    panel::open(app, first)?;

    #[cfg(target_os = "android")]
    android::start(app);
    // A change of network while the proxy was starting.
    #[cfg(target_os = "ios")]
    if let Some((changes, started)) = &network {
        changes.flush(app, *started);
    }
    #[cfg(all(desktop, debug_assertions))]
    dev::read_links(app);
    #[cfg(all(target_os = "ios", debug_assertions))]
    dev_ios::watch_for_links(app);
    Ok(())
}

/// What this phone suggests as its name to a home it joins.
fn suggested_name<R: Runtime>(_app: &AppHandle<R>) -> String {
    #[cfg(target_os = "android")]
    if let Some(name) = android::device_name(_app) {
        return name;
    }
    if cfg!(mobile) {
        "Phone".to_owned()
    } else {
        "Computer".to_owned()
    }
}

fn dev_port() -> anyhow::Result<u16> {
    let origin = std::env::var("VESTA_HUB_ORIGIN").unwrap_or_else(|_| DEV_ORIGIN.to_owned());
    let url =
        Url::parse(&origin).with_context(|| format!("invalid VESTA_HUB_ORIGIN `{origin}`"))?;
    url.port_or_known_default()
        .with_context(|| format!("no port in VESTA_HUB_ORIGIN `{origin}`"))
}

/// The proxy on the port of the last run if it is free, any free port
/// otherwise (remembered for the next run).
async fn start_remembered(
    mut options: ProxyOptions,
    homes: Arc<Homes>,
    data_dir: &Path,
) -> anyhow::Result<PhoneProxy> {
    let port_file = data_dir.join(PORT_FILE);
    let remembered = std::fs::read_to_string(&port_file)
        .ok()
        .and_then(|text| text.trim().parse::<u16>().ok())
        .filter(|port| *port != 0);
    let proxy = match remembered {
        Some(port) => {
            options.port = port;
            match PhoneProxy::start(options.clone(), homes.clone()).await {
                Ok(proxy) => proxy,
                Err(ProxyError::Bind(error)) => {
                    tracing::info!("port {port} is taken ({error}); using another one");
                    options.port = 0;
                    PhoneProxy::start(options, homes).await?
                }
                Err(error) => return Err(error.into()),
            }
        }
        None => PhoneProxy::start(options, homes).await?,
    };
    let port = proxy.addr().port();
    debug_assert_eq!(
        proxy.addr(),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
    );
    if remembered != Some(port) {
        let saved = std::fs::create_dir_all(data_dir)
            .and_then(|()| std::fs::write(&port_file, port.to_string()));
        if let Err(error) = saved {
            tracing::warn!(%error, "could not remember the phone's port");
        }
    }
    Ok(proxy)
}

/// `phone_state`: the view now, or once it is no longer version `after`.
#[tauri::command]
pub async fn phone_state(
    shell: State<'_, PhoneShell>,
    after: Option<u64>,
) -> Result<PhoneState, PhoneError> {
    Ok(shell.phone.wait(after, WAIT).await)
}

/// `phone_join`: the link the app's scanner read. The page hands it over
/// at once and keeps nothing.
#[tauri::command]
pub async fn phone_join(
    shell: State<'_, PhoneShell>,
    link: String,
) -> Result<JoinOutcome, PhoneError> {
    Ok(shell.phone.join(link).await)
}

/// The app's own scanner, where there is one (Android).
fn code_reader<R: Runtime>(_app: &AppHandle<R>) -> Option<Arc<dyn CodeReader>> {
    #[cfg(target_os = "android")]
    return android::code_reader(_app);
    #[cfg(not(target_os = "android"))]
    None
}

/// `phone_camera`: whether the camera may be used to read the code; with
/// `ask`, the phone's own question first.
#[tauri::command]
pub async fn phone_camera<R: Runtime>(
    app: AppHandle<R>,
    ask: bool,
) -> Result<CameraAccess, PhoneError> {
    let reader = code_reader(&app).ok_or(PhoneError::Failed)?;
    tokio::task::spawn_blocking(move || reader.camera(ask))
        .await
        .map_err(|_| PhoneError::Failed)
}

/// `phone_camera_settings`: this app's page in the phone's settings, after
/// a "no" for good (answers at once; the page looks again when the person
/// is back).
#[tauri::command]
pub async fn phone_camera_settings<R: Runtime>(app: AppHandle<R>) -> Result<(), PhoneError> {
    let reader = code_reader(&app).ok_or(PhoneError::Failed)?;
    match tokio::task::spawn_blocking(move || reader.open_settings()).await {
        Ok(true) => Ok(()),
        _ => Err(PhoneError::Failed),
    }
}

/// `phone_scan`: reads the code with the app's own scanner and joins its
/// home, or says that the system's scanner can read right now. The link
/// never reaches the page.
#[tauri::command]
pub async fn phone_scan<R: Runtime>(
    app: AppHandle<R>,
    shell: State<'_, PhoneShell>,
    system_failed: bool,
) -> Result<Scan, PhoneError> {
    let reader = code_reader(&app).ok_or(PhoneError::Failed)?;
    Ok(shell.phone.scan(reader, system_failed).await)
}

/// `phone_scan_cancel`: the person cancelled the scan.
#[tauri::command]
pub async fn phone_scan_cancel<R: Runtime>(
    app: AppHandle<R>,
    shell: State<'_, PhoneShell>,
) -> Result<(), PhoneError> {
    let reader = code_reader(&app).ok_or(PhoneError::Failed)?;
    shell.phone.cancel_scan(reader).await;
    Ok(())
}

/// `phone_show`: put a home on screen; the window signs in again.
#[tauri::command]
pub async fn phone_show<R: Runtime>(
    app: AppHandle<R>,
    shell: State<'_, PhoneShell>,
    home: String,
) -> Result<(), PhoneError> {
    shell.phone.show(&home).await?;
    shell.sign_in_again(&app).map_err(|error| {
        tracing::warn!("could not sign the window in again: {error:#}");
        PhoneError::Failed
    })
}

/// `phone_remove`: "Remove this home".
#[tauri::command]
pub async fn phone_remove<R: Runtime>(
    app: AppHandle<R>,
    shell: State<'_, PhoneShell>,
    home: String,
) -> Result<(), PhoneError> {
    let entry = shell.phone.entry(&home)?;
    let removed = shell.phone.remove(&home).await;
    // Its key for the check before a door goes with it, once the home is
    // gone, even if showing the next one failed afterwards.
    if shell.phone.entry(&home).is_err() {
        confirm::forget(&app, &entry).await;
    }
    if removed? {
        shell.sign_in_again(&app).map_err(|error| {
            tracing::warn!("could not sign the window in again: {error:#}");
            PhoneError::Failed
        })?;
    }
    Ok(())
}

/// `phone_confirm_command`: a sensitive command the person asked for on
/// the home on screen. The app asks the phone whether it is the person
/// (`confirm.rs`) and, only if so, sends the command itself; the page gets
/// what became of it. `prompt` is the sentence the system shows (already
/// in the person's language), `cancel` its cancel button.
#[tauri::command]
pub async fn phone_confirm_command<R: Runtime>(
    app: AppHandle<R>,
    shell: State<'_, PhoneShell>,
    prompt: String,
    cancel: String,
    request: vesta_core::CommandRequest,
) -> Result<confirm::ConfirmOutcome, PhoneError> {
    // The home on screen as the person asks: the command goes to it or to
    // nowhere, never to one put on screen while the phone was asking. Read
    // before the home itself: one put on screen in between makes sending
    // fail, never checks one home's tie for another.
    let home = shell.phone.proxy().home_on_screen();
    let Some(entry) = shell.phone.on_screen() else {
        return Ok(confirm::ConfirmOutcome::NotSent);
    };
    match confirm::check(&app, &entry, prompt, cancel).await {
        Ok(confirmation) => {
            Ok(confirm::send(shell.phone.proxy(), &request, confirmation, home).await)
        }
        Err(outcome) => Ok(outcome),
    }
}

/// `phone_tie_status`: whether this phone's check before a sensitive command
/// is tied for the home `id`, without a prompt (`confirm.rs`).
#[tauri::command]
pub async fn phone_tie_status<R: Runtime>(
    app: AppHandle<R>,
    shell: State<'_, PhoneShell>,
    id: String,
) -> Result<confirm::TieState, PhoneError> {
    let entry = shell.phone.entry(&id)?;
    Ok(confirm::state(&app, &entry).await)
}

/// `phone_tie`: ties this phone's check before a sensitive command to the
/// faces and fingers set up now, for the home `id`, which must be on
/// screen: when it joins, the first time for a phone that joined before,
/// or with the settings PIN (`pin`) after a change (`confirm.rs`). `prompt`
/// is the sentence the system shows, `cancel` its cancel button.
#[tauri::command]
pub async fn phone_tie<R: Runtime>(
    app: AppHandle<R>,
    shell: State<'_, PhoneShell>,
    id: String,
    pin: Option<String>,
    prompt: String,
    cancel: String,
) -> Result<confirm::TieOutcome, PhoneError> {
    let home = shell.phone.proxy().home_on_screen();
    let entry = shell.phone.entry(&id)?;
    if shell.phone.showing() != Some(entry.home.hub) {
        return Err(PhoneError::NotFound);
    }
    let outcome = confirm::tie(&app, shell.phone.proxy(), &entry, home, pin, prompt, cancel).await;
    shell.phone.refresh();
    Ok(outcome)
}

/// `phone_invitation_paste`: "I have an invitation", pasted by the person.
/// Only read: nothing is sent before "Open". The page keeps nothing.
#[tauri::command]
pub fn phone_invitation_paste(
    shell: State<'_, PhoneShell>,
    link: String,
) -> Result<Arrival, PhoneError> {
    Ok(shell.phone.arrive(&link))
}

/// `phone_invitation_open`: "Open" (or again after it could not reach the
/// home): asks what the invitation is for. The view says how it went.
#[tauri::command]
pub async fn phone_invitation_open(
    shell: State<'_, PhoneShell>,
    id: String,
) -> Result<(), PhoneError> {
    shell.phone.open_invitation(&id).await
}

/// `phone_invitation_join`: "Join" (or again after it could not reach the
/// home): keeps this phone's key and answers. The view shows the number.
#[tauri::command]
pub async fn phone_invitation_join(
    shell: State<'_, PhoneShell>,
    id: String,
) -> Result<(), PhoneError> {
    shell.phone.join_invitation(&id).await
}

/// `phone_invitation_dismiss`: "Not now", or the page showed how it ended.
#[tauri::command]
pub async fn phone_invitation_dismiss(
    shell: State<'_, PhoneShell>,
    id: String,
) -> Result<(), PhoneError> {
    shell.phone.dismiss_invitation(&id).await
}

/// `phone_vibrate`: two short vibrations as the doorbell's notice shows with
/// VESTA on screen (`web/src/phone/doorbell.ts`), through the panel
/// plugin: on Android the phone's settings for a notification's vibration
/// apply (`Vibration.kt`), on iOS it is Apple's brief vibration
/// (`PanelPlugin.swift`). Nothing on a computer. Never an error: it is only
/// a nudge, and the notice shows either way.
#[tauri::command]
pub async fn phone_vibrate<R: Runtime>(app: AppHandle<R>) {
    #[cfg(mobile)]
    {
        // The plugin call waits for the native side's answer: off the
        // async workers.
        let vibrated = tokio::task::spawn_blocking(move || {
            app.try_state::<tauri_plugin_vesta_panel::Panel<R>>()
                .map(|native| native.vibrate())
        })
        .await;
        if let Ok(Some(Err(error))) = vibrated {
            tracing::debug!(%error, "could not vibrate");
        }
    }
    #[cfg(not(mobile))]
    drop(app);
}

/// `phone_dismiss`: the page showed how the last join went.
#[tauri::command]
pub fn phone_dismiss(shell: State<'_, PhoneShell>) -> Result<(), PhoneError> {
    shell.phone.dismiss();
    Ok(())
}

#[cfg(test)]
mod invite_tests;
#[cfg(test)]
mod log_search;
#[cfg(test)]
mod tests;
