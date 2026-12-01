//! The Hub, in-process (`--features hub`): the wall tablet, or a desktop
//! acting as the panel.
//!
//! - Runs the home kept in the app data directory
//!   ([`vesta_hub::HomeFolder`]: `config.json`, `dashboard.json`,
//!   `scenes.json`, `state/`, `settings-pin.json`). A fresh installation has none of them: it is a
//!   real, empty home that is not set up, and the panel shows the first run
//!   (`docs/architecture/first-run.md`). Each file is written when first
//!   saved. The sample home is not the hub's: the first run offers it
//!   ("Look around with a sample home first") and the panel shows it from
//!   memory, so nothing done there reaches the real home (nor its phones).
//! - Phones: starts the home's link to them in the same folder, as
//!   `vesta-hubd --home` does (`vesta-link`: the home's key, its phones,
//!   the port the link listens on, the lookup secret), announced on the
//!   home network with multicast DNS. The Hub serves its API on the
//!   streams paired phones open and tells the link the home's name as it
//!   changes; the link stops with the Hub. If the link cannot start (the
//!   folder cannot be written, another hub holds it, a damaged list of
//!   phones), the home runs without it (AGENTS.md rule 7), the panel says
//!   phones cannot be added right now, and the log says why.
//! - Release: listens on `127.0.0.1` (the port of the last run when it is
//!   free, so the page origin and its per-screen settings survive a
//!   restart; any free port otherwise) and serves the bundled UI and the
//!   API on that one origin.
//! - Development (`pnpm tauri dev`): listens where the Vite dev server
//!   proxies `/api` (`VESTA_HUB_ORIGIN`, default `http://127.0.0.1:8181`)
//!   and allows the dev server's exact origin.
//! - Always with sessions: the panel window first opens a one-time login
//!   URL, so no secret ever reaches JavaScript. A window opened again later
//!   (Android may destroy it while the hub keeps running) gets a fresh code.
//! - One per process ([`home`]): whoever comes first starts it, and
//!   whoever comes next uses the one running. On the wall tablet that is the
//!   panel (Tauri's setup) or the home's foreground service, which starts
//!   it without the panel when the tablet has started or after Android
//!   restarted the process (`crate::android_service`); the panel opened
//!   later attaches to it for its sign-in codes. It runs the same whoever
//!   started it: the same folder, the UI Tauri embedded at build time
//!   (from the generated context, not the running app), its link to phones.
//! - On Android the hub outlives its window: the foreground service keeps
//!   the process running while the hub runs (`crate::android_home`), with
//!   the locks the link needs with the screen off.
//! - Development only: a debug desktop build started with
//!   `VESTA_DEV_HOME=<folder>` runs the home kept in that folder instead of
//!   the app's data folder, keeps nothing in the window's web storage
//!   (which it would otherwise share with the installed app) and logs a
//!   one-time sign-in link for a browser on this machine, as `vesta-hubd`
//!   does. Release builds ignore it.

use std::borrow::Cow;
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, bail};
use tauri::async_runtime::{self, JoinHandle};
use tauri::utils::assets::{AssetKey, AssetsIter, CspHash};
use tauri::utils::mime_type::MimeType;
use tauri::{AppHandle, Manager, Runtime, Url};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use vesta_core::PhoneLink;
use vesta_drivers::Registry;
use vesta_hub::{
    ApiAuth, HomeFolder, Hub, HubOptions, LOGIN_CODE_TTL, LoginCodes, UiAsset, UiAssets,
    bind_loopback,
};
use vesta_link::away::{RELAYS_ENV, RelayList, default_for_build};
use vesta_link::lookup::{Announcer, Mdns};
use vesta_link::seal::KeySealer;
use vesta_link::{LinkHost, LinkOptions};

use crate::panel::Panel;

/// The wall tablet's own key sealed by the Android Keystore.
#[cfg(target_os = "android")]
pub(crate) mod android_seal;

/// The home's Matter controller (builds with the `matter` feature).
#[cfg(feature = "matter")]
mod matter;

/// Where the dev Hub listens unless `VESTA_HUB_ORIGIN` says otherwise.
/// Must match the default in `web/vite.config.ts`.
const DEV_HUB_ORIGIN: &str = "http://127.0.0.1:8181";
/// Remembers the release port between runs (see the module docs).
const PORT_FILE: &str = "panel-port";
/// For the Hub, open requests and the link to phones (whose goodbye on the
/// home network takes up to a second).
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// Development only: the folder of a home to run instead of the app's own
/// (see the module docs).
pub const DEV_HOME_ENV: &str = "VESTA_DEV_HOME";

/// The process's one home ([`home`]).
static HOME: OneHome<InProcessHub> = OneHome::new();

/// Who asks for the home (said in the log).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartedBy {
    /// The panel, as the app starts (Tauri's setup).
    Panel,
    /// The home's foreground service on the wall tablet
    /// (`crate::android_service`).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    Service,
}

/// The home the panel shows: the one running in this process, or one
/// started now from the app's data folder (or, in development, the
/// `VESTA_DEV_HOME` folder).
pub fn for_panel<R: Runtime>(app: &AppHandle<R>) -> anyhow::Result<Arc<InProcessHub>> {
    let data_dir = match dev_home() {
        Some(dir) => {
            tracing::warn!(
                dir = %dir.display(),
                "{DEV_HOME_ENV}: running the home kept in this folder, not the app's own \
                 (development only)"
            );
            dir
        }
        None => app.path().app_data_dir().context("no app data directory")?,
    };
    // On the wall tablet the home's key is sealed by the Keystore, which
    // the panel reaches through its plugin (`android_seal`).
    #[cfg(target_os = "android")]
    let sealer = Some(android_seal::from_panel(app));
    #[cfg(not(target_os = "android"))]
    let sealer = None;
    home(&data_dir, StartedBy::Panel, sealer)
}

/// The home kept in `data_dir`, running in this process: the one already
/// running, whoever started it, or one started now. Never a second one: a
/// start waits for one in progress and uses it, and waits for one that is
/// stopping to be gone (its folder, port and link free) before starting.
/// `sealer`: what seals the home's key at rest, where the platform has a
/// keystore for it (the Android wall tablet); `None` keeps it a `0600`
/// file.
pub fn home(
    data_dir: &Path,
    by: StartedBy,
    sealer: Option<Arc<dyn KeySealer>>,
) -> anyhow::Result<Arc<InProcessHub>> {
    HOME.get_or_start(data_dir, by, || start(data_dir, sealer))
}

/// The home running in this process, if one runs.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn running() -> Option<Arc<InProcessHub>> {
    HOME.running()
}

/// Stops the home of this process, if it has one, and waits for it to be
/// gone (see [`InProcessHub::stop`]).
pub fn stop() {
    if let Some(home) = HOME.last() {
        home.stop();
    }
}

/// What [`OneHome`] needs to know of a home.
pub(crate) trait Home {
    /// Started, and neither stopped nor failed.
    fn is_running(&self) -> bool;
    /// Waits up to `timeout` for it to be gone; whether it is.
    fn wait_until_stopped_for(&self, timeout: Duration) -> bool;
}

/// At most one home at a time, whoever asks: the panel or the service.
pub(crate) struct OneHome<T> {
    /// Held while a home starts, so whoever asks meanwhile waits for it.
    slot: Mutex<Option<Started<T>>>,
}

struct Started<T> {
    home: Arc<T>,
    data_dir: PathBuf,
    by: StartedBy,
}

impl<T: Home> OneHome<T> {
    pub(crate) const fn new() -> Self {
        Self {
            slot: Mutex::new(None),
        }
    }

    /// The running home, or the one `start` starts now (see [`home`]). A
    /// start that fails keeps nothing: the next one tries again.
    pub(crate) fn get_or_start(
        &self,
        data_dir: &Path,
        by: StartedBy,
        start: impl FnOnce() -> anyhow::Result<T>,
    ) -> anyhow::Result<Arc<T>> {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(started) = slot.as_ref() {
            if started.home.is_running() {
                if !same_folder(&started.data_dir, data_dir) {
                    // Both come from the app's data folder: never expected.
                    tracing::error!(
                        running = %started.data_dir.display(),
                        asked = %data_dir.display(),
                        "the home runs from another folder than the one asked for; using it"
                    );
                }
                tracing::info!(
                    started_by = ?started.by,
                    "the home is running already: the {} uses it",
                    by.name()
                );
                return Ok(Arc::clone(&started.home));
            }
            if !started.home.wait_until_stopped_for(STOP_TIMEOUT) {
                bail!("the home is still stopping; it cannot start again yet");
            }
        }
        *slot = None;
        let home = Arc::new(start()?);
        tracing::info!("the home is running, started by the {}", by.name());
        *slot = Some(Started {
            home: Arc::clone(&home),
            data_dir: data_dir.to_owned(),
            by,
        });
        Ok(home)
    }

    /// The home, if it runs.
    pub(crate) fn running(&self) -> Option<Arc<T>> {
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|started| &started.home)
            .filter(|home| home.is_running())
            .cloned()
    }

    /// The last home started, running or not.
    pub(crate) fn last(&self) -> Option<Arc<T>> {
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|started| Arc::clone(&started.home))
    }
}

impl StartedBy {
    fn name(self) -> &'static str {
        match self {
            Self::Panel => "panel",
            Self::Service => "home's service",
        }
    }
}

/// The same folder, however it was written (`/data/user/0/<app>` and
/// `/data/data/<app>` are one on Android).
fn same_folder(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// A running Hub with its link to phones: the process's one home
/// ([`home`]), until it stops.
pub struct InProcessHub {
    running: Mutex<Option<Running>>,
    /// `true` once it has stopped (asked to, or failed), its link too.
    stopped: watch::Receiver<bool>,
    codes: LoginCodes,
    origin: PanelOrigin,
    /// The home's link to its phones, while it runs.
    link: Option<Arc<LinkHost>>,
}

struct Running {
    stop: oneshot::Sender<()>,
    task: JoinHandle<anyhow::Result<()>>,
}

/// Where the panel signs in.
enum PanelOrigin {
    /// The Hub's own origin (release): `http://127.0.0.1:<port>`.
    Local(SocketAddr),
    /// The app's dev server, which proxies `/api` to the Hub.
    DevServer(Url),
}

/// Starts the Hub kept in `data_dir`, with the UI Tauri embedded in the app
/// (or the dev server's, in development).
fn start(data_dir: &Path, sealer: Option<Arc<dyn KeySealer>>) -> anyhow::Result<InProcessHub> {
    let context = crate::context();
    let dev_url = tauri::is_dev()
        .then(|| context.config().build.dev_url.clone())
        .flatten();
    // Tauri's mobile dev mode loads dev server pages through its own
    // `http://tauri.localhost` proxy, which drops the login path, and the
    // dev server would send `/api` to the computer's loopback, not to this
    // device. Fail loudly instead of showing a blank panel.
    #[cfg(target_os = "android")]
    if dev_url.is_some() {
        anyhow::bail!(
            "`tauri android dev` does not work with the in-process hub: build and install a debug \
             APK instead (README, \"Android\")"
        );
    }
    let ui = match dev_url {
        Some(_) => None,
        None => Some(Arc::new(EmbeddedUi::new(context)) as Arc<dyn UiAssets>),
    };
    start_with(data_dir, dev_url, ui, Arc::new(Mdns::new()), sealer)
}

/// [`start`], with what it takes from the build and the platform given.
fn start_with(
    data_dir: &Path,
    dev_url: Option<Url>,
    ui: Option<Arc<dyn UiAssets>>,
    announcer: Arc<dyn Announcer>,
    sealer: Option<Arc<dyn KeySealer>>,
) -> anyhow::Result<InProcessHub> {
    let home = HomeFolder::load(data_dir)?;
    let mut options = HubOptions {
        auth: ApiAuth::Sessions,
        ..HubOptions::default()
    };
    match &dev_url {
        Some(dev_url) => options.allowed_origins = vec![dev_url.origin().ascii_serialization()],
        None => options.ui = ui,
    }

    let (hub, listener, link) = async_runtime::block_on(async {
        let (hub, link) = start_home(home, options, announcer, sealer).await?;
        let listener = match &dev_url {
            Some(_) => bind_loopback(dev_hub_addr()?).await.context(
                "is another app or `vesta-hubd --port 8181` running? \
                 Stop it or set VESTA_HUB_ORIGIN for both the app and the dev server",
            ),
            None => bind_remembered(data_dir).await,
        };
        match listener {
            Ok(listener) => anyhow::Ok((hub, listener, link)),
            Err(error) => {
                drop(hub);
                if let Some(link) = link {
                    link.shutdown().await;
                }
                Err(error)
            }
        }
    })?;
    let codes = hub
        .login_codes()
        .context("the in-process hub must use sessions")?;
    let origin = match dev_url {
        Some(dev_url) => PanelOrigin::DevServer(dev_url),
        None => PanelOrigin::Local(listener.local_addr()?),
    };

    let (stop, asked_to_stop) = oneshot::channel::<()>();
    let (gone, stopped) = watch::channel(false);
    let kept = link.clone();
    let task = async_runtime::spawn(async move {
        let served = hub
            .serve(listener, async move {
                // A dropped sender also stops the Hub.
                let _ = asked_to_stop.await;
            })
            .await;
        if let Err(error) = &served {
            tracing::error!("the hub stopped: {error:#}");
        }
        // Phones go with the home: no more listening, no announcement,
        // and the folder is free for the next start.
        if let Some(link) = link {
            link.shutdown().await;
        }
        // The home is gone: a new one may start (`OneHome`), and the
        // wall tablet's service takes its notice away.
        gone.send_replace(true);
        served
    });
    let hub = InProcessHub {
        running: Mutex::new(Some(Running { stop, task })),
        stopped,
        codes,
        origin,
        link: kept,
    };
    if dev_home().is_some() {
        match hub.panel()? {
            Panel::Local(url) | Panel::DevServer(url) => tracing::info!(
                "{DEV_HOME_ENV}: to open the panel in a browser on this machine too, go to {url} \
                 (works once, within {} s; start the app again for another)",
                LOGIN_CODE_TTL.as_secs()
            ),
            Panel::Bundled => {}
        }
    }
    Ok(hub)
}

/// On desktops, `kill` (SIGTERM) and Ctrl-C (SIGINT) stop the app the way
/// closing its window does, so the Hub and the link to phones stop cleanly
/// (open requests finish, the home says goodbye on the home network)
/// instead of the process just ending.
#[cfg(all(desktop, unix))]
pub fn exit_on_signals<R: Runtime>(app: &AppHandle<R>) {
    use tokio::signal::unix::{SignalKind, signal};

    let app = app.clone();
    drop(async_runtime::spawn(async move {
        let (Ok(mut terminate), Ok(mut interrupt)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) else {
            tracing::warn!("cannot listen for stop signals: the app only stops from its window");
            return;
        };
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        tracing::info!("asked to stop: stopping the home");
        app.exit(0);
    }));
}

/// `VESTA_DEV_HOME`, honoured only by debug builds on desktops (see the
/// module docs): the folder of a home to run instead of the app's own.
pub fn dev_home() -> Option<PathBuf> {
    if !cfg!(all(debug_assertions, desktop)) {
        return None;
    }
    std::env::var_os(DEV_HOME_ENV)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

/// The home kept in `home`'s folder, with its link to phones from the same
/// folder (see the module docs). Without the link the home runs all the
/// same; with it, the Hub serves the streams its phones open and the link
/// hears the home's name.
async fn start_home(
    home: HomeFolder,
    mut options: HubOptions,
    announcer: Arc<dyn Announcer>,
    sealer: Option<Arc<dyn KeySealer>>,
) -> anyhow::Result<(Hub, Option<Arc<LinkHost>>)> {
    #[cfg(feature = "matter")]
    let matter = matter::start(home.dir(), sealer.clone()).await;
    let link = start_link(&home, announcer, sealer).await;
    // Phones it keeps but cannot list now may be of people who live here:
    // the settings PIN then fails closed.
    let unlisted = link.is_none() && keeps_phones(home.dir());
    if let Some(link) = &link {
        options.phone_link = Some(Arc::clone(link) as Arc<dyn PhoneLink>);
    }
    // Everything the panel changes (the screen, the scenes, the things, the
    // home's name, the settings PIN with its count of wrong guesses) is
    // saved in the same folder. A PIN file the app cannot read does not
    // stop the panel: only the PIN stays locked.
    #[cfg_attr(not(feature = "matter"), allow(unused_mut))]
    let mut registry = Registry::builtin();
    #[cfg(feature = "matter")]
    if let Some(controller) = &matter {
        registry.register_matter(Arc::clone(controller));
    }
    let hub = match home.start(&registry, options).await {
        Ok(hub) => hub,
        Err(error) => {
            if let Some(link) = link {
                link.shutdown().await;
            }
            return Err(error);
        }
    };
    let hub = if unlisted {
        hub.with_unlisted_phones()
    } else {
        hub
    };
    // The apps this build can bring things in from: none unless one is
    // registered (`vesta_drivers::account_providers`). Never the made-up
    // one: the sample home is the panel's own.
    #[cfg_attr(not(feature = "matter"), allow(unused_mut))]
    let mut accounts = vesta_drivers::account_providers();
    // A device shared from another app with its number: offered by this
    // build until the panel has its own place for it (`matter.md`, step 3).
    #[cfg(feature = "matter")]
    accounts.extend(matter.map(vesta_drivers::matter_provider));
    Ok((hub.with_accounts(accounts), link))
}

/// Starts the home's link to its phones, kept in the home's folder, as
/// `vesta-hubd --home` does: the folder for its owner only and never one
/// used with sign-in off ([`HomeFolder::prepare`]), the name phones hear
/// ([`HomeFolder::name_for_phones`]), announced on the home network by
/// `announcer` (multicast DNS in the app). `None` when it cannot start:
/// the home runs without phones (AGENTS.md rule 7), and the log says why.
async fn start_link(
    home: &HomeFolder,
    announcer: Arc<dyn Announcer>,
    sealer: Option<Arc<dyn KeySealer>>,
) -> Option<Arc<LinkHost>> {
    let started = async {
        HomeFolder::prepare(home.dir())?;
        let mut options = LinkOptions::new(home.dir(), home.name_for_phones());
        options.announcer = Some(announcer);
        options.away = relays_for_this_build();
        options.away_switched_off = !vesta_hub::read_away_choice(&home.away_path()).on;
        options.measure = crate::measure_for_this_build();
        options.sealer = sealer;
        LinkHost::start(options)
            .await
            .context("could not start the link for phones")
    }
    .await;
    match started {
        Ok(link) => {
            tracing::info!("phones can be added to this home, and use it through the link");
            Some(Arc::new(link))
        }
        Err(error) => {
            tracing::error!(
                "phones cannot be added on this screen, and phones added before cannot reach \
                 the home, until this is fixed (the home itself runs): {error:#}"
            );
            None
        }
    }
}

/// The relays this build offers for use away from home
/// (`away-from-home.md`, section 8): what `VESTA_RELAYS` says (when the app
/// runs; on Android, when it was built too, since a tablet has no
/// environment of its own), else the default list in a release build and
/// none in a debug build. A value that is not a relay list offers none:
/// phones still use the home at home (AGENTS.md, rule 7).
fn relays_for_this_build() -> Option<RelayList> {
    let requested = std::env::var(RELAYS_ENV).ok();
    #[cfg(target_os = "android")]
    let requested = requested.or_else(|| option_env!("VESTA_RELAYS").map(str::to_owned));
    match default_for_build(!cfg!(debug_assertions), requested.as_deref()) {
        Ok(Some(relays)) => {
            tracing::info!(relays = ?relays.to_strings(), "this home offers use away from home");
            Some(relays)
        }
        Ok(None) => {
            tracing::info!("this build offers no relay: phones use this home at home only");
            None
        }
        Err(err) => {
            tracing::error!(
                "{RELAYS_ENV} must be `default`, `none` or https relay URLs ({err}): this home \
                 offers no relay, and phones use it at home only"
            );
            None
        }
    }
}

/// The folder holds a list of phones (or cannot tell): the home may have
/// phones of people who live here.
fn keeps_phones(dir: &Path) -> bool {
    dir.join(vesta_link::store::CLIENTS_FILE)
        .try_exists()
        .unwrap_or(true)
}

impl InProcessHub {
    /// The device's network changed (Android's callback): the home's link
    /// looks at its paths again at once.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub async fn network_change(&self) {
        if let Some(link) = &self.link {
            link.network_change().await;
        }
    }

    /// The page a panel window opens to sign in, with a fresh single-use
    /// code: for the first window and for any window opened again later.
    pub fn panel(&self) -> anyhow::Result<Panel> {
        let login = self.codes.issue()?.login_path();
        Ok(match &self.origin {
            PanelOrigin::DevServer(dev_url) => Panel::DevServer(dev_url.join(&login)?),
            PanelOrigin::Local(local) => {
                Panel::Local(Url::parse(&format!("http://{local}{login}"))?)
            }
        })
    }

    /// Whether the Hub is running (not stopped yet, and not failed).
    pub fn is_running(&self) -> bool {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|running| !running.task.inner().is_finished())
    }

    /// Returns once the Hub has stopped (asked to, or failed), its link
    /// too: the wall tablet's service waits here to take its notice away.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn wait_until_stopped(&self) {
        let mut stopped = self.stopped.clone();
        async_runtime::block_on(async move {
            // An error: the task is gone without saying so (it panicked).
            let _ = stopped.wait_for(|stopped| *stopped).await;
        });
    }

    /// Stops the Hub gracefully (open requests finish, devices stop, the
    /// link says goodbye), and returns once it has (within
    /// [`STOP_TIMEOUT`]), also when someone else asked first.
    pub fn stop(&self) {
        let running = self
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(Running { stop, task }) = running else {
            if !self.wait_until_stopped_for(STOP_TIMEOUT) {
                tracing::warn!("hub did not stop within {STOP_TIMEOUT:?}");
            }
            return;
        };
        let _ = stop.send(());
        // The timer must be created inside the runtime.
        let stopped =
            async_runtime::block_on(async move { tokio::time::timeout(STOP_TIMEOUT, task).await });
        match stopped {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => tracing::error!("hub stopped with an error: {error:#}"),
            Ok(Err(error)) => tracing::error!(%error, "hub task failed"),
            Err(_) => tracing::warn!("hub did not stop within {STOP_TIMEOUT:?}"),
        }
    }
}

impl Home for InProcessHub {
    fn is_running(&self) -> bool {
        InProcessHub::is_running(self)
    }

    fn wait_until_stopped_for(&self, timeout: Duration) -> bool {
        let mut stopped = self.stopped.clone();
        async_runtime::block_on(async move {
            // Stopped, or gone without saying so (it panicked): not timed out.
            tokio::time::timeout(timeout, stopped.wait_for(|stopped| *stopped))
                .await
                .is_ok()
        })
    }
}

/// `VESTA_HUB_ORIGIN` (shared with the Vite dev server) as a socket address.
fn dev_hub_addr() -> anyhow::Result<SocketAddr> {
    let origin = std::env::var("VESTA_HUB_ORIGIN").unwrap_or_else(|_| DEV_HUB_ORIGIN.to_owned());
    parse_hub_origin(&origin).with_context(|| format!("invalid VESTA_HUB_ORIGIN `{origin}`"))
}

fn parse_hub_origin(origin: &str) -> anyhow::Result<SocketAddr> {
    let url = Url::parse(origin)?;
    let host = url.host_str().context("no host")?;
    let ip = if host.eq_ignore_ascii_case("localhost") {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .parse()
            .context("expected http://127.0.0.1:<port>")?
    };
    let port = url.port_or_known_default().context("no port")?;
    Ok(SocketAddr::new(ip, port))
}

/// The port of the last run if it is free, any free port otherwise.
async fn bind_remembered(data_dir: &Path) -> anyhow::Result<TcpListener> {
    let port_file = data_dir.join(PORT_FILE);
    let remembered = std::fs::read_to_string(&port_file)
        .ok()
        .and_then(|text| text.trim().parse::<u16>().ok())
        .filter(|port| *port != 0);
    let any = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let listener = match remembered {
        Some(port) => match bind_loopback(SocketAddr::new(any.ip(), port)).await {
            Ok(listener) => listener,
            Err(error) => {
                tracing::info!("port {port} is taken ({error:#}); using another one");
                bind_loopback(any).await?
            }
        },
        None => bind_loopback(any).await?,
    };
    let port = listener.local_addr()?.port();
    if remembered != Some(port) {
        let saved = std::fs::create_dir_all(data_dir)
            .and_then(|()| std::fs::write(&port_file, port.to_string()));
        if let Err(error) = saved {
            tracing::warn!(%error, "could not remember the panel port");
        }
    }
    Ok(listener)
}

/// The frontend Tauri embedded at build time (`web/dist`), served by the
/// Hub, taken from the app's generated context ([`crate::context`]): the
/// same files the app's own asset resolver serves (no CSP is configured, so
/// it changes none), also when the service started the Hub before the app.
/// Only exact file names are looked up: the Hub does its own SPA fallback,
/// so a missing script is a 404 rather than `index.html`.
struct EmbeddedUi {
    assets: Box<dyn tauri::Assets<tauri::Wry>>,
    files: HashSet<String>,
}

impl EmbeddedUi {
    fn new(mut context: tauri::Context<tauri::Wry>) -> Self {
        let assets = context.set_assets(Box::new(NoAssets));
        let files = assets
            .iter()
            .map(|(key, _)| key.trim_start_matches('/').to_owned())
            .collect();
        Self { assets, files }
    }
}

impl UiAssets for EmbeddedUi {
    fn get(&self, path: &str) -> Option<UiAsset> {
        if !self.files.contains(path) {
            return None;
        }
        let bytes = self.assets.get(&AssetKey::from(path))?.into_owned();
        let mime = if path.ends_with(".html") || path.ends_with(".js") || path.ends_with(".css") {
            // Name the charset explicitly; Tauri's types omit it.
            vesta_hub::mime_for(path).to_owned()
        } else {
            // What Tauri's asset resolver says.
            MimeType::parse(&bytes, path)
        };
        Some(UiAsset {
            bytes: bytes.into(),
            mime,
        })
    }

    /// Tauri's IPC tries a custom-protocol `fetch` first (`ipc://localhost`,
    /// `http://ipc.localhost` on Windows) and falls back to `postMessage`.
    fn extra_connect_src(&self) -> &[&'static str] {
        &["ipc:", "http://ipc.localhost"]
    }
}

/// What the context the Hub took its UI from keeps: nothing (it is dropped).
struct NoAssets;

impl<R: Runtime> tauri::Assets<R> for NoAssets {
    fn get(&self, _key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        None
    }

    fn iter(&self) -> Box<AssetsIter<'_>> {
        Box::new(std::iter::empty())
    }

    fn csp_hashes(&self, _html_path: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_hub_origin_matches_the_vite_default() {
        let vite = include_str!("../../../../web/vite.config.ts");
        assert!(vite.contains(DEV_HUB_ORIGIN), "web/vite.config.ts");
        assert_eq!(
            parse_hub_origin(DEV_HUB_ORIGIN).unwrap(),
            "127.0.0.1:8181".parse().unwrap()
        );
        assert_eq!(
            parse_hub_origin("http://localhost:9000").unwrap(),
            "127.0.0.1:9000".parse().unwrap()
        );
        assert!(parse_hub_origin("http://example.com:9000").is_err());
        assert!(parse_hub_origin("not a url").is_err());
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("vesta-app-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_fresh_installation_is_a_real_empty_home() {
        // Nothing in the data folder: a real home, not set up, that saves
        // there. The sample home is no longer what it silently gets.
        let dir = temp_dir("home");
        let home = HomeFolder::load(&dir).unwrap();
        assert!(home.is_new());
        assert_eq!(home.config().setup, vesta_core::SetupState::Pending);
        assert!(home.config().devices.is_empty());
        assert!(home.dashboard().pages.is_empty());
        assert_eq!(
            home.driver_state(),
            vesta_hub::StateStorage::Dir(dir.join("state"))
        );
        assert_eq!(
            home.dashboard_store().path(),
            dir.join("dashboard.json").as_path()
        );
        assert_eq!(
            home.config_store().unwrap().path(),
            dir.join("config.json").as_path()
        );
        assert_eq!(
            home.pin_store().path(),
            dir.join("settings-pin.json").as_path()
        );
        // Scenes are kept with the home's other files, as before next to
        // the dashboard; a new home has none (no file).
        assert_eq!(home.scenes_path(), dir.join("scenes.json"));
        assert!(!home.scenes_path().exists());
        // What an earlier version left there (the port, a PIN chosen while
        // it showed the simulated home) does not make it a home, nor do the
        // hub's own files (a link's key, its phones, where it listens).
        std::fs::write(dir.join(PORT_FILE), "4242").unwrap();
        assert!(HomeFolder::load(&dir).unwrap().is_new());
        for name in [
            "settings-pin.json",
            "identity.key",
            "clients.json",
            "clients.lock",
            "link.json",
            "lookup.key",
        ] {
            std::fs::write(dir.join(name), "{}").unwrap();
        }
        let home = HomeFolder::load(&dir).unwrap();
        assert!(home.is_new());
        assert_eq!(home.config().setup, vesta_core::SetupState::Pending);

        // Half way through the first run: named, no screen yet.
        std::fs::write(
            dir.join("config.json"),
            r#"{ "schema_version": 1, "home_name": "Casa", "setup": "pending" }"#,
        )
        .unwrap();
        let home = HomeFolder::load(&dir).unwrap();
        assert!(!home.is_new());
        assert_eq!(home.config().name(), Some("Casa"));
        assert!(home.dashboard().pages.is_empty());

        // A home set up before the first run existed comes up set up, the
        // hub's own files around it or not.
        std::fs::write(dir.join("config.json"), vesta_drivers::demo::CONFIG).unwrap();
        std::fs::write(dir.join("dashboard.json"), vesta_drivers::demo::DASHBOARD).unwrap();
        let home = HomeFolder::load(&dir).unwrap();
        assert!(!home.is_new());
        assert!(home.config().setup.is_done());
        assert!(!home.dashboard().pages.is_empty());

        // A broken file is an error, never replaced by a new home.
        std::fs::write(dir.join("dashboard.json"), "{}").unwrap();
        assert!(HomeFolder::load(&dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn sessions() -> HubOptions {
        HubOptions {
            auth: ApiAuth::Sessions,
            ..HubOptions::default()
        }
    }

    /// What the home is announced under, from the secret in its folder.
    fn lookup_name(dir: &Path) -> vesta_link::lookup::LookupName {
        let bytes: [u8; 32] = std::fs::read(dir.join(vesta_link::store::LOOKUP_FILE))
            .unwrap()
            .try_into()
            .unwrap();
        vesta_link::lookup::LookupSecret::from_bytes(bytes).name()
    }

    /// The app runs the home's link to phones from the home's own folder,
    /// as `vesta-hubd --home` does: the link's files next to the home's
    /// (none of which counts as a home), the Hub serving the phones'
    /// streams, the home announced on the link's port; stopping says
    /// goodbye and frees the folder for the next start.
    #[tokio::test]
    async fn the_home_starts_its_link_to_phones_in_its_folder() {
        use vesta_link::lookup::MemoryNetwork;
        use vesta_link::store::{IDENTITY_FILE, LINK_FILE, LOCK_FILE, LOOKUP_FILE};

        let dir = temp_dir("link");
        let network = MemoryNetwork::new();
        let (hub, link) = start_home(
            HomeFolder::load(&dir).unwrap(),
            sessions(),
            Arc::new(network.clone()),
            None,
        )
        .await
        .unwrap();
        let link = link.expect("the link starts with the home");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "it holds the home's key");
        }
        for name in [IDENTITY_FILE, LOCK_FILE, LINK_FILE, LOOKUP_FILE] {
            assert!(dir.join(name).is_file(), "{name}");
        }
        assert!(HomeFolder::load(&dir).unwrap().is_new(), "still a new home");
        assert!(
            link.api_streams().is_none(),
            "the hub serves the streams phones open"
        );
        let port = vesta_link::store::load_link_port(&dir).unwrap().unwrap();
        let announced = network.announced(&lookup_name(&dir));
        assert!(!announced.is_empty(), "announced on the home network");
        assert!(announced.iter().all(|addr| addr.port() == port));

        drop(hub);
        link.shutdown().await;
        drop(link);
        assert!(network.names().is_empty(), "goodbye on the home network");
        // Started again on the same folder: the same home, its link too.
        let (hub, link) = start_home(
            HomeFolder::load(&dir).unwrap(),
            sessions(),
            Arc::new(network.clone()),
            None,
        )
        .await
        .unwrap();
        let link = link.expect("the folder was freed");
        assert!(!network.announced(&lookup_name(&dir)).is_empty());
        drop(hub);
        link.shutdown().await;
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// When the link cannot start, the home runs without phones (AGENTS.md
    /// rule 7): another hub holding the folder, or a folder that
    /// `vesta-hubd --dev --data-dir` used with sign-in off.
    #[tokio::test]
    async fn the_home_runs_without_phones_when_its_link_cannot_start() {
        use vesta_link::lookup::MemoryNetwork;

        let network = MemoryNetwork::new();
        let held = temp_dir("held");
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(held.join(vesta_link::store::LOCK_FILE))
            .unwrap();
        lock.try_lock().unwrap();
        let (hub, link) = start_home(
            HomeFolder::load(&held).unwrap(),
            sessions(),
            Arc::new(network.clone()),
            None,
        )
        .await
        .unwrap();
        assert!(link.is_none(), "another hub holds the folder");
        assert!(hub.login_codes().is_some(), "the panel still signs in");
        assert!(network.names().is_empty(), "nothing announced");
        assert!(!keeps_phones(&held), "no list of phones there");
        drop((hub, lock));

        let marked = temp_dir("dev-only");
        std::fs::write(marked.join(HomeFolder::DEVELOPMENT_ONLY_FILE), "").unwrap();
        std::fs::write(marked.join(vesta_link::store::CLIENTS_FILE), "{}").unwrap();
        let (hub, link) = start_home(
            HomeFolder::load(&marked).unwrap(),
            sessions(),
            Arc::new(network.clone()),
            None,
        )
        .await
        .unwrap();
        assert!(link.is_none(), "a folder used with sign-in off");
        assert!(keeps_phones(&marked), "its phones may live here");
        assert!(!marked.join(vesta_link::store::IDENTITY_FILE).exists());
        drop(hub);
        for dir in [held, marked] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// A home for [`OneHome`]'s tests: running until told otherwise, gone
    /// once told so.
    struct FakeHome {
        by: StartedBy,
        running: std::sync::atomic::AtomicBool,
        gone: std::sync::atomic::AtomicBool,
    }

    impl Home for FakeHome {
        fn is_running(&self) -> bool {
            self.running.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn wait_until_stopped_for(&self, _timeout: Duration) -> bool {
            self.gone.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl FakeHome {
        fn stopping(&self) {
            self.running
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }

        fn gone(&self) {
            self.stopping();
            self.gone.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Starts a [`FakeHome`] for `by`, counted in `starts`, taking long
    /// enough that whoever asks meanwhile finds a start in progress.
    fn fake_start(
        by: StartedBy,
        starts: &std::sync::atomic::AtomicUsize,
    ) -> impl FnOnce() -> anyhow::Result<FakeHome> + '_ {
        move || {
            starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(50));
            Ok(FakeHome {
                by,
                running: true.into(),
                gone: false.into(),
            })
        }
    }

    const FOLDER: &str = "/data/user/0/com.usevesta.app";

    fn starts(count: &std::sync::atomic::AtomicUsize) -> usize {
        count.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The tablet started (or Android restarted the process): the service
    /// starts the home, and the panel opened later uses that one.
    #[test]
    fn the_panel_uses_the_home_the_service_started() {
        let one = OneHome::new();
        let count = std::sync::atomic::AtomicUsize::new(0);
        let folder = Path::new(FOLDER);
        let service = one
            .get_or_start(
                folder,
                StartedBy::Service,
                fake_start(StartedBy::Service, &count),
            )
            .unwrap();
        let panel = one
            .get_or_start(
                folder,
                StartedBy::Panel,
                fake_start(StartedBy::Panel, &count),
            )
            .unwrap();
        assert!(Arc::ptr_eq(&service, &panel));
        assert_eq!(panel.by, StartedBy::Service);
        assert_eq!(starts(&count), 1);
        assert!(
            one.running()
                .is_some_and(|home| Arc::ptr_eq(&home, &service))
        );
    }

    /// The panel opened first: the service it starts uses the panel's home.
    #[test]
    fn the_service_uses_the_home_the_panel_started() {
        let one = OneHome::new();
        let count = std::sync::atomic::AtomicUsize::new(0);
        let folder = Path::new(FOLDER);
        let panel = one
            .get_or_start(
                folder,
                StartedBy::Panel,
                fake_start(StartedBy::Panel, &count),
            )
            .unwrap();
        let service = one
            .get_or_start(
                folder,
                StartedBy::Service,
                fake_start(StartedBy::Service, &count),
            )
            .unwrap();
        assert!(Arc::ptr_eq(&service, &panel));
        assert_eq!(service.by, StartedBy::Panel);
        assert_eq!(starts(&count), 1);
    }

    /// Both at once (VESTA as the Home screen after a crash: Android
    /// restarts the service and opens the panel in the same second): one
    /// home, whoever wins; the others wait for its start and use it.
    #[test]
    fn a_panel_and_a_service_starting_at_once_start_one_home() {
        let one = OneHome::new();
        let count = std::sync::atomic::AtomicUsize::new(0);
        let folder = Path::new(FOLDER);
        let ready = std::sync::Barrier::new(8);
        let homes: Vec<Arc<FakeHome>> = std::thread::scope(|scope| {
            let asking: Vec<_> = (0..8)
                .map(|i| {
                    let by = if i % 2 == 0 {
                        StartedBy::Panel
                    } else {
                        StartedBy::Service
                    };
                    let (one, count, ready) = (&one, &count, &ready);
                    scope.spawn(move || {
                        ready.wait();
                        one.get_or_start(folder, by, fake_start(by, count)).unwrap()
                    })
                })
                .collect();
            asking
                .into_iter()
                .map(|asked| asked.join().unwrap())
                .collect()
        });
        assert_eq!(starts(&count), 1, "one home started");
        assert!(homes.iter().all(|home| Arc::ptr_eq(home, &homes[0])));
    }

    /// A home that stopped is started again by whoever asks next, but never
    /// beside one still stopping (its folder, port and link still held).
    #[test]
    fn a_home_starts_again_only_once_the_last_one_is_gone() {
        let one = OneHome::new();
        let count = std::sync::atomic::AtomicUsize::new(0);
        let folder = Path::new(FOLDER);
        let first = one
            .get_or_start(
                folder,
                StartedBy::Service,
                fake_start(StartedBy::Service, &count),
            )
            .unwrap();
        first.stopping();
        assert!(one.running().is_none());
        let refused = one.get_or_start(
            folder,
            StartedBy::Panel,
            fake_start(StartedBy::Panel, &count),
        );
        assert!(refused.is_err(), "still stopping");
        assert_eq!(starts(&count), 1);
        assert!(one.last().is_some_and(|home| Arc::ptr_eq(&home, &first)));

        first.gone();
        let second = one
            .get_or_start(
                folder,
                StartedBy::Panel,
                fake_start(StartedBy::Panel, &count),
            )
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(second.by, StartedBy::Panel);
        assert_eq!(starts(&count), 2);
    }

    /// A home that cannot start (a damaged file) is not kept: nothing says
    /// it runs, and the next one to ask tries again.
    #[test]
    fn a_home_that_cannot_start_is_not_kept() {
        let one: OneHome<FakeHome> = OneHome::new();
        let count = std::sync::atomic::AtomicUsize::new(0);
        let folder = Path::new(FOLDER);
        let failed = one.get_or_start(folder, StartedBy::Service, || {
            anyhow::bail!("config.json: not a home")
        });
        assert!(failed.is_err());
        assert!(one.running().is_none());
        assert!(one.last().is_none());
        one.get_or_start(
            folder,
            StartedBy::Panel,
            fake_start(StartedBy::Panel, &count),
        )
        .unwrap();
        assert_eq!(starts(&count), 1);
    }

    /// The real thing, as on the tablet: the service and the panel asking at
    /// once get one Hub (one link, announced once, one origin for the
    /// panel); stopped, it is gone (its link said goodbye) and the next
    /// start runs the same home again, link included.
    #[test]
    fn one_real_home_whoever_asks() {
        use vesta_link::lookup::MemoryNetwork;

        let dir = temp_dir("one-home");
        let network = MemoryNetwork::new();
        let one = OneHome::new();
        let count = std::sync::atomic::AtomicUsize::new(0);
        let ready = std::sync::Barrier::new(2);
        let ask = |by| {
            ready.wait();
            one.get_or_start(&dir, by, || {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                start_with(&dir, None, None, Arc::new(network.clone()), None)
            })
            .unwrap()
        };
        let (service, panel) = std::thread::scope(|scope| {
            let service = scope.spawn(|| ask(StartedBy::Service));
            let panel = scope.spawn(|| ask(StartedBy::Panel));
            (service.join().unwrap(), panel.join().unwrap())
        });
        assert!(Arc::ptr_eq(&service, &panel), "one hub");
        assert_eq!(starts(&count), 1);
        assert!(panel.is_running());
        assert!(panel.link.is_some(), "its link to phones runs");
        assert_eq!(network.names().len(), 1, "announced once");
        let Panel::Local(url) = panel.panel().unwrap() else {
            panic!("the panel signs in at the hub's own origin");
        };
        assert_eq!(url.host_str(), Some("127.0.0.1"));

        service.stop();
        assert!(!panel.is_running());
        assert!(panel.wait_until_stopped_for(Duration::ZERO), "gone");
        assert!(one.running().is_none());
        assert!(network.names().is_empty(), "goodbye on the home network");

        let again = one
            .get_or_start(&dir, StartedBy::Panel, || {
                start_with(&dir, None, None, Arc::new(network.clone()), None)
            })
            .unwrap();
        assert!(!Arc::ptr_eq(&again, &panel));
        assert!(again.link.is_some(), "the folder was free again");
        again.stop();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn reuses_the_last_port_when_free() {
        let dir = temp_dir("port");
        let first = bind_remembered(&dir).await.unwrap();
        let port = first.local_addr().unwrap().port();
        assert!(first.local_addr().unwrap().ip().is_loopback());
        assert_eq!(
            std::fs::read_to_string(dir.join(PORT_FILE)).unwrap(),
            port.to_string()
        );

        // Still taken by `first`: another port, remembered instead.
        let second = bind_remembered(&dir).await.unwrap();
        let other = second.local_addr().unwrap().port();
        assert_ne!(other, port);
        drop(first);
        drop(second);

        let third = bind_remembered(&dir).await.unwrap();
        assert_eq!(third.local_addr().unwrap().port(), other);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
