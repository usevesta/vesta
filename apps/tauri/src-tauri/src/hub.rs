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
//!   memory, so nothing done there reaches the real home.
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
//!   process running while the hub runs (`crate::android_home`).

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Context;
use tauri::async_runtime::{self, JoinHandle};
use tauri::{AppHandle, AssetResolver, Manager, Runtime, Url};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use vesta_drivers::Registry;
use vesta_hub::{ApiAuth, HomeFolder, HubOptions, LoginCodes, UiAsset, UiAssets, bind_loopback};

use crate::panel::Panel;

/// Where the dev Hub listens unless `VESTA_HUB_ORIGIN` says otherwise.
/// Must match the default in `web/vite.config.ts`.
const DEV_HUB_ORIGIN: &str = "http://127.0.0.1:8181";
/// Remembers the release port between runs (see the module docs).
const PORT_FILE: &str = "panel-port";
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// The running Hub, kept as app state until exit.
pub struct InProcessHub {
    running: Mutex<Option<Running>>,
    codes: LoginCodes,
    origin: PanelOrigin,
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
    let data_dir = app.path().app_data_dir().context("no app data directory")?;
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

    let (hub, listener) = async_runtime::block_on(async {
        // Everything the panel changes (the screen, the scenes, the things,
        // the home's name, the settings PIN with its count of wrong guesses)
        // is saved in the app's private data folder. A PIN file the app cannot read
        // does not stop the panel: only the PIN stays locked. (Phones
        // themselves need the link, which is not wired into the app yet:
        // `HubOptions::phone_link`.)
        let hub = home.start(&Registry::builtin(), options).await?;
        // The apps this build can bring things in from: none unless one is
        // registered (`vesta_drivers::account_providers`). Never the
        // made-up one: the sample home is the panel's own.
        let hub = hub.with_accounts(vesta_drivers::account_providers());
        let listener = match &dev_url {
            Some(_) => bind_loopback(dev_hub_addr()?).await.context(
                "is another app or `vesta-hubd --port 8181` running? \
                 Stop it or set VESTA_HUB_ORIGIN for both the app and the dev server",
            )?,
            None => bind_remembered(&data_dir).await?,
        };
        anyhow::Ok((hub, listener))
    })?;
    let codes = hub
        .login_codes()
        .context("the in-process hub must use sessions")?;
    let origin = match dev_url {
        Some(dev_url) => PanelOrigin::DevServer(dev_url),
        None => PanelOrigin::Local(listener.local_addr()?),
    };

    let (stop, stopped) = oneshot::channel::<()>();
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
        // Without waiting for it: `on_stopped` may call into the platform.
        drop(async_runtime::spawn_blocking(on_stopped));
        served
    });
    Ok(InProcessHub {
        running: Mutex::new(Some(Running { stop, task })),
        codes,
        origin,
    })
}

impl InProcessHub {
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
