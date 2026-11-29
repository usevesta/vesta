//! `vesta-hubd`: the headless Hub, for Linux boxes without a screen and for
//! the development loop.
//!
//! ```sh
//! cargo run -p vesta-hubd -- --dev                      # simulated home, no sign-in, edits in memory
//! vesta-hubd --config config.json --dashboard dashboard.json --ui web/dist
//! vesta-hubd --config c.json --dashboard d.json --state-dir /var/lib/vesta/state
//! vesta-hubd tuya-import devices.json --out config.json # add Tuya devices (writes their keys!)
//! ```
//!
//! Listens on loopback only (`127.0.0.1:8080` by default). Logs go to
//! stderr; set `RUST_LOG` to change the level (e.g. `RUST_LOG=debug`).
//!
//! Without `--dev` the API needs a session: at start-up the hub logs a
//! one-time sign-in URL (single use, valid for 60 s) to open in a browser
//! on this machine. `--dev` turns sign-in off (development only).
//!
//! "Add a phone" in `--dev` uses a link that lives in memory
//! ([`vesta_hub::MemoryLink`]): the code on screen looks real but leads
//! nowhere, so two routes play the phone's part while a code is shown
//! (`409 no_window` otherwise). They only exist with `--dev`:
//!
//! ```sh
//! curl -X POST localhost:8080/api/v1/dev/phone-joined                       # "New phone" joins
//! curl -X POST localhost:8080/api/v1/dev/phone-joined -d '{"name":"Sam"}'   # with a name
//! curl -X POST localhost:8080/api/v1/dev/code-reused                        # "Someone else used this code"
//! ```
//!
//! The settings PIN of a `--dev` hub lives in memory too: none after a
//! restart.
//!
//! With `--data-dir DIR` phones are added for real (`vesta-link`): the hub
//! keeps its own key, the phones of the home and the hashed settings PIN
//! in DIR (owner-only) and listens for phones on the home network over an
//! encrypted, authenticated connection, on which it serves its API to them
//! with each phone's role (admin, member or guest; never a session, so
//! `--dev` does not open it up). Together with `--dev` it replaces the
//! simulated phones (and their two routes):
//!
//! ```sh
//! vesta-hubd --config config.json --dashboard dashboard.json --data-dir /var/lib/vesta
//! cargo run -p vesta-hubd -- --dev --data-dir /tmp/vesta-dev   # real pairing, simulated devices
//! ```

mod tuya_import;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;
use vesta_core::{Dashboard, HubConfig, Phone, PhoneRole, Timestamp};
use vesta_drivers::Registry;
use vesta_hub::JsonConfigStore;
use vesta_hub::JsonPinFile;
use vesta_hub::{
    ApiAuth, Hub, HubOptions, JsonFileStore, LOGIN_CODE_TTL, MemoryLink, StateStorage, UiFiles,
    bind_loopback,
};
use vesta_link::{LinkHost, LinkOptions};

/// The simulated home used by `--dev`. No secrets: every device uses the
/// `sim` driver.
const DEV_CONFIG: &str = vesta_drivers::demo::CONFIG;
const DEV_DASHBOARD: &str = vesta_drivers::demo::DASHBOARD;
/// The devices' state, next to the config file unless `--state-dir` says.
const DEFAULT_STATE_DIR: &str = "state";

#[derive(Debug, Parser)]
#[command(
    name = "vesta-hubd",
    version,
    about = "Headless VESTA hub",
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
struct Args {
    #[command(subcommand)]
    tool: Option<Tool>,

    /// Hub config (`config.json`).
    #[arg(
        long,
        value_name = "PATH",
        required_unless_present = "dev",
        conflicts_with = "dev"
    )]
    config: Option<PathBuf>,

    /// Dashboard (`dashboard.json`). Changes made on screen are saved back
    /// to this file.
    #[arg(
        long,
        value_name = "PATH",
        required_unless_present = "dev",
        conflicts_with = "dev"
    )]
    dashboard: Option<PathBuf>,

    /// Port to listen on; overrides `hub.port` from the config (default 8080).
    #[arg(long)]
    port: Option<u16>,

    /// Run the built-in simulated home (no hardware, no config files) with
    /// sign-in turned off. Development only. "Add a phone" is simulated:
    /// while a code is shown, `POST /api/v1/dev/phone-joined` (optional
    /// body `{"name":"..."}`) makes a phone join and
    /// `POST /api/v1/dev/code-reused` raises "Someone else used this code".
    #[arg(long)]
    dev: bool,

    /// Serve the wall-panel UI from DIR (a `web/dist` build) on the hub's
    /// own address.
    #[arg(long, value_name = "DIR")]
    ui: Option<PathBuf>,

    /// Another page origin that may use a session, exactly, e.g.
    /// `http://localhost:5173` for the Vite dev UI. Repeatable.
    #[arg(long, value_name = "ORIGIN", conflicts_with = "dev")]
    allow_origin: Vec<String>,

    /// Where devices keep what they must remember across restarts (e.g. a
    /// charger's last known hours): one JSON file per device, never
    /// secrets. Default: a `state` folder next to the config file. `--dev`
    /// keeps it in memory.
    #[arg(long, value_name = "DIR", conflicts_with = "dev")]
    state_dir: Option<PathBuf>,

    /// Where the hub keeps its own key, the phones added to the home and
    /// the settings PIN (created if missing, readable by its owner only).
    /// With it, phones can be added by scanning the code on a panel;
    /// without it, they cannot.
    #[arg(long, value_name = "DIR")]
    data_dir: Option<PathBuf>,

    /// What phones call this home when they are added.
    #[arg(long, value_name = "NAME", default_value = "Home")]
    home_name: String,
}

/// One-off tools; without one, the hub runs.
#[derive(Debug, Subcommand)]
enum Tool {
    /// Add Tuya devices from tinytuya's device list (`devices.json`) to a
    /// hub config. The config then holds each device's local key, which
    /// controls the device: keep it out of git, chats and screenshots.
    TuyaImport(tuya_import::TuyaImport),
}

fn read(path: &Path) -> anyhow::Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))
}

fn load(args: &Args) -> anyhow::Result<(HubConfig, Dashboard)> {
    let (config, config_source, dashboard, dashboard_source) = match (&args.config, &args.dashboard)
    {
        (Some(config), Some(dashboard)) => (
            read(config)?,
            config.display().to_string(),
            read(dashboard)?,
            dashboard.display().to_string(),
        ),
        _ => (
            DEV_CONFIG.to_owned(),
            "built-in dev config".to_owned(),
            DEV_DASHBOARD.to_owned(),
            "built-in dev dashboard".to_owned(),
        ),
    };
    let config =
        HubConfig::from_json(&config).with_context(|| format!("invalid {config_source}"))?;
    let dashboard =
        Dashboard::from_json(&dashboard).with_context(|| format!("invalid {dashboard_source}"))?;
    Ok((config, dashboard))
}

/// Where drivers keep their per-device state: `--state-dir`, else `state/`
/// next to the config file; in memory with `--dev`.
fn driver_state(args: &Args) -> StateStorage {
    match (&args.state_dir, &args.config) {
        (Some(dir), _) => StateStorage::Dir(dir.clone()),
        (None, Some(config)) => StateStorage::Dir(
            config
                .parent()
                .unwrap_or_else(|| Path::new(""))
                .join(DEFAULT_STATE_DIR),
        ),
        (None, None) => StateStorage::Memory,
    }
}

/// The phones of the simulated home: enough to try the list, renaming and
/// removing before anyone "joins".
fn dev_phones() -> MemoryLink {
    let now = Timestamp::now();
    let days_ago = |days: u64| {
        now.checked_sub(Duration::from_secs(days * 24 * 60 * 60))
            .unwrap_or(now)
    };
    MemoryLink::with_phones(vec![
        Phone {
            id: "phone-sam".to_owned(),
            name: "Sam's phone".to_owned(),
            role: PhoneRole::Admin,
            added_at: days_ago(40),
            expires_at: None,
            last_seen_at: Some(now),
            connected: true,
        },
        Phone {
            id: "tablet-kitchen".to_owned(),
            name: "Kitchen tablet".to_owned(),
            role: PhoneRole::Member,
            added_at: days_ago(12),
            expires_at: None,
            last_seen_at: Some(days_ago(2)),
            connected: false,
        },
    ])
}

fn options(args: &Args) -> anyhow::Result<HubOptions> {
    let ui = match &args.ui {
        Some(dir) => {
            let files = UiFiles::load_dir(dir)
                .with_context(|| format!("could not read the UI from {}", dir.display()))?;
            Some(Arc::new(files) as Arc<dyn vesta_hub::UiAssets>)
        }
        None => None,
    };
    let options = HubOptions {
        // Only `--dev` turns sign-in off.
        auth: if args.dev {
            ApiAuth::Disabled
        } else {
            ApiAuth::Sessions
        },
        allowed_origins: args.allow_origin.clone(),
        ui,
        driver_state: driver_state(args),
        ..HubOptions::default()
    };
    // Phones: the real link with `--data-dir` (started in `main`), the
    // simulated one with `--dev` alone; otherwise phones cannot be added
    // and the panel says so.
    Ok(if args.dev && args.data_dir.is_none() {
        options.with_simulated_phones(dev_phones())
    } else {
        options
    })
}

/// The settings PIN (hashed) lives next to the link's files.
const SETTINGS_PIN_FILE: &str = "settings-pin.json";

/// Creates the data directory, for its owner only (it holds the hub's key).
fn prepare_data_dir(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("could not protect {}", dir.display()))?;
    }
    Ok(())
}

/// Starts the home's side of the link (`vesta-link`): its key and its list
/// of phones live in `dir`.
async fn start_link(dir: &Path, home_name: &str) -> anyhow::Result<Arc<LinkHost>> {
    prepare_data_dir(dir)?;
    let host = LinkHost::start(LinkOptions::new(dir, home_name))
        .await
        .context("could not start the link for phones")?;
    tracing::info!(
        dir = %dir.display(),
        "phones can be added to this home, and use it through the link"
    );
    Ok(Arc::new(host))
}

/// `--dev` offers a made-up app, so "connect an app" can be tried without
/// an account; a real hub never does.
fn demo_accounts(dev: bool) -> Vec<Arc<dyn vesta_core::AccountProvider>> {
    if dev {
        vesta_drivers::demo_account_providers()
    } else {
        Vec::new()
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "cannot listen for Ctrl-C");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "cannot listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
    tracing::info!("shutting down");
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();
    if let Some(Tool::TuyaImport(import)) = &args.tool {
        return tuya_import::run(import).await;
    }

    let (mut config, dashboard) = load(&args)?;
    if let Some(port) = args.port {
        config.hub.port = port;
    }
    if args.dev {
        tracing::info!("running the simulated home (--dev)");
    }
    let mut options = options(&args)?;
    match &options.driver_state {
        StateStorage::Dir(dir) => {
            tracing::info!(dir = %dir.display(), "devices keep their state here")
        }
        StateStorage::Memory => tracing::info!("devices keep their state in memory (--dev)"),
    }
    let addr = SocketAddr::new(config.hub.bind_address, config.hub.port);

    let link = match &args.data_dir {
        Some(dir) => {
            let link = start_link(dir, &args.home_name).await?;
            if args.dev {
                // Sign-in is off, so any program on this machine can add a
                // phone (even one that can change settings) to this
                // directory's list.
                tracing::warn!(
                    dir = %dir.display(),
                    "--dev with --data-dir: phones can be added without signing in \
                     (development only). Never reuse this directory for a real home"
                );
            }
            options.phone_link = Some(Arc::clone(&link) as Arc<dyn vesta_core::PhoneLink>);
            Some(link)
        }
        None => None,
    };
    let mut hub = Hub::start(&config, dashboard, &Registry::builtin(), options).await?;
    if let Some(dir) = &args.data_dir {
        hub = hub.with_pin_store(JsonPinFile::new(dir.join(SETTINGS_PIN_FILE)))?;
    }
    // `--dev` keeps edits in memory: a restart resets the simulated home.
    if let Some(path) = &args.dashboard {
        hub = hub.with_dashboard_store(JsonFileStore::new(path));
    }
    // Devices added from the panel ("connect an app") are saved to the
    // config they belong to; `--dev` keeps them in memory too.
    if let Some(path) = &args.config {
        hub = hub.with_config_store(JsonConfigStore::new(path));
    }
    // Real apps are offered only where what they add is saved (`--config`):
    // the hub hides them while devices live in memory, as with `--dev`.
    hub = hub
        .with_accounts(vesta_drivers::account_providers())
        .with_demo_accounts(demo_accounts(args.dev));
    let listener = bind_loopback(addr).await?;
    if let Some(codes) = hub.login_codes() {
        let local = listener.local_addr()?;
        let path = codes.issue()?.login_path();
        tracing::info!(
            "to open the panel in a browser on this machine, go to http://{local}{path} \
             (works once, within {} s; restart the hub for a new one)",
            LOGIN_CODE_TTL.as_secs()
        );
        if args.ui.is_none() {
            tracing::info!(
                "no --ui: with the Vite dev UI, start the hub with \
                 --allow-origin http://localhost:5173 and open the same path there"
            );
        }
    }
    let served = hub.serve(listener, shutdown_signal()).await;
    if let Some(link) = link {
        link.shutdown().await;
    }
    served
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use clap::CommandFactory;

    use super::*;

    #[test]
    fn cli_is_consistent() {
        Args::command().debug_assert();
        assert!(Args::try_parse_from(["vesta-hubd", "--dev"]).is_ok());
        assert!(Args::try_parse_from(["vesta-hubd", "--dev", "--port", "9000"]).is_ok());
        assert!(
            Args::try_parse_from(["vesta-hubd", "--config", "c.json", "--dashboard", "d.json"])
                .is_ok()
        );
        assert!(Args::try_parse_from(["vesta-hubd"]).is_err());
        assert!(Args::try_parse_from(["vesta-hubd", "--config", "c.json"]).is_err());
        assert!(Args::try_parse_from(["vesta-hubd", "--dev", "--config", "c.json"]).is_err());
        assert!(
            Args::try_parse_from([
                "vesta-hubd",
                "--dev",
                "--allow-origin",
                "http://localhost:1"
            ])
            .is_err()
        );

        let import = Args::try_parse_from([
            "vesta-hubd",
            "tuya-import",
            "devices.json",
            "--out",
            "config.json",
            "--only",
            "Hall plug",
            "--only",
            "Robot",
            "--read-only",
            "--listen",
            "0",
            "--check",
        ])
        .unwrap();
        let Some(Tool::TuyaImport(import)) = import.tool else {
            panic!("expected tuya-import");
        };
        assert_eq!(import.only, ["Hall plug", "Robot"]);
        assert!(import.read_only && import.check);
        assert_eq!(import.listen, 0);
        assert!(Args::try_parse_from(["vesta-hubd", "tuya-import", "devices.json"]).is_err());
        assert!(
            Args::try_parse_from([
                "vesta-hubd",
                "--dev",
                "tuya-import",
                "devices.json",
                "--out",
                "c.json"
            ])
            .is_err()
        );
    }

    #[test]
    fn only_dev_offers_the_made_up_app() {
        let demo = vesta_drivers::DemoApp::ID;
        let offers = |dev| {
            demo_accounts(dev)
                .iter()
                .any(|provider| provider.info().id == demo)
        };
        assert!(offers(true));
        assert!(demo_accounts(false).is_empty());
    }

    #[test]
    fn sign_in_is_off_only_with_dev() {
        let dev = Args::try_parse_from(["vesta-hubd", "--dev"]).unwrap();
        let dev = options(&dev).unwrap();
        assert_eq!(dev.auth, ApiAuth::Disabled);
        // Simulated phones (and their dev routes) only with --dev.
        assert!(dev.phone_link.is_some() && dev.simulated_phones.is_some());
        let real = Args::try_parse_from([
            "vesta-hubd",
            "--config",
            "c.json",
            "--dashboard",
            "d.json",
            "--allow-origin",
            "http://localhost:5173",
        ])
        .unwrap();
        let options = options(&real).unwrap();
        assert_eq!(options.auth, ApiAuth::Sessions);
        assert_eq!(options.allowed_origins, ["http://localhost:5173"]);
        assert!(options.phone_link.is_none() && options.simulated_phones.is_none());
        assert!(options.ui.is_none());

        // `--dev --data-dir`: the real link replaces the simulated phones.
        let real_link =
            Args::try_parse_from(["vesta-hubd", "--dev", "--data-dir", "/nonexistent"]).unwrap();
        let options = super::options(&real_link).unwrap();
        assert!(options.phone_link.is_none() && options.simulated_phones.is_none());

        let missing_ui = Args::try_parse_from(["vesta-hubd", "--dev", "--ui", "/nonexistent"]);
        assert!(super::options(&missing_ui.unwrap()).is_err());
    }

    #[test]
    fn device_state_lives_next_to_the_config_unless_told() {
        let parse = |args: &[&str]| Args::try_parse_from(args).unwrap();
        let next_to = parse(&[
            "vesta-hubd",
            "--config",
            "/etc/vesta/config.json",
            "--dashboard",
            "/etc/vesta/dashboard.json",
        ]);
        assert_eq!(
            options(&next_to).unwrap().driver_state,
            StateStorage::Dir(PathBuf::from("/etc/vesta/state"))
        );
        let here = parse(&["vesta-hubd", "--config", "c.json", "--dashboard", "d.json"]);
        assert_eq!(
            driver_state(&here),
            StateStorage::Dir(PathBuf::from("state"))
        );
        let elsewhere = parse(&[
            "vesta-hubd",
            "--config",
            "c.json",
            "--dashboard",
            "d.json",
            "--state-dir",
            "/var/lib/vesta",
        ]);
        assert_eq!(
            driver_state(&elsewhere),
            StateStorage::Dir(PathBuf::from("/var/lib/vesta"))
        );
        // `--dev` keeps it in memory, and cannot be pointed at a folder.
        let dev = parse(&["vesta-hubd", "--dev"]);
        assert_eq!(options(&dev).unwrap().driver_state, StateStorage::Memory);
        assert!(Args::try_parse_from(["vesta-hubd", "--dev", "--state-dir", "/tmp/x"]).is_err());
    }

    #[test]
    fn dev_fixtures_describe_the_simulated_home() {
        let args = Args::try_parse_from(["vesta-hubd", "--dev"]).unwrap();
        let (config, dashboard) = load(&args).unwrap();
        assert!(config.hub.bind_address.is_loopback());
        assert_eq!(config.hub.port, 8080);
        assert!(config.devices.iter().all(|device| device.driver == "sim"));

        // Every target the dashboard uses exists in the simulated home.
        let registry = Registry::builtin();
        let mut targets = BTreeSet::new();
        for device in &config.devices {
            for endpoint in registry
                .build(device, &vesta_core::DriverContext::in_memory())
                .unwrap()
                .describe()
                .endpoints
            {
                targets.insert(format!("{}/{}", device.id, endpoint.id));
            }
        }
        let mut used = BTreeSet::new();
        let mut widget_types = BTreeSet::new();
        for page in &dashboard.pages {
            for widget in &page.widgets {
                widget_types.insert(widget.widget_type.as_str());
                if let Some(target) = &widget.target {
                    used.insert(target.to_string());
                }
            }
        }
        for event in &dashboard.kiosk.wake_on {
            used.insert(event.target.to_string());
        }
        for target in &used {
            assert!(targets.contains(target), "{target} is not in the dev home");
        }

        assert_eq!(dashboard.pages.len(), 4);
        assert_eq!(
            widget_types,
            BTreeSet::from([
                "camera-preview",
                "clock-weather",
                "cover-control",
                "door-button",
                "ev-charger",
                "fan-control",
                "light-control",
                "outlet-control",
                "robot-vacuum",
            ])
        );
        assert!(
            dashboard
                .kiosk
                .wake_on
                .iter()
                .any(|event| event.event == vesta_core::EventKind::DoorbellPressed)
        );
    }
}
