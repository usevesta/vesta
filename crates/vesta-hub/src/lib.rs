//! The VESTA Hub: device runtime plus the local HTTP/WebSocket API.
//!
//! The frontend always talks to a **local** endpoint. On the Hub device that
//! is this server, bound to loopback only; paired phones reach the same API
//! through the link ([`HubOptions::phone_link`]), never over plain HTTP on
//! the LAN.
//!
//! | Route | Response |
//! |---|---|
//! | `GET /api/v1/health` | `{ "status": "ok" }` (liveness, no session needed) |
//! | `GET /api/v1/session?code=…` | Redeems a one-time login code: session cookie + `303 → /` |
//! | `GET /api/v1/devices` | `Snapshot`: `{ "devices": [...], "rooms": [...] }` |
//! | `PATCH /api/v1/devices/{id}` | Admins: `DeviceUpdate` → `Device`: renames a thing, its parts, its room; saved, then every WebSocket session gets a fresh `snapshot` |
//! | `DELETE /api/v1/devices/{id}` | Admins: removes a thing from the home (its loop stops, it leaves the saved config); every WebSocket session gets a fresh `snapshot` |
//! | `GET /api/v1/dashboard` | `Dashboard`, with an `ETag` |
//! | `PUT /api/v1/dashboard` | Saves a `Dashboard` (`If-Match` required; see `dashboard.rs`) |
//! | `GET /api/v1/ws` | WebSocket: `ServerMessage` / `ClientMessage` |
//! | `GET /api/v1/scenes` | `Scenes`: the home's scenes |
//! | `POST /api/v1/scenes/{id}/activate` | Admins and members: sends a scene's commands once → `SceneResult` |
//! | `POST /api/v1/scenes/capture` | Admins: `CaptureScene` → saves how some endpoints are right now as a scene (`CapturedScene`) |
//! | `PATCH /api/v1/scenes/{id}` | Admins: renames a scene (`SceneUpdate` → `Scene`) |
//! | `DELETE /api/v1/scenes/{id}` | Admins: deletes a scene |
//! | `GET /api/v1/phones` | Admins: `PhoneList`, the phones added to this home |
//! | `PATCH /api/v1/phones/{id}` | Admins: renames a phone (`PhoneUpdate` → `Phone`; the settings PIN for anyone but a guest) |
//! | `DELETE /api/v1/phones/{id}` | Admins: removes a phone (`RemovePhone`: the settings PIN for anyone but a guest) |
//! | `GET /api/v1/pairing` | Admins: `PairingStatus` (the code to scan while "Add a phone" is open) |
//! | `POST /api/v1/pairing` | Admins: `OpenPairing` → shows a code; the settings PIN for anyone but a short-stay guest |
//! | `DELETE /api/v1/pairing` | Admins: stops showing the code |
//! | `PUT /api/v1/settings-pin` | Admins: `SetPin`, chooses or changes the settings PIN; every admin session hears about it |
//! | `GET /api/v1/accounts` | Admins: `AccountProviders`, the apps things can be brought in from |
//! | `POST /api/v1/accounts/{provider}/sessions` | Admins: starts a sign-in → `AccountSession` |
//! | `GET /api/v1/account-sessions/{id}` | Admins: `AccountSession`, what the sign-in shows now |
//! | `POST /api/v1/account-sessions/{id}/answer` | Admins: `AccountAnswer` (what was typed) → `AccountSession` |
//! | `POST /api/v1/account-sessions/{id}/add` | Admins: `AccountChoice` → adds and saves the chosen things; every WebSocket session gets a fresh `snapshot` |
//! | `DELETE /api/v1/account-sessions/{id}` | Admins: drops a sign-in |
//! | `GET /api/v1/home` | `HomeInfo`: the home's name, and whether it is set up (the first run) |
//! | `PATCH /api/v1/home` | Admins: `HomeUpdate` → `HomeInfo`: names the home, finishes the first run (needs a settings PIN); every WebSocket session gets a fresh `snapshot` |
//!
//! Codes and details of the sign-in routes: `accounts.rs`; of the routes
//! that change the home's things: `devices.rs`; of the scene routes:
//! `scenes.rs` and `docs/architecture/scenes.md`; of the home itself:
//! `home.rs`. A home kept in one folder (a new one included): [`HomeFolder`].
//!
//! Codes and details of the phone routes: `phones.rs`. With
//! [`HubOptions::simulated_phones`] (development only) there are also
//! `POST /api/v1/dev/phone-joined` and `POST /api/v1/dev/code-reused`.
//!
//! The API is brand-free and never exposes driver keys or driver config:
//! devices are described only by their endpoints and capabilities.
//!
//! Every other `/api/v1/*` route needs a session (see [`ApiAuth`] and
//! `docs/architecture/local-session.md`). With [`HubOptions::ui`] set, the
//! same origin also serves the wall-panel UI.
//!
//! **Paired phones** get the same routes on the streams their link hands
//! over ([`vesta_core::PhoneLink::take_streams`], served from
//! [`Hub::start`] on): no session, no login route, no UI, and an
//! [`Identity`] with the phone's role looked up for every request (see
//! `tunnel.rs`). **Who may call what** is decided in one place,
//! `access.rs`: "Admins" above means admins only; members and guests may
//! read the devices, the dashboard, the scenes and the WebSocket and send
//! commands, guests no sensitive ones; admins and members activate scenes.
//! A route added without a decision there is for admins only.

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use axum::Router;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinSet;
use vesta_core::AccountProvider;
use vesta_core::{Dashboard, EventBus, HubConfig, PhoneLink, Scenes};
pub use vesta_drivers::Registry;

mod access;
mod accounts;
mod activity;
mod api;
mod assets;
mod auth;
mod away;
mod commands;
mod dashboard;
mod devices;
mod folder;
mod home;
mod http;
mod invitations;
mod json_text;
mod memory_link;
mod notices;
mod phone_check;
mod phones;
mod pin;
mod qr;
mod runtime;
mod scenes;
mod state;
mod tunnel;
mod ws;

pub use assets::{UiAsset, UiAssets, UiFiles, mime_for};
pub use auth::{
    ApiAuth, Identity, IdentityKind, LOGIN_CODE_TTL, LOGIN_PATH, LoginCode, LoginCodes, Role,
    SESSION_COOKIE,
};
pub use away::{AWAY_FILE, AwayChoice, read_away_choice};
use dashboard::Dashboards;
pub use dashboard::{DashboardStore, JsonFileStore, MemoryStore};
pub use folder::HomeFolder;
pub use memory_link::MemoryLink;
pub use notices::NOTICES_FILE;
pub use phones::MAX_GUEST_STAY_WITHOUT_PIN;
use phones::Phones;
pub use pin::{JsonPinFile, MAX_PIN_DIGITS, MIN_PIN_DIGITS, MemoryPinStore, PinRecord, PinStore};
pub use state::{FileState, STATE_SCHEMA_VERSION, StateStorage};

use runtime::Runtime;
pub use runtime::{ConfigStore, JsonConfigStore, MemoryConfigStore};
use scenes::SceneBook;
pub use scenes::{SceneStore, load_scenes};

/// Tunables. `Default` matches the documented behaviour.
#[derive(Clone)]
pub struct HubOptions {
    /// How long a driver has to accept a command before the client gets
    /// `timeout`.
    pub command_timeout: Duration,
    /// The same for slow commands (`Command::is_slow`, e.g. saving a
    /// charger's hours, which may go through the internet).
    pub slow_command_timeout: Duration,
    /// Updates buffered per WebSocket session before it must resync with a
    /// fresh snapshot.
    pub bus_capacity: usize,
    /// Who may use the API. Sessions unless explicitly disabled.
    pub auth: ApiAuth,
    /// Page origins besides the Hub's own (`http://127.0.0.1:<port>`,
    /// `http://localhost:<port>`) whose requests may use a session, given
    /// exactly, e.g. `http://localhost:1420` for a dev server that proxies
    /// the API. Must be on this machine.
    pub allowed_origins: Vec<String>,
    /// The wall-panel UI, served on the API's origin.
    pub ui: Option<Arc<dyn UiAssets>>,
    /// Where drivers keep their per-device state between restarts (e.g. a
    /// charger's last known hours). In memory unless told otherwise.
    pub driver_state: StateStorage,
    /// The secure link to this home's phones ("Add a phone"), from
    /// `vesta-link`. Without one no phone can be added and
    /// `GET /api/v1/pairing` says `available: false`. The streams its
    /// paired phones open ([`PhoneLink::take_streams`]) are served the API
    /// from [`Hub::start`] until the Hub stops.
    pub phone_link: Option<Arc<dyn PhoneLink>>,
    /// Development only: adds `POST /api/v1/dev/phone-joined` and
    /// `POST /api/v1/dev/code-reused`, which play a phone's part on this
    /// link (normally the one in `phone_link`). [`Hub::start`] refuses it
    /// unless `auth` is [`ApiAuth::Disabled`].
    pub simulated_phones: Option<MemoryLink>,
    /// Where the household's choice about away from home is kept
    /// (`away.json` in the home's folder), read by [`Hub::start`] before
    /// the first phone is served ([`read_away_choice`]): "Open doors only at
    /// home" holds from the first request. Start the link with the same
    /// choice ([`AwayChoice::on`]). `None`: in memory, on, doors from away
    /// too.
    pub away_file: Option<PathBuf>,
    /// Where the household's notices are kept (`notices.json` in the
    /// home's folder: invitations, a phone's first use from away), until
    /// each viewer has seen them. `None`: in memory.
    pub notices_file: Option<PathBuf>,
    /// Whether admins may invite someone who isn't here
    /// (`docs/architecture/invitations.md`). **Off**: every
    /// `/api/v1/invitations` route answers `404 invitations_off`. No hub
    /// with a real link turns it on until the step that changes
    /// `AGENTS.md` rule 8 (which still says pairing is at home only); tests
    /// and `vesta-hubd --dev`'s simulated phones do.
    pub invitations: bool,
}

impl HubOptions {
    /// Development only: phones live in memory in `link`, and the
    /// `/api/v1/dev/*` routes play their part (see
    /// [`HubOptions::simulated_phones`]).
    #[must_use]
    pub fn with_simulated_phones(mut self, link: MemoryLink) -> Self {
        self.phone_link = Some(Arc::new(link.clone()));
        self.simulated_phones = Some(link);
        self
    }
}

impl fmt::Debug for HubOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HubOptions")
            .field("command_timeout", &self.command_timeout)
            .field("slow_command_timeout", &self.slow_command_timeout)
            .field("bus_capacity", &self.bus_capacity)
            .field("auth", &self.auth)
            .field("allowed_origins", &self.allowed_origins)
            .field("ui", &self.ui)
            .field("driver_state", &self.driver_state)
            .field("phone_link", &self.phone_link.is_some())
            .field("simulated_phones", &self.simulated_phones.is_some())
            .field("away_file", &self.away_file)
            .field("notices_file", &self.notices_file)
            .field("invitations", &self.invitations)
            .finish_non_exhaustive()
    }
}

impl HubOptions {
    pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
}

impl Default for HubOptions {
    fn default() -> Self {
        Self {
            command_timeout: Self::DEFAULT_COMMAND_TIMEOUT,
            slow_command_timeout: vesta_core::SLOW_COMMAND_TIMEOUT,
            bus_capacity: EventBus::DEFAULT_CAPACITY,
            auth: ApiAuth::default(),
            allowed_origins: Vec::new(),
            ui: None,
            driver_state: StateStorage::Memory,
            phone_link: None,
            simulated_phones: None,
            away_file: None,
            notices_file: None,
            invitations: false,
        }
    }
}

/// A running Hub: devices are live as soon as [`Hub::start`] returns; the
/// API is served by [`Hub::serve`].
pub struct Hub {
    runtime: Arc<Runtime>,
    dashboards: Arc<Dashboards>,
    phones: Arc<Phones>,
    accounts: Arc<accounts::Accounts>,
    scenes: Arc<SceneBook>,
    /// "Use it away from home" and "Open doors only at home".
    away: Arc<away::AwaySettings>,
    /// What the household must see about phones and invitations.
    notices: Arc<notices::Notices>,
    roles: access::Roles,
    auth: auth::Auth,
    ui: Option<assets::UiService>,
    shutdown: watch::Sender<bool>,
    tasks: JoinSet<()>,
}

impl Hub {
    /// Validates both documents, builds every configured device through
    /// `registry` and starts the device loops. Dashboard edits are kept in
    /// memory until [`Hub::with_dashboard_store`] says where to save them.
    pub async fn start(
        config: &HubConfig,
        dashboard: Dashboard,
        registry: &Registry,
        options: HubOptions,
    ) -> anyhow::Result<Self> {
        config.validate().context("invalid hub config")?;
        dashboard.validate().context("invalid dashboard")?;
        let auth = auth::Auth::new(options.auth, &options.allowed_origins)?;
        if options.auth == ApiAuth::Disabled {
            tracing::warn!(
                "API authentication is disabled (development only): \
                 any program on this machine can control the home"
            );
        }
        if options.simulated_phones.is_some() && options.auth != ApiAuth::Disabled {
            bail!("simulated phones are for development: they need `ApiAuth::Disabled`");
        }
        let phones = Arc::new(Phones::new(
            options.phone_link.clone(),
            options.simulated_phones.clone(),
        ));
        phones.set_invitations(options.invitations);
        let notices = Arc::new(notices::Notices::default());
        if let Some(path) = options.notices_file.clone() {
            notices.load(path);
        }
        let ui = options.ui.clone().map(assets::UiService::new).transpose()?;
        let mut tasks = JoinSet::new();
        let runtime = Runtime::start(config, registry, &options, &mut tasks);
        dashboard::warn_unknown_targets(&dashboard, &runtime);
        let dashboards = Arc::new(Dashboards::new(dashboard)?);
        let accounts = Arc::new(accounts::Accounts::new(Arc::clone(&runtime)));
        // Before any phone is served: no request from away ever sees the
        // doors rule unset.
        let away = Arc::new(away::AwaySettings::default());
        if let Some(path) = options.away_file.clone() {
            let choice = away.load(path);
            runtime.set_doors_only_at_home(choice.doors_only_at_home);
        }
        let (shutdown, _) = watch::channel(false);
        // The first to listen to the link, before any session: what it told
        // while nobody listened (at start) is kept too. It only puts notices
        // in memory; another task writes the file, so this one keeps up.
        tasks.spawn(Arc::clone(&notices).keep_saving(shutdown.subscribe()));
        tasks.spawn(notices.watch(&runtime, shutdown.subscribe()));
        if let Some(mut events) = phones.subscribe() {
            let notices = Arc::clone(&notices);
            let mut stop = shutdown.subscribe();
            tasks.spawn(async move {
                loop {
                    tokio::select! {
                        event = events.recv() => match event {
                            Ok(event) => notices.record(&event, vesta_core::Timestamp::now()),
                            Err(broadcast::error::RecvError::Lagged(missed)) => {
                                tracing::warn!(missed, "some notices about phones were missed");
                                notices.record_missed(vesta_core::Timestamp::now());
                            }
                            Err(broadcast::error::RecvError::Closed) => return,
                        },
                        _ = stop.changed() => return,
                    }
                }
            });
        }
        let mut hub = Self {
            runtime,
            dashboards,
            phones,
            accounts,
            scenes: Arc::new(SceneBook::new()),
            away,
            notices,
            roles: access::Roles::new(options.phone_link.clone()),
            auth,
            ui,
            shutdown,
            tasks,
        };
        // Paired phones can use the home from now on, whether or not the
        // loopback listener is served.
        if let Some(link) = options.phone_link
            && let Some(streams) = link.take_streams()
        {
            let app = tunnel::app(hub.api(), hub.roles.clone());
            let shutdown = hub.shutdown.subscribe();
            hub.tasks.spawn(tunnel::serve(streams, app, link, shutdown));
        }
        Ok(hub)
    }

    /// Saves dashboard edits to `store` (e.g. a [`JsonFileStore`] for the
    /// file the dashboard was loaded from). Applies to routers created
    /// before and after this call.
    #[must_use]
    pub fn with_dashboard_store(self, store: impl DashboardStore) -> Self {
        self.dashboards.set_store(Arc::new(store));
        self
    }

    /// Saves devices added while the Hub runs to `store` (e.g. a
    /// [`JsonConfigStore`] for the file the config was loaded from).
    /// Without this they live in memory and a restart forgets them.
    #[must_use]
    pub fn with_config_store(self, store: impl ConfigStore) -> Self {
        self.runtime.set_store(Arc::new(store));
        self
    }

    /// The apps the household can bring things in from ("connect an app"),
    /// from the composition root (`vesta_drivers::account_providers()`).
    /// Without this there is nothing to offer.
    ///
    /// They bring in real devices, so they are only offered while those are
    /// saved for good: with a durable [`ConfigStore`]
    /// ([`Hub::with_config_store`], in either order). A Hub that keeps
    /// added devices in memory offers none of them.
    #[must_use]
    pub fn with_accounts(self, providers: Vec<Arc<dyn AccountProvider>>) -> Self {
        self.accounts.set_providers(providers);
        self
    }

    /// Made-up apps with made-up devices, for the development loop and
    /// tests (`vesta_drivers::demo_account_providers()`). Always offered,
    /// also when added devices only live in memory. Never for a real home.
    #[must_use]
    pub fn with_demo_accounts(self, providers: Vec<Arc<dyn AccountProvider>>) -> Self {
        self.accounts.set_demo_providers(providers);
        self
    }

    /// Keeps the settings PIN and its count of wrong guesses in `store`
    /// (e.g. a [`JsonPinFile`] in the Hub's data directory) and starts
    /// with what it holds. Without this they live in a [`MemoryPinStore`]
    /// that holds nothing: a home with phones of people who live here then
    /// fails closed. A record this Hub cannot read (damaged, newer) does
    /// not stop the home: only the PIN fails closed (set but unknown, see
    /// `pin.rs`), and the log says why.
    #[must_use]
    pub fn with_pin_store(self, store: impl PinStore) -> Self {
        self.phones.pins.set_store(Arc::new(store));
        self
    }

    /// The home keeps a list of phones that this Hub cannot read right now:
    /// its link to phones could not start (the app runs the home anyway,
    /// AGENTS.md rule 7). Some of them may be phones of people who live
    /// here, so the settings PIN fails closed as it does for a home with
    /// such phones: without a record it cannot be checked (`pin_unknown`)
    /// and no new one can be chosen from the panel. Only for a Hub without
    /// [`HubOptions::phone_link`]; with a link, the link says.
    #[must_use]
    pub fn with_unlisted_phones(self) -> Self {
        self.phones.set_unlisted();
        self
    }

    /// Starts with `scenes` (e.g. from [`load_scenes`]) and saves changes
    /// to `store` (e.g. a [`JsonFileStore`] for `scenes.json`). Without
    /// this call (or [`Hub::with_scenes_file`]) the home has no scenes and
    /// new ones are kept in memory. Applies to routers created before and
    /// after this call, the phones' included.
    pub fn with_scenes(self, scenes: Scenes, store: impl SceneStore) -> anyhow::Result<Self> {
        scenes.validate().context("invalid scenes")?;
        scenes::warn_unusable_steps(&scenes, &self.runtime);
        self.scenes.load(scenes, Arc::new(store));
        Ok(self)
    }

    /// Keeps the home's scenes in the file at `path` (`scenes.json`, next
    /// to the dashboard). The file appears with the first scene someone
    /// saves.
    ///
    /// A file that cannot be read or is not valid never stops the Hub
    /// (AGENTS.md rule 7): the home then runs without scenes, new ones are
    /// kept in memory only, and the file is left untouched for someone to
    /// look at. The error is logged.
    #[must_use]
    pub fn with_scenes_file(self, path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        match load_scenes(&path) {
            Ok(scenes) => {
                scenes::warn_unusable_steps(&scenes, &self.runtime);
                self.scenes.load(scenes, Arc::new(JsonFileStore::new(path)));
            }
            Err(error) => tracing::error!(
                error = %format!("{error:#}"),
                "could not load the scenes; running without them and leaving the file untouched"
            ),
        }
        self
    }

    /// Issues one-time login codes for the panel; `None` when
    /// authentication is disabled.
    pub fn login_codes(&self) -> Option<LoginCodes> {
        self.auth.login_codes()
    }

    /// The routes, for embedding or testing without a socket. Without a
    /// bound address only [`HubOptions::allowed_origins`] may use a
    /// session; [`Hub::serve`] also allows the Hub's own origin.
    pub fn router(&self) -> Router {
        self.app(None)
    }

    fn app(&self, local: Option<SocketAddr>) -> Router {
        http::app(self.api(), self.auth.policy(local), self.ui.clone())
    }

    /// The API routes, before the layers that say who is calling.
    fn api(&self) -> Router {
        api::router(api::AppState {
            runtime: Arc::clone(&self.runtime),
            dashboards: Arc::clone(&self.dashboards),
            phones: Arc::clone(&self.phones),
            accounts: Arc::clone(&self.accounts),
            scenes: Arc::clone(&self.scenes),
            away: Arc::clone(&self.away),
            notices: Arc::clone(&self.notices),
            roles: self.roles.clone(),
            shutdown: self.shutdown.subscribe(),
        })
    }

    /// Serves the API on `listener` until `shutdown` resolves, then closes
    /// WebSocket sessions, waits for open requests and stops the devices.
    /// Refuses a listener that is not bound to loopback.
    pub async fn serve<F>(mut self, listener: TcpListener, shutdown: F) -> anyhow::Result<()>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let local = listener
            .local_addr()
            .context("listener has no local address")?;
        ensure_loopback(local)?;
        let router = self.app(Some(local));
        let notify = self.shutdown.clone();
        tracing::info!("listening on http://{local}");
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                shutdown.await;
                notify.send_replace(true);
            })
            .await
            .context("server error")?;
        self.tasks.shutdown().await;
        self.runtime.stop().await;
        tracing::info!("hub stopped");
        Ok(())
    }
}

/// Binds the API listener. Only loopback addresses are accepted: phones and
/// tablets reach the Hub through the paired, encrypted link (`vesta-link`),
/// never over plain HTTP on the LAN.
pub async fn bind_loopback(addr: SocketAddr) -> anyhow::Result<TcpListener> {
    ensure_loopback(addr)?;
    TcpListener::bind(addr)
        .await
        .with_context(|| format!("could not listen on {addr}"))
}

fn ensure_loopback(addr: SocketAddr) -> anyhow::Result<()> {
    if addr.ip().is_loopback() {
        Ok(())
    } else {
        bail!(
            "refusing to listen on {addr}: the hub only accepts connections from this machine \
             (127.0.0.1 or ::1); other devices connect through the paired, encrypted link"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refuses_non_loopback_addresses() {
        for addr in ["0.0.0.0:8080", "192.0.2.10:8080", "[::]:8080"] {
            let error = bind_loopback(addr.parse().unwrap()).await.err().unwrap();
            assert!(error.to_string().contains("refusing to listen"), "{error}");
        }
        let listener = bind_loopback("127.0.0.1:0".parse().unwrap()).await.unwrap();
        assert!(listener.local_addr().unwrap().ip().is_loopback());
    }
}
