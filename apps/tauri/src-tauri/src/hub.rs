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
//! - On Android the hub outlives its window: a foreground service keeps the
//!   process running while the hub runs (`crate::android_home`), with the
//!   locks the link needs with the screen off.
//! - Development only: a debug desktop build started with
//!   `VESTA_DEV_HOME=<folder>` runs the home kept in that folder instead of
//!   the app's data folder, keeps nothing in the window's web storage
//!   (which it would otherwise share with the installed app) and logs a
//!   one-time sign-in link for a browser on this machine, as `vesta-hubd`
//!   does. Release builds ignore it.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Context;
use tauri::async_runtime::{self, JoinHandle};
use tauri::{AppHandle, AssetResolver, Manager, Runtime, Url};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use vesta_core::PhoneLink;
use vesta_drivers::Registry;
use vesta_hub::{
    ApiAuth, HomeFolder, Hub, HubOptions, LOGIN_CODE_TTL, LoginCodes, UiAsset, UiAssets,
    bind_loopback,
};
use vesta_link::away::{RELAYS_ENV, RelayList, default_for_build};
use vesta_link::lookup::{Announcer, Mdns};
use vesta_link::{LinkHost, LinkOptions};

use crate::panel::Panel;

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

/// The running Hub, kept as app state until exit.
pub struct InProcessHub {
    running: Mutex<Option<Running>>,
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

/// Starts the Hub. `on_stopped` runs (on a blocking thread) once it has
/// stopped, whether it was asked to or failed on its own.
pub fn start<R: Runtime>(
    app: &AppHandle<R>,
    on_stopped: impl FnOnce() + Send + 'static,
) -> anyhow::Result<InProcessHub> {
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
    let home = HomeFolder::load(&data_dir)?;
    let dev_url = tauri::is_dev()
        .then(|| app.config().build.dev_url.clone())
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

    let mut options = HubOptions {
        auth: ApiAuth::Sessions,
        ..HubOptions::default()
    };
    match &dev_url {
        Some(dev_url) => options.allowed_origins = vec![dev_url.origin().ascii_serialization()],
        None => options.ui = Some(Arc::new(EmbeddedUi::new(app.asset_resolver()))),
    }

    let (hub, listener, link) = async_runtime::block_on(async {
        let (hub, link) = start_home(home, options, Arc::new(Mdns::new())).await?;
        let listener = match &dev_url {
            Some(_) => bind_loopback(dev_hub_addr()?).await.context(
                "is another app or `vesta-hubd --port 8181` running? \
                 Stop it or set VESTA_HUB_ORIGIN for both the app and the dev server",
            ),
            None => bind_remembered(&data_dir).await,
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

    let (stop, stopped) = oneshot::channel::<()>();
    let kept = link.clone();
    let task = async_runtime::spawn(async move {
        let served = hub
            .serve(listener, async move {
                // A dropped sender also stops the Hub.
                let _ = stopped.await;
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
        // Without waiting for it: `on_stopped` may call into the platform.
        drop(async_runtime::spawn_blocking(on_stopped));
        served
    });
    let hub = InProcessHub {
        running: Mutex::new(Some(Running { stop, task })),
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
) -> anyhow::Result<(Hub, Option<Arc<LinkHost>>)> {
    let link = start_link(&home, announcer).await;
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
    let hub = match home.start(&Registry::builtin(), options).await {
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
    Ok((hub.with_accounts(vesta_drivers::account_providers()), link))
}

/// Starts the home's link to its phones, kept in the home's folder, as
/// `vesta-hubd --home` does: the folder for its owner only and never one
/// used with sign-in off ([`HomeFolder::prepare`]), the name phones hear
/// ([`HomeFolder::name_for_phones`]), announced on the home network by
/// `announcer` (multicast DNS in the app). `None` when it cannot start:
/// the home runs without phones (AGENTS.md rule 7), and the log says why.
async fn start_link(home: &HomeFolder, announcer: Arc<dyn Announcer>) -> Option<Arc<LinkHost>> {
    let started = async {
        HomeFolder::prepare(home.dir())?;
        let mut options = LinkOptions::new(home.dir(), home.name_for_phones());
        options.announcer = Some(announcer);
        options.away = relays_for_this_build();
        options.away_switched_off = !vesta_hub::read_away_choice(&home.away_path()).on;
        options.measure = crate::measure_for_this_build();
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
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn is_running(&self) -> bool {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|running| !running.task.inner().is_finished())
    }

    /// Stops the Hub gracefully (open requests finish, devices stop).
    pub fn stop(&self) {
        let running = self
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(Running { stop, task }) = running else {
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
/// Hub. Only exact file names are looked up: the Hub does its own SPA
/// fallback, so a missing script is a 404 rather than `index.html`.
struct EmbeddedUi<R: Runtime> {
    resolver: AssetResolver<R>,
    files: HashSet<String>,
}

impl<R: Runtime> EmbeddedUi<R> {
    fn new(resolver: AssetResolver<R>) -> Self {
        let files = resolver
            .iter()
            .map(|(key, _)| key.trim_start_matches('/').to_owned())
            .collect();
        Self { resolver, files }
    }
}

impl<R: Runtime> UiAssets for EmbeddedUi<R> {
    fn get(&self, path: &str) -> Option<UiAsset> {
        if !self.files.contains(path) {
            return None;
        }
        let asset = self.resolver.get(path.to_owned())?;
        let mime = if path.ends_with(".html") || path.ends_with(".js") || path.ends_with(".css") {
            // Name the charset explicitly; Tauri's types omit it.
            vesta_hub::mime_for(path).to_owned()
        } else {
            asset.mime_type
        };
        Some(UiAsset {
            bytes: asset.bytes.into(),
            mime,
        })
    }

    /// Tauri's IPC tries a custom-protocol `fetch` first (`ipc://localhost`,
    /// `http://ipc.localhost` on Windows) and falls back to `postMessage`.
    fn extra_connect_src(&self) -> &[&'static str] {
        &["ipc:", "http://ipc.localhost"]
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
