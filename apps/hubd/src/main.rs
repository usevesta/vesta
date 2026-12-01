//! `vesta-hubd`: the headless Hub, for Linux boxes without a screen and for
//! the development loop.
//!
//! **The simple way to run a home** is one folder for everything:
//!
//! ```sh
//! vesta-hubd --home /var/lib/vesta --ui web/dist         # then open the sign-in link it prints
//! ```
//!
//! An empty (or new) folder is a real home that is not set up yet: no
//! things, an empty screen, and the panel walks whoever opens it through
//! naming it, choosing the settings PIN, bringing things in and making the
//! screen (`docs/architecture/first-run.md`). Everything is saved in the
//! folder as it is first needed: `config.json`, `dashboard.json`,
//! `scenes.json`, `state/`, the settings PIN and the link's files (the hub's key, the phones), the
//! folder readable by its owner only. `--demo-app` also offers the made-up
//! "Demo app" in "Connect an app", to try that step where no real app is
//! offered; what it adds are simulated things, saved like any other.
//!
//! Hand-written files, for development and tests:
//!
//! ```sh
//! cargo run -p vesta-hubd -- --dev                      # simulated home, no sign-in, edits in memory
//! vesta-hubd --config config.json --dashboard dashboard.json --ui web/dist
//! vesta-hubd --config c.json --dashboard d.json --state-dir /var/lib/vesta/state
//! vesta-hubd tuya-import devices.json --out config.json # add Tuya devices (writes their keys!)
//! vesta-hubd v2c-hours --config config.json             # a V2C charger's hours in V2C's cloud (reads)
//! vesta-hubd clear-settings-pin --data-dir /var/lib/vesta  # a forgotten settings PIN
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
//! restart, and the panel may choose one although the simulated home
//! already has phones of people who live here (a real home with such
//! phones and no PIN file fails closed instead).
//!
//! With `--data-dir DIR` phones are added for real (`vesta-link`): the hub
//! keeps its own key, the phones of the home and the hashed settings PIN
//! in DIR (owner-only) and listens for phones on the home network over an
//! encrypted, authenticated connection, on which it serves its API to them
//! with each phone's role (admin, member or guest; never a session, so
//! `--dev` does not open it up). It also announces itself there with
//! multicast DNS, under a name only its phones can work out, so they find
//! it when its address changes. Together with `--dev` it replaces the
//! simulated phones (and their two routes):
//!
//! ```sh
//! vesta-hubd --config config.json --dashboard dashboard.json --data-dir /var/lib/vesta
//! cargo run -p vesta-hubd -- --dev --data-dir /tmp/vesta-dev   # real pairing, simulated devices
//! ```
//!
//! `--dev --data-dir` is real pairing with sign-in off: any program on this
//! machine could add a phone there, even one that can change settings. So
//! such a folder is marked as development-only (a `DEVELOPMENT-ONLY` file), a hub
//! with sign-in on refuses to start on it, and `--dev` only takes an empty
//! folder or one it marked itself, never a real home's.
//!
//! A forgotten settings PIN cannot be reset from the panel. With the hub
//! stopped, `vesta-hubd clear-settings-pin --data-dir DIR` clears it, so
//! that the next one can be chosen on the panel (every admin is told).
//! Deleting the file is not enough: a home with phones of people who live
//! here and no PIN file keeps the PIN locked (`docs/architecture/pairing.md`).

mod tuya_import;
mod v2c_hours;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;
use vesta_core::{Dashboard, HubConfig, Inviter, Phone, PhoneRole, Timestamp};
use vesta_drivers::Registry;
use vesta_hub::JsonConfigStore;
use vesta_hub::{AWAY_FILE, AwayChoice, NOTICES_FILE, read_away_choice};
use vesta_hub::{
    ApiAuth, HomeFolder, Hub, HubOptions, JsonFileStore, LOGIN_CODE_TTL, MemoryLink, StateStorage,
    UiFiles, bind_loopback,
};
use vesta_hub::{JsonPinFile, MemoryPinStore, PinRecord, PinStore};
use vesta_link::away::{RELAYS_ENV, RelayList, default_for_build};
use vesta_link::lookup::{Announcer, Mdns};
use vesta_link::{LinkHost, LinkOptions};

/// The simulated home used by `--dev`. No secrets: every device uses the
/// `sim` driver.
const DEV_CONFIG: &str = vesta_drivers::demo::CONFIG;
const DEV_DASHBOARD: &str = vesta_drivers::demo::DASHBOARD;
/// The devices' state, next to the config file unless `--state-dir` says.
const DEFAULT_STATE_DIR: &str = "state";
/// What phones are told the home is called while it has no name yet (a
/// new `--home`). Once it has one (the first run), phones that join hear
/// that, and phones added before learn it when they next connect.
const UNNAMED_HOME: &str = HomeFolder::UNNAMED_HOME;

#[derive(Debug, Parser)]
#[command(
    name = "vesta-hubd",
    version,
    about = "Headless VESTA hub. The simple way to run a home: --home DIR",
    long_about = "Headless VESTA hub.\n\nThe simple way to run a home: `vesta-hubd --home DIR --ui \
                  web/dist`, then open the sign-in link it prints and follow the screen. Everything \
                  is kept in DIR. --config and --dashboard run hand-written files instead (development).",
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
struct Args {
    #[command(subcommand)]
    tool: Option<Tool>,

    /// The simple way: run the home kept in DIR, with everything in it
    /// (its things, its screen, its scenes, the devices' state, the hub's
    /// key, the phones and the settings PIN). A new or empty folder is a new home:
    /// the panel walks you through setting it up. Created if missing,
    /// readable by its owner only.
    #[arg(
        long,
        value_name = "DIR",
        conflicts_with_all = ["config", "dashboard", "dev", "state_dir", "data_dir", "home_name"]
    )]
    home: Option<PathBuf>,

    /// Hub config (`config.json`), written by hand (or `--home` instead).
    #[arg(
        long,
        value_name = "PATH",
        required_unless_present_any = ["dev", "home"],
        conflicts_with = "dev"
    )]
    config: Option<PathBuf>,

    /// Dashboard (`dashboard.json`). Changes made on screen are saved back
    /// to this file.
    #[arg(
        long,
        value_name = "PATH",
        required_unless_present_any = ["dev", "home"],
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

    /// What phones that are added call this home while its config gives it
    /// no name. Otherwise they hear the config's name, as `/api/v1/home`
    /// says it (with `--home`, the name chosen on the panel).
    #[arg(long, value_name = "NAME", default_value = UNNAMED_HOME)]
    home_name: String,

    /// Also offer the made-up "Demo app" in "Connect an app" (simulated
    /// things, no account), to try bringing things in where no real app is
    /// offered. What it adds is saved in the home like anything else: for
    /// trying VESTA out, not for a real home. Always on with `--dev`.
    #[arg(long)]
    demo_app: bool,

    /// The relays phones use to reach this home away from home (it is then
    /// on by default; an admin switches it off in Settings, Phones):
    /// `default` (the project's list), `none`, or relay URLs separated by
    /// commas (a household's own relay). Unset: the default list in a
    /// release build, none in a debug build. `VESTA_RELAYS` says the same.
    /// With `--home` or `--data-dir` only.
    #[arg(long, value_name = "LIST")]
    relays: Option<String>,
}

/// One-off tools; without one, the hub runs.
#[derive(Debug, Subcommand)]
enum Tool {
    /// Add Tuya devices from tinytuya's device list (`devices.json`) to a
    /// hub config. The config then holds each device's local key, which
    /// controls the device: keep it out of git, chats and screenshots.
    TuyaImport(tuya_import::TuyaImport),
    /// Check a V2C charger's charging hours against V2C's cloud, for the
    /// supervised live test (the driver's README, "The live check"). Reads
    /// by default and changes nothing; `--watch` reads again and again;
    /// `--write-experiment` writes only after you type a word. The key is
    /// read from the hub's config file, never from the command line.
    V2cHours(v2c_hours::V2cHours),
    /// Forget the settings PIN of the home kept in DIR (a forgotten PIN),
    /// so the next one can be chosen on the wall panel. Stop the hub
    /// first. Every admin is told when the new one is chosen.
    ClearSettingsPin {
        /// The hub's `--data-dir`.
        #[arg(long, value_name = "DIR")]
        data_dir: PathBuf,
    },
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

/// `scenes.json`, in the same folder as the dashboard file.
fn scenes_path(dashboard: &Path) -> PathBuf {
    dashboard.with_file_name("scenes.json")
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
    let link = dev_phone_list();
    // Use away from home offered and on, as in a release: invitations need
    // it (`POST /api/v1/dev/invitations/{id}/answer` plays the invited
    // phone).
    link.offer_away(true);
    link
}

fn dev_phone_list() -> MemoryLink {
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
            invited_by: None,
            let_in_by: None,
        },
        Phone {
            id: "tablet-kitchen".to_owned(),
            name: "Kitchen tablet".to_owned(),
            role: PhoneRole::Member,
            added_at: days_ago(12),
            expires_at: None,
            last_seen_at: Some(days_ago(2)),
            connected: false,
            invited_by: None,
            let_in_by: None,
        },
        // Joined by invitation from away, invited and let in from Sam's
        // phone: "invited from" in the list, "Remove them too?" when Sam's
        // phone is removed.
        Phone {
            id: "phone-robin".to_owned(),
            name: "Robin's phone".to_owned(),
            role: PhoneRole::Member,
            added_at: days_ago(3),
            expires_at: None,
            last_seen_at: Some(days_ago(1)),
            connected: false,
            invited_by: Some(Inviter::Phone {
                id: "phone-sam".to_owned(),
            }),
            let_in_by: Some(Inviter::Phone {
                id: "phone-sam".to_owned(),
            }),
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
        // Simulated phones only (no household can be behind them): the
        // invitations' routes are on, for building their screens. Every
        // other hub keeps them off until rule 8 changes.
        HubOptions {
            invitations: true,
            ..options.with_simulated_phones(dev_phones())
        }
    } else {
        options
    })
}

/// The settings PIN (hashed) lives next to the link's files.
const SETTINGS_PIN_FILE: &str = HomeFolder::SETTINGS_PIN_FILE;
/// In a data directory used with `--dev`: what it says, and why a hub with
/// sign-in on will not use it ([`HomeFolder::prepare`] refuses it).
const DEV_ONLY_MARKER: &str = HomeFolder::DEVELOPMENT_ONLY_FILE;
const DEV_ONLY_TEXT: &str = "This folder was used by `vesta-hubd --dev --data-dir`, with sign-in \
off: any program on that machine could add phones to it, even ones that can change settings. \
A hub with sign-in on refuses to start on it. Use another folder for a real home.\n";

/// Creates the data directory, for its owner only (it holds the hub's key).
/// `dev`: sign-in is off, so the folder is marked development-only, and
/// only an empty folder or one marked before is taken. Without `dev`, a
/// marked folder is refused ([`HomeFolder::prepare`], as in the app).
fn prepare_data_dir(dir: &Path, dev: bool) -> anyhow::Result<()> {
    if !dev {
        return HomeFolder::prepare(dir);
    }
    std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("could not protect {}", dir.display()))?;
    }
    let marker = dir.join(DEV_ONLY_MARKER);
    let marked = marker
        .try_exists()
        .with_context(|| format!("could not read {}", dir.display()))?;
    if !marked {
        let used = std::fs::read_dir(dir)
            .with_context(|| format!("could not read {}", dir.display()))?
            .next()
            .is_some();
        if used {
            bail!(
                "{} already holds a home that was not run with --dev. --dev turns sign-in \
                 off, so it only uses an empty folder or one it marked itself \
                 ({DEV_ONLY_MARKER}): pick another folder for development",
                dir.display()
            );
        }
    }
    std::fs::write(&marker, DEV_ONLY_TEXT)
        .with_context(|| format!("could not write {}", marker.display()))
}

/// `vesta-hubd clear-settings-pin`: writes a record without a PIN, which
/// lets the panel choose a new one even though the home has phones. Only
/// with the hub stopped, and only in an existing data directory.
fn clear_settings_pin(dir: &Path) -> anyhow::Result<()> {
    if !dir.is_dir() {
        bail!("{} is not a hub's data folder", dir.display());
    }
    // The running hub holds this lock (`vesta-link`), and would overwrite
    // what is written here with what it remembers.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(vesta_link::store::LOCK_FILE))
        .with_context(|| format!("could not open {}", dir.display()))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            bail!("the hub is running on {}: stop it first", dir.display())
        }
        Err(std::fs::TryLockError::Error(error)) => {
            return Err(error).with_context(|| format!("could not lock {}", dir.display()));
        }
    }
    let file = JsonPinFile::new(dir.join(SETTINGS_PIN_FILE));
    file.save(&PinRecord::cleared())?;
    tracing::info!(
        file = %file.path().display(),
        "the settings PIN is cleared: start the hub and choose a new one on the wall panel \
         (\"Add a phone\", \"Someone who lives here\"); every admin is told"
    );
    Ok(())
}

/// Starts the home's side of the link (`vesta-link`): its key and its list
/// of phones live in `dir`. `announcer` announces the home on the home
/// network, so phones find it by name when its address changes (a new
/// lease after a power cut): multicast DNS in a real run, whichever way the
/// home is run. Without multicast the link runs anyway.
async fn start_link(
    dir: &Path,
    home_name: &str,
    dev: bool,
    away: Away,
    announcer: Arc<dyn Announcer>,
) -> anyhow::Result<Arc<LinkHost>> {
    prepare_data_dir(dir, dev)?;
    let mut options = LinkOptions::new(dir, home_name);
    options.announcer = Some(announcer);
    match &away.relays {
        Some(relays) if away.choice.on => tracing::info!(
            relays = ?relays.to_strings(),
            "phones can use this home away from home, through these relays"
        ),
        Some(_) => tracing::info!("away from home is switched off for this home"),
        None => tracing::info!("this build offers no relay: phones use this home at home only"),
    }
    options.away = away.relays;
    options.away_switched_off = !away.choice.on;
    // The owner's real test: a line every 10 s about each phone's path and
    // the home's network, only in a debug build run with VESTA_MEASURE=1.
    options.measure = vesta_link::measure::wanted(
        cfg!(debug_assertions),
        std::env::var(vesta_link::measure::MEASURE_ENV)
            .ok()
            .as_deref(),
    );
    if options.measure {
        tracing::info!("the measurement log is on (VESTA_MEASURE): a line every 10 s");
    }
    let host = LinkHost::start(options)
        .await
        .context("could not start the link for phones")?;
    tracing::info!(
        dir = %dir.display(),
        "phones can be added to this home, and use it through the link"
    );
    Ok(Arc::new(host))
}

/// What the link starts with for away from home: the relays this build
/// offers and the household's choice.
struct Away {
    relays: Option<RelayList>,
    choice: AwayChoice,
}

impl Away {
    /// The relays for this build (`--relays`, else `VESTA_RELAYS`, else
    /// the default list in a release build and none in a debug one or with
    /// `--dev`), and the choice kept at `path`.
    fn for_home(args: &Args, path: &Path) -> anyhow::Result<Self> {
        let requested = args
            .relays
            .clone()
            .or_else(|| std::env::var(RELAYS_ENV).ok());
        let relays = default_for_build(offers_by_default(args), requested.as_deref())
            .context("--relays (or VESTA_RELAYS) must be `default`, `none` or https relay URLs")?;
        Ok(Self {
            relays,
            choice: read_away_choice(path),
        })
    }
}

/// Whether this run offers the default relays unless told otherwise: a
/// release build, not for development (`--dev`). No development run ever
/// reaches a real relay unless someone asks.
fn offers_by_default(args: &Args) -> bool {
    !cfg!(debug_assertions) && !args.dev
}

/// `--dev` and `--demo-app` offer a made-up app, so "connect an app" can
/// be tried without an account; a real hub never does unless told.
fn demo_accounts(args: &Args) -> Vec<Arc<dyn vesta_core::AccountProvider>> {
    if args.dev || args.demo_app {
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
        // Colours only on a terminal: a log kept in a file (`| tee`) is
        // read and searched as plain text.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .init();
    match &args.tool {
        Some(Tool::TuyaImport(import)) => return tuya_import::run(import).await,
        Some(Tool::V2cHours(check)) => return v2c_hours::run(check).await,
        Some(Tool::ClearSettingsPin { data_dir }) => return clear_settings_pin(data_dir),
        None => {}
    }

    let (hub, addr, link) = match &args.home {
        Some(dir) => start_home(&args, dir, announcer()).await?,
        None => start_from_files(&args, announcer()).await?,
    };
    // Real apps are offered only where what they add is saved: the hub
    // hides them while devices live in memory, as with `--dev`.
    let hub = hub
        .with_accounts(vesta_drivers::account_providers())
        .with_demo_accounts(demo_accounts(&args));
    if args.demo_app && !args.dev {
        tracing::warn!(
            "--demo-app: \"Connect an app\" also offers the made-up Demo app; what it adds is \
             saved in this home. For trying VESTA out only"
        );
    }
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

/// How a real run announces the home on the home network.
fn announcer() -> Arc<dyn Announcer> {
    Arc::new(Mdns::new())
}

/// `--home DIR`: the home kept in one folder, new or not, with phones.
async fn start_home(
    args: &Args,
    dir: &Path,
    announcer: Arc<dyn Announcer>,
) -> anyhow::Result<(Hub, SocketAddr, Option<Arc<LinkHost>>)> {
    // Owner-only, and never a folder used with sign-in off.
    prepare_data_dir(dir, false)?;
    let folder = HomeFolder::load(dir)?;
    let hub_settings = &folder.config().hub;
    let addr = SocketAddr::new(
        hub_settings.bind_address,
        args.port.unwrap_or(hub_settings.port),
    );
    let name = folder.name_for_phones().to_owned();
    let away = Away::for_home(args, &folder.away_path())?;
    let link = start_link(dir, &name, false, away, announcer).await?;
    let mut options = options(args)?;
    options.phone_link = Some(Arc::clone(&link) as Arc<dyn vesta_core::PhoneLink>);
    tracing::info!(dir = %dir.display(), "the home's files and the devices' state are kept here");
    let hub = folder.start(&Registry::builtin(), options).await?;
    Ok((hub, addr, Some(link)))
}

/// `--dev`, or `--config` and `--dashboard`: as before `--home` existed.
async fn start_from_files(
    args: &Args,
    announcer: Arc<dyn Announcer>,
) -> anyhow::Result<(Hub, SocketAddr, Option<Arc<LinkHost>>)> {
    let (mut config, dashboard) = load(args)?;
    if let Some(port) = args.port {
        config.hub.port = port;
    }
    if args.dev {
        tracing::info!("running the simulated home (--dev)");
    }
    let mut options = options(args)?;
    match &options.driver_state {
        StateStorage::Dir(dir) => {
            tracing::info!(dir = %dir.display(), "devices keep their state here")
        }
        StateStorage::Memory => tracing::info!("devices keep their state in memory (--dev)"),
    }
    let addr = SocketAddr::new(config.hub.bind_address, config.hub.port);

    let link = match &args.data_dir {
        Some(dir) => {
            let away = Away::for_home(args, &dir.join(AWAY_FILE))?;
            let link = start_link(dir, &args.home_name, args.dev, away, announcer).await?;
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
            options.away_file = Some(dir.join(AWAY_FILE));
            options.notices_file = Some(dir.join(NOTICES_FILE));
            Some(link)
        }
        None => None,
    };
    let mut hub = Hub::start(&config, dashboard, &Registry::builtin(), options).await?;
    hub = match &args.data_dir {
        Some(dir) => hub.with_pin_store(JsonPinFile::new(dir.join(SETTINGS_PIN_FILE))),
        // The simulated home's phones are made up, and forgotten with the
        // PIN: let the panel choose one.
        None if args.dev => hub.with_pin_store(MemoryPinStore::cleared()),
        None => hub,
    };
    // `--dev` keeps edits in memory: a restart resets the simulated home.
    if let Some(path) = &args.dashboard {
        hub = hub.with_dashboard_store(JsonFileStore::new(path));
        // Scenes live next to the dashboard; the file appears with the
        // first scene someone saves. A broken one never stops the hub.
        hub = hub.with_scenes_file(scenes_path(path));
    }
    // Devices added from the panel ("connect an app") are saved to the
    // config they belong to; `--dev` keeps them in memory too.
    if let Some(path) = &args.config {
        hub = hub.with_config_store(JsonConfigStore::new(path));
    }
    Ok((hub, addr, link))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use clap::CommandFactory;

    use super::*;

    /// `--relays` names what the link offers away from home; a debug build
    /// (this test) offers nothing unless asked, and a value that is not a
    /// relay is refused rather than ignored.
    #[test]
    fn relays_are_offered_only_when_asked_in_a_debug_build() {
        let path = std::env::temp_dir().join("vesta-hubd-no-away-file.json");
        let away = |extra: &[&str]| {
            let mut argv = vec!["vesta-hubd", "--home", "h"];
            argv.extend_from_slice(extra);
            Away::for_home(&Args::try_parse_from(argv).unwrap(), &path)
        };
        // Whatever the environment of the test run says otherwise.
        let own = away(&["--relays", "https://relay.example"]).unwrap();
        assert_eq!(own.relays.unwrap().to_strings(), ["https://relay.example/"]);
        assert!(own.choice.on, "on by default");
        assert!(away(&["--relays", "none"]).unwrap().relays.is_none());
        assert!(away(&["--relays", "default"]).unwrap().relays.is_some());
        assert!(away(&["--relays", "http://relay.example"]).is_err());
        // `--dev` never offers them by default, not even in a release build.
        let dev = Args::try_parse_from(["vesta-hubd", "--dev", "--data-dir", "d"]).unwrap();
        assert!(!offers_by_default(&dev));
    }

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
        // The simple way: one folder, with the options that do not say
        // where the home's files are.
        let home = Args::try_parse_from([
            "vesta-hubd",
            "--home",
            "/var/lib/vesta",
            "--ui",
            "web/dist",
            "--port",
            "9000",
            "--demo-app",
        ])
        .unwrap();
        assert_eq!(home.home.as_deref(), Some(Path::new("/var/lib/vesta")));
        assert!(home.demo_app);
        for other in [
            &["--config", "c.json"][..],
            &["--dashboard", "d.json"],
            &["--dev"],
            &["--state-dir", "s"],
            &["--data-dir", "d"],
            &["--home-name", "Casa"],
        ] {
            let mut argv = vec!["vesta-hubd", "--home", "h"];
            argv.extend_from_slice(other);
            assert!(
                Args::try_parse_from(&argv).is_err(),
                "--home with {other:?}"
            );
        }
        assert!(
            Args::try_parse_from([
                "vesta-hubd",
                "--home",
                "h",
                "--allow-origin",
                "http://localhost:5173"
            ])
            .is_ok()
        );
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

        // The V2C hours check: the reading by default, the key never on
        // the command line.
        let parse = |rest: &[&str]| {
            let mut argv = vec!["vesta-hubd", "v2c-hours"];
            argv.extend_from_slice(rest);
            Args::try_parse_from(argv)
        };
        let Some(Tool::V2cHours(reading)) = parse(&["--config", "c.json"]).unwrap().tool else {
            panic!("expected v2c-hours");
        };
        assert!(!reading.watch && !reading.write_experiment);
        assert!(parse(&[]).is_err(), "the config is required");
        assert!(parse(&["--config", "c.json", "--cloud-api-key", "k"]).is_err());
        assert!(parse(&["--config", "c.json", "--key", "k"]).is_err());
        let Some(Tool::V2cHours(watch)) = parse(&[
            "--config", "c.json", "--device", "car", "--watch", "--every", "10", "--times", "3",
        ])
        .unwrap()
        .tool
        else {
            panic!("expected v2c-hours");
        };
        assert_eq!((watch.every, watch.times), (10, 3));
        assert_eq!(watch.device.as_deref(), Some("car"));
        assert!(parse(&["--config", "c.json", "--watch", "--write-experiment"]).is_err());
        assert!(
            parse(&["--config", "c.json", "--every", "10"]).is_err(),
            "only with --watch"
        );
        assert!(parse(&["--config", "c.json", "--wait", "60"]).is_err());
        let Some(Tool::V2cHours(experiment)) = parse(&[
            "--config",
            "c.json",
            "--write-experiment",
            "--save-shape",
            "s.json",
        ])
        .unwrap()
        .tool
        else {
            panic!("expected v2c-hours");
        };
        assert!(experiment.write_experiment);
        assert_eq!(experiment.wait, 120);
        // Out of bounds: refused before anything is read.
        for bad in [
            &["--watch", "--every", "9"][..],
            &["--watch", "--times", "0"],
            &["--watch", "--times", "121"],
            &["--write-experiment", "--wait", "601"],
        ] {
            let mut rest = vec!["--config", "c.json"];
            rest.extend_from_slice(bad);
            let Some(Tool::V2cHours(check)) = parse(&rest).unwrap().tool else {
                panic!("expected v2c-hours");
            };
            assert!(check.options().is_err(), "{bad:?}");
        }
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

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vesta-hubd-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_folder_used_with_sign_in_off_is_refused_with_it_on() {
        let dir = temp_dir("dev-only");
        // A new folder for development: marked as such, and fine for --dev again.
        prepare_data_dir(&dir, true).unwrap();
        assert!(dir.join(DEV_ONLY_MARKER).is_file());
        std::fs::write(dir.join("clients.json"), "{}").unwrap();
        prepare_data_dir(&dir, true).unwrap();

        // A hub with sign-in on refuses it, and says why.
        let refused = format!("{:#}", prepare_data_dir(&dir, false).unwrap_err());
        assert!(refused.contains("sign-in is off"), "{refused}");
        assert!(refused.contains("another folder"), "{refused}");

        // A real home's folder: --dev keeps out of it.
        let real = temp_dir("real-home");
        prepare_data_dir(&real, false).unwrap();
        prepare_data_dir(&real, false).unwrap();
        std::fs::write(real.join("clients.json"), "{}").unwrap();
        let refused = format!("{:#}", prepare_data_dir(&real, true).unwrap_err());
        assert!(refused.contains("not run with --dev"), "{refused}");
        assert!(!real.join(DEV_ONLY_MARKER).exists());
        prepare_data_dir(&real, false).unwrap();

        for dir in [dir, real] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn clearing_the_settings_pin_needs_the_hub_stopped() {
        assert!(Args::try_parse_from(["vesta-hubd", "clear-settings-pin"]).is_err());
        let parsed =
            Args::try_parse_from(["vesta-hubd", "clear-settings-pin", "--data-dir", "/x"]).unwrap();
        assert!(matches!(parsed.tool, Some(Tool::ClearSettingsPin { .. })));

        let dir = temp_dir("clear-pin");
        assert!(clear_settings_pin(&dir).is_err(), "no such folder");
        std::fs::create_dir_all(&dir).unwrap();
        clear_settings_pin(&dir).unwrap();
        let cleared = JsonPinFile::new(dir.join(SETTINGS_PIN_FILE))
            .load()
            .unwrap()
            .unwrap();
        assert!(!cleared.has_pin());

        // While a hub holds the folder, nothing is written.
        std::fs::remove_file(dir.join(SETTINGS_PIN_FILE)).unwrap();
        let running = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join(vesta_link::store::LOCK_FILE))
            .unwrap();
        running.try_lock().unwrap();
        let refused = format!("{:#}", clear_settings_pin(&dir).unwrap_err());
        assert!(refused.contains("stop it first"), "{refused}");
        assert!(!dir.join(SETTINGS_PIN_FILE).exists());
        drop(running);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_dev_or_demo_app_offers_the_made_up_app() {
        let demo = vesta_drivers::DemoApp::ID;
        let offers = |argv: &[&str]| {
            demo_accounts(&Args::try_parse_from(argv).unwrap())
                .iter()
                .any(|provider| provider.info().id == demo)
        };
        assert!(offers(&["vesta-hubd", "--dev"]));
        assert!(offers(&["vesta-hubd", "--home", "h", "--demo-app"]));
        let real = Args::try_parse_from(["vesta-hubd", "--home", "h"]).unwrap();
        assert!(demo_accounts(&real).is_empty());
        let files =
            Args::try_parse_from(["vesta-hubd", "--config", "c", "--dashboard", "d"]).unwrap();
        assert!(demo_accounts(&files).is_empty());
    }

    #[tokio::test]
    async fn a_new_home_folder_is_a_real_empty_home_that_is_not_set_up() {
        let dir = temp_dir("new-home");
        let args = Args::try_parse_from(["vesta-hubd", "--home", "unused"]).unwrap();
        let network = Arc::new(vesta_link::lookup::MemoryNetwork::new());
        let (hub, addr, link) = start_home(&args, &dir, network.clone()).await.unwrap();
        assert!(addr.ip().is_loopback());
        assert!(hub.login_codes().is_some(), "sign-in is on: a real home");
        let folder = HomeFolder::load(&dir).unwrap();
        assert!(folder.is_new());
        assert_eq!(folder.config().setup, vesta_core::SetupState::Pending);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "it will hold the hub's key");
        }
        // The link keeps its own files there from the start; the home's
        // come with the first saves.
        for name in HomeFolder::HOME_FILES
            .into_iter()
            .chain([SETTINGS_PIN_FILE])
        {
            assert!(!dir.join(name).exists(), "{name}");
        }
        drop(hub);
        if let Some(link) = link {
            link.shutdown().await;
        }
        // Started again on that folder: the link's files are not a home.
        let (hub, _, link) = start_home(&args, &dir, network).await.unwrap();
        assert!(HomeFolder::load(&dir).unwrap().is_new());
        drop(hub);
        if let Some(link) = link {
            link.shutdown().await;
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// What the home is announced under, from the secret in its folder.
    fn lookup_name(dir: &Path) -> vesta_link::lookup::LookupName {
        let bytes: [u8; 32] = std::fs::read(dir.join(vesta_link::store::LOOKUP_FILE))
            .unwrap()
            .try_into()
            .unwrap();
        vesta_link::lookup::LookupSecret::from_bytes(bytes).name()
    }

    /// `--home` (the simple way) and `--data-dir` announce the home the
    /// same way: on the link's port, under the name derived from the
    /// folder's lookup secret, and never under anything the home is called.
    #[tokio::test]
    async fn both_ways_of_running_a_home_announce_it_on_the_home_network() {
        use vesta_link::lookup::MemoryNetwork;

        let network = MemoryNetwork::new();
        let home_dir = temp_dir("announced-home");
        let args = Args::try_parse_from(["vesta-hubd", "--home", "unused"]).unwrap();
        let (hub, _, link) = start_home(&args, &home_dir, Arc::new(network.clone()))
            .await
            .unwrap();
        let link = link.unwrap();
        let name = lookup_name(&home_dir);
        let port = vesta_link::store::load_link_port(&home_dir)
            .unwrap()
            .unwrap();
        let announced = network.announced(&name);
        assert!(!announced.is_empty(), "--home announces the home");
        assert!(announced.iter().all(|addr| addr.port() == port));

        // The first run names the home: the link hears it, the announcement
        // does not change, and no label carries the name.
        link.set_home_name("Beach house");
        assert_eq!(network.announced(&name), announced);
        for labels in network.names() {
            for label in [labels.service_type(), labels.instance(), labels.host()] {
                assert!(
                    !label.contains("beach") && !label.contains("house"),
                    "{label}"
                );
            }
        }

        let data_dir = temp_dir("announced-data-dir");
        let args = Args::try_parse_from([
            "vesta-hubd",
            "--dev",
            "--data-dir",
            data_dir.to_str().unwrap(),
        ])
        .unwrap();
        let (other, _, other_link) = start_from_files(&args, Arc::new(network.clone()))
            .await
            .unwrap();
        let other_link = other_link.unwrap();
        let other_name = lookup_name(&data_dir);
        assert_ne!(other_name, name, "each home its own name");
        assert!(!network.announced(&other_name).is_empty(), "--data-dir too");

        // Stopping says goodbye, either way.
        drop((hub, other));
        link.shutdown().await;
        other_link.shutdown().await;
        assert!(network.names().is_empty());
        std::fs::remove_dir_all(home_dir).unwrap();
        std::fs::remove_dir_all(data_dir).unwrap();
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
    fn scenes_are_kept_next_to_the_dashboard() {
        assert_eq!(
            scenes_path(Path::new("/home/vesta/dashboard.json")),
            PathBuf::from("/home/vesta/scenes.json")
        );
        assert_eq!(
            scenes_path(Path::new("dashboard.json")),
            PathBuf::from("scenes.json")
        );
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
