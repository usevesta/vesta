//! Bringing a household's Tuya devices in by signing in to the app they
//! already use (Smart Life or Tuya Smart), from the wall panel:
//!
//! 1. the person types the "User Code" their app shows;
//! 2. the panel shows a code, they scan it with the app and confirm;
//! 3. VESTA reads the account's devices **once** (names, kinds, data
//!    points, local keys), listens for those devices on the home network to
//!    learn their address and protocol version, and shows what it found;
//! 4. the chosen devices become ordinary `config.json` entries, through the
//!    same mapping as `vesta-hubd tuya-import` (`crate::import`).
//!
//! From then on everything is local. Nothing of the account is stored,
//! and the session ends as soon as the account was read: VESTA asks the
//! service to end it (one request, a few seconds at most) and drops its
//! tokens. The same happens when the sign-in is cancelled or dropped while
//! the account is being read. If that request fails (a warning in the
//! Hub's log), VESTA still holds no token; the session then lapses at the
//! service by itself.
//!
//! # Where the protocol comes from
//!
//! This is Tuya's sign-in for third-party "device sharing" clients, the one
//! Home Assistant's Tuya integration uses since 2024.2. Tuya publishes no
//! prose specification; the wire format here was read from public sources
//! and written anew in Rust for interoperability (no code was copied):
//!
//! - Tuya's `tuya-device-sharing-sdk` 0.2.15 (Python, MIT License,
//!   © 2023 Tuya): `tuya_sharing/user.py` (the two sign-in requests),
//!   `customerapi.py` (signing and encryption, see [`seal`]), `home.py` and
//!   `device.py` (homes, devices, data points).
//! - Home Assistant's `homeassistant/components/tuya/config_flow.py`
//!   (Apache-2.0): the order of the calls, what the scanned code holds
//!   (`tuyaSmart--qrLogin?token=<token>`) and the fields of a sign-in.
//!
//! # The registration (why this is not offered yet)
//!
//! The service identifies the calling project by a client ID and a
//! "schema", which Tuya issues to each integrator. VESTA must use its own
//! and never another project's, so none is in this repository. The provider
//! takes a [`Registration`]; the hub reads it from the environment
//! variables [`ENV_CLIENT_ID`] and [`ENV_SCHEMA`] ([`provider_from_env`]),
//! or, for an app built with them (`vesta_drivers::tuya_registration`),
//! from the build, and offers nothing when there is neither. A registration is not a
//! household's setting (it belongs to whoever builds and distributes the
//! app), which is why it is not in `config.json`.
//!
//! **Not tried against the real service**: there is no registration yet, so
//! everything here is tested against payload shapes taken from the SDK's
//! source. The crate's `README.md` lists what remains to be confirmed with
//! a real sign-in.

mod api;
mod seal;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use vesta_core::{
    AccountFailure, AccountFlow, AccountInput, AccountInputKind, AccountProvider,
    AccountProviderInfo, DeviceConfig, DriverError, EndpointType, FlowStep, FoundStatus,
    FoundThing, LocalizedText, Timestamp, async_trait,
};

use self::api::{Api, ApiError, CloudDevice, Login, Scanned};
pub use self::api::{ENV_CLIENT_ID, ENV_SCHEMA, Registration};
use crate::config::DataPoint;
use crate::discovery::Discovery;
use crate::import::{Existing, Hint, ListedDevice, Options, SkipReason, import_listed};
use crate::model::Model;

/// Opaque to the frontend; not the driver key.
const PROVIDER_ID: &str = "smart_life";
/// What the app expects to scan, before the token.
const QR_PREFIX: &str = "tuyaSmart--qrLogin?token=";
/// Longest user code accepted (the app's are much shorter).
const MAX_USER_CODE_CHARS: u16 = 32;

/// How a sign-in paces itself. Tests shorten everything.
#[derive(Debug, Clone, Copy)]
struct Timing {
    /// Each request to the service.
    request: Duration,
    /// Between two checks of whether the code was scanned. The SDK has no
    /// loop of its own (Home Assistant checks once, when the person
    /// presses a button); this keeps VESTA to a gentle pace.
    poll_every: Duration,
    /// One such check: `step()` must return quickly.
    poll_timeout: Duration,
    /// How long a code stays on screen. The service's own limit is not
    /// documented.
    scan_for: Duration,
    /// Checks that got no answer, in a row, before giving up.
    offline_after: u32,
    /// After reading the account: how long to wait for devices that were
    /// not heard on the network yet (they announce themselves every few
    /// seconds; listening starts when the sign-in does).
    listen: Duration,
    /// Ending the session at the service, also after a cancelled sign-in.
    sign_out: Duration,
    /// While waiting for the scan the service refuses every check with a
    /// code. The SDK does not say which code means what, so nothing is
    /// read into one. But when the code stops being the one the service
    /// gave while the code on screen was fresh, and the new one comes this
    /// many times in a row, waiting on is pointless: the sign-in stops.
    odd_refusals: u32,
}

impl Timing {
    const DEFAULT: Self = Self {
        request: Duration::from_secs(15),
        poll_every: Duration::from_secs(3),
        poll_timeout: Duration::from_secs(4),
        scan_for: Duration::from_secs(180),
        offline_after: 4,
        listen: Duration::from_secs(8),
        sign_out: Duration::from_secs(5),
        odd_refusals: 3,
    };
}

fn text(en: &str, es: &str) -> LocalizedText {
    LocalizedText::new(en, es)
}

/// Signing in to the Smart Life / Tuya Smart app to bring its devices in.
pub struct TuyaAccount {
    api: Arc<Api>,
    /// `None`: the hub-wide listener.
    discovery: Option<Arc<Discovery>>,
    timing: Timing,
}

impl std::fmt::Debug for TuyaAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TuyaAccount").finish_non_exhaustive()
    }
}

impl TuyaAccount {
    /// For the project registered with Tuya as `registration`.
    pub fn new(registration: Registration) -> Result<Self, DriverError> {
        Ok(Self {
            api: Arc::new(Api::new(registration, Timing::DEFAULT.request)?),
            discovery: None,
            timing: Timing::DEFAULT,
        })
    }
}

/// The provider, when a registration is configured in the environment
/// ([`ENV_CLIENT_ID`], [`ENV_SCHEMA`]); `None` otherwise: the app is then
/// simply not offered.
pub fn provider_from_env() -> Option<Arc<dyn AccountProvider>> {
    let registration = Registration::from_env()?;
    match TuyaAccount::new(registration) {
        Ok(account) => Some(Arc::new(account)),
        Err(error) => {
            tracing::warn!(%error, "signing in to the Tuya apps is not available");
            None
        }
    }
}

#[async_trait]
impl AccountProvider for TuyaAccount {
    fn info(&self) -> AccountProviderInfo {
        AccountProviderInfo {
            id: PROVIDER_ID.to_owned(),
            name: "Smart Life".to_owned(),
            summary: text(
                "Plugs, switches and robot vacuums you use with the Smart Life or Tuya Smart app",
                "Enchufes, interruptores y robots aspiradores que usas con la app Smart Life o Tuya Smart",
            ),
            way: None,
        }
    }

    async fn begin(
        &self,
        existing: Vec<DeviceConfig>,
    ) -> Result<Box<dyn AccountFlow>, AccountFailure> {
        // Listening starts now: while the person types and scans, the
        // devices on the network announce themselves.
        let discovery = self.discovery.clone().unwrap_or_else(Discovery::shared);
        Ok(Box::new(Flow {
            api: Arc::clone(&self.api),
            discovery,
            timing: self.timing,
            existing: Existing::from_devices(&existing),
            stage: Stage::Ask { error: None },
        }))
    }
}

/// One thing of the account, and its entry for the home when it can be
/// added.
struct Found {
    thing: FoundThing,
    config: Option<DeviceConfig>,
}

struct Scan {
    user_code: String,
    token: String,
    expires_at: Option<Timestamp>,
    deadline: Instant,
    next_poll: Instant,
    failures: u32,
    /// The refusal code of the first check, while the code was fresh.
    waiting_code: Option<String>,
    /// Another code, and how many times in a row it came.
    odd: Option<(String, u32)>,
}

enum Stage {
    Ask {
        error: Option<AccountFailure>,
    },
    Scan(Scan),
    Working {
        task: JoinHandle<Result<Vec<Found>, AccountFailure>>,
        /// Dropping this (with the sign-in) tells the task to stop
        /// reading and end the session.
        _held: oneshot::Receiver<()>,
    },
    Review(Vec<Found>),
    Failed(AccountFailure),
}

struct Flow {
    api: Arc<Api>,
    discovery: Arc<Discovery>,
    timing: Timing,
    existing: Existing,
    stage: Stage,
}

/// What a person can have typed as their code: no spaces, nothing odd.
fn valid_user_code(code: &str) -> bool {
    !code.is_empty()
        && code.chars().count() <= usize::from(MAX_USER_CODE_CHARS)
        && code.bytes().all(|b| b.is_ascii_graphic())
}

fn ask(error: Option<AccountFailure>) -> FlowStep {
    FlowStep::Ask {
        title: text("Type your code from the app", "Escribe tu código de la app"),
        help: vec![
            text(
                "Open the Smart Life (or Tuya Smart) app on your phone.",
                "Abre la app Smart Life (o Tuya Smart) en tu móvil.",
            ),
            text(
                "Tap “Me” at the bottom, then the gear at the top right.",
                "Toca «Yo» abajo y después la rueda dentada de arriba a la derecha.",
            ),
            text(
                "Tap “Account and Security” and look for “User Code”.",
                "Toca «Cuenta y seguridad» y busca «Código de usuario».",
            ),
            text(
                "Type that code here exactly as you see it: capital and small letters matter.",
                "Escribe aquí ese código tal como lo ves: las mayúsculas y minúsculas importan.",
            ),
        ],
        input: AccountInput {
            kind: AccountInputKind::Code,
            label: text("User Code", "Código de usuario"),
            max_chars: MAX_USER_CODE_CHARS,
            skip: None,
        },
        error,
    }
}

fn scan(payload: String, expires_at: Option<Timestamp>) -> FlowStep {
    FlowStep::Scan {
        title: text(
            "Scan this code with the app",
            "Escanea este código con la app",
        ),
        help: vec![
            text(
                "In the app, go to “Home”, tap “+” at the top right and choose “Scan”.",
                "En la app, ve a «Inicio», toca «+» arriba a la derecha y elige «Escanear».",
            ),
            text(
                "Point your phone at this code.",
                "Apunta el móvil a este código.",
            ),
            text(
                "On your phone, confirm that you want to sign in. Then wait here.",
                "En el móvil, confirma que quieres iniciar sesión. Después espera aquí.",
            ),
        ],
        payload,
        expires_at,
    }
}

/// What a Tuya category mostly is, for the icon of a thing that cannot be
/// added (Tuya's standard category codes).
fn kind_of_category(category: &str) -> EndpointType {
    match category {
        "dj" | "dd" | "dc" | "fwd" | "xdd" | "tgq" | "tgkg" => EndpointType::Light,
        "cz" | "pc" => EndpointType::Outlet,
        "kg" | "tdq" => EndpointType::Switch,
        "cl" | "clkg" => EndpointType::WindowCovering,
        "fs" | "fsd" | "fskg" => EndpointType::Fan,
        "ckmkzq" => EndpointType::GarageDoor,
        "ms" | "jtmspro" => EndpointType::Lock,
        "sp" => EndpointType::Camera,
        "sd" => EndpointType::RobotVacuum,
        _ => EndpointType::Sensor,
    }
}

/// Whether reading this device's data points is worth a request.
fn can_be_added(device: &CloudDevice, existing: &Existing) -> bool {
    !device.sub && Model::supports(&device.category) && !existing.tuya.contains_key(&device.id)
}

type Account = Vec<(CloudDevice, BTreeMap<String, DataPoint>)>;

/// The account's devices, with the data points of those that could be
/// added.
async fn read_account(api: &Api, login: &Login, existing: &Existing) -> Result<Account, ApiError> {
    let mut devices: Vec<CloudDevice> = Vec::new();
    for home in api.homes(login).await? {
        for device in api.home_devices(login, &home).await? {
            let known = devices.iter().any(|other| other.id == device.id);
            if !known && devices.len() < api::MAX_DEVICES {
                devices.push(device);
            }
        }
    }
    let mut account = Vec::with_capacity(devices.len());
    for device in devices {
        let mapping = if can_be_added(&device, existing) {
            match api.data_points(login, &device.id).await {
                Ok(mapping) => mapping,
                Err(ApiError::Offline) => return Err(ApiError::Offline),
                // This one shows as not supported.
                Err(_) => BTreeMap::new(),
            }
        } else {
            BTreeMap::new()
        };
        account.push((device, mapping));
    }
    Ok(account)
}

/// Turns the account's devices into what the panel shows and, for the
/// ones that can be added, their `config.json` entries.
fn review(account: Account, discovery: &Discovery, existing: &Existing) -> Vec<Found> {
    // Ids given out so far, so two new devices never get the same one.
    let mut taken = existing.clone();
    let mut found = Vec::with_capacity(account.len());
    for (index, (device, mapping)) in account.into_iter().enumerate() {
        let model_kind = (!device.sub && Model::supports(&device.category))
            .then(|| Model::new(&device.category, &mapping).ok())
            .flatten()
            .and_then(|model| model.kind());
        let name = if device.name.is_empty() {
            "Tuya device".to_owned()
        } else {
            device.name.clone()
        };
        let (status, config) = if existing.tuya.contains_key(&device.id) {
            (FoundStatus::AlreadyAdded, None)
        } else if model_kind.is_none() {
            (FoundStatus::Unsupported, None)
        } else {
            // Only what the device itself says on the network counts: the
            // account does not know its protocol version or local address.
            let heard: HashMap<String, Hint> = discovery
                .fresh(&device.id)
                .map(|seen| {
                    let hint = Hint {
                        ip: Some(seen.ip),
                        version: seen.version,
                    };
                    (device.id.clone(), hint)
                })
                .into_iter()
                .collect();
            let listed = ListedDevice {
                name: name.clone(),
                id: device.id.clone(),
                key: device.local_key.clone(),
                category: device.category.clone(),
                mapping,
                ip: None,
                version: None,
            };
            let imported = import_listed(
                vec![listed],
                &heard,
                &HashMap::new(),
                &taken,
                &Options::default(),
            );
            let skipped = imported.skipped.first().map(|skipped| &skipped.reason);
            match (imported.entries.into_iter().next(), skipped) {
                (Some(entry), _) => match serde_json::from_value::<DeviceConfig>(entry.json) {
                    Ok(config) => {
                        taken.ids.insert(entry.id);
                        (FoundStatus::Ready, Some(config))
                    }
                    Err(_) => (FoundStatus::Unsupported, None),
                },
                (None, Some(SkipReason::VersionUnknown)) => (FoundStatus::NotFound, None),
                _ => (FoundStatus::Unsupported, None),
            }
        };
        found.push(Found {
            thing: FoundThing {
                id: format!("thing_{}", index + 1),
                name,
                kind: model_kind.unwrap_or_else(|| kind_of_category(&device.category)),
                status,
                note: None,
            },
            config,
        });
    }
    found
}

/// Asks the service to end the session, within `limit`, and drops its
/// tokens. A failure leaves nothing to undo here: the session lapses at
/// the service by itself.
async fn end_session(api: &Api, login: Login, limit: Duration) {
    match tokio::time::timeout(limit, api.sign_out(&login)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(
            ?error,
            "could not end the session at the app's service; it lapses there by itself"
        ),
        Err(_) => tracing::warn!(
            "the app's service did not confirm the end of the session in time; it lapses there by itself"
        ),
    }
}

/// Signed in: read the account, end the session, wait a little for
/// devices not heard on the network yet.
///
/// Runs as its own task. `gone` closes when the sign-in is dropped
/// (cancelled, replaced, idle): reading stops at once, and the session is
/// still ended before the task finishes.
async fn fetch(
    api: Arc<Api>,
    login: Login,
    discovery: Arc<Discovery>,
    existing: Existing,
    timing: Timing,
    mut gone: oneshot::Sender<()>,
) -> Result<Vec<Found>, AccountFailure> {
    let account = tokio::select! {
        account = read_account(&api, &login, &existing) => Some(account),
        () = gone.closed() => None,
    };
    // Read, failed or cancelled: the session is not needed any more.
    end_session(&api, login, timing.sign_out).await;
    let Some(account) = account else {
        return Err(AccountFailure::Gone);
    };
    let account = account.map_err(|error| match error {
        ApiError::Offline => AccountFailure::Offline,
        other => {
            tracing::warn!(error = ?other, "could not read the app account's devices");
            AccountFailure::Other
        }
    })?;
    if account.is_empty() {
        return Err(AccountFailure::NothingFound);
    }
    let deadline = Instant::now() + timing.listen;
    let heard = async {
        for (device, _) in &account {
            if can_be_added(device, &existing) {
                let left = deadline.saturating_duration_since(Instant::now());
                discovery.wait_for(&device.id, left).await;
            }
        }
    };
    tokio::select! {
        () = heard => {}
        () = gone.closed() => return Err(AccountFailure::Gone),
    }
    Ok(review(account, &discovery, &existing))
}

impl Flow {
    /// Moves on when something happened: the code was scanned, expired,
    /// or the account was read.
    async fn advance(&mut self) {
        match &mut self.stage {
            Stage::Scan(scan) => {
                if Instant::now() >= scan.deadline {
                    self.stage = Stage::Failed(AccountFailure::Expired);
                    return;
                }
                if Instant::now() < scan.next_poll {
                    return;
                }
                let result = self
                    .api
                    .login_result(&scan.token, &scan.user_code, self.timing.poll_timeout)
                    .await;
                scan.next_poll = Instant::now() + self.timing.poll_every;
                match result {
                    Ok(Scanned::Yes(login)) => {
                        let (gone, held) = oneshot::channel();
                        let task = tokio::spawn(fetch(
                            Arc::clone(&self.api),
                            login,
                            Arc::clone(&self.discovery),
                            self.existing.clone(),
                            self.timing,
                            gone,
                        ));
                        self.stage = Stage::Working { task, _held: held };
                    }
                    Ok(Scanned::No(code)) => {
                        scan.failures = 0;
                        let waiting = scan.waiting_code.get_or_insert_with(|| code.clone());
                        if *waiting == code {
                            scan.odd = None;
                            return;
                        }
                        let times = match &scan.odd {
                            Some((odd, times)) if *odd == code => times + 1,
                            _ => 1,
                        };
                        if times >= self.timing.odd_refusals {
                            // Expired, declined or something else: the SDK
                            // does not say, so neither does VESTA.
                            tracing::warn!(
                                code,
                                "the app's service stopped waiting for the scan; the sign-in ends"
                            );
                            self.stage = Stage::Failed(AccountFailure::Other);
                        } else {
                            scan.odd = Some((code, times));
                        }
                    }
                    Err(ApiError::Offline) => {
                        scan.failures += 1;
                        if scan.failures >= self.timing.offline_after {
                            self.stage = Stage::Failed(AccountFailure::Offline);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(?error, "the app's service gave an unusable sign-in");
                        self.stage = Stage::Failed(AccountFailure::Other);
                    }
                }
            }
            Stage::Working { task, .. } if task.is_finished() => {
                self.stage = match task.await {
                    Ok(Ok(found)) => Stage::Review(found),
                    Ok(Err(reason)) => Stage::Failed(reason),
                    Err(_) => Stage::Failed(AccountFailure::Other),
                };
            }
            _ => {}
        }
    }

    fn refuse(&mut self, reason: AccountFailure) -> Result<(), AccountFailure> {
        self.stage = Stage::Ask {
            error: Some(reason),
        };
        Err(reason)
    }
}

#[async_trait]
impl AccountFlow for Flow {
    async fn step(&mut self) -> FlowStep {
        self.advance().await;
        match &self.stage {
            Stage::Ask { error } => ask(*error),
            Stage::Scan(scan) => scan_step(scan),
            Stage::Working { .. } => FlowStep::Working {
                title: text("Looking for your things…", "Buscando tus cosas…"),
            },
            Stage::Review(found) => FlowStep::Review {
                found: found.iter().map(|found| found.thing.clone()).collect(),
            },
            Stage::Failed(reason) => FlowStep::Failed { reason: *reason },
        }
    }

    async fn answer(&mut self, value: &str) -> Result<(), AccountFailure> {
        if !matches!(self.stage, Stage::Ask { .. }) {
            return Err(AccountFailure::Other);
        }
        let user_code = value.trim();
        if !valid_user_code(user_code) {
            return self.refuse(AccountFailure::WrongAnswer);
        }
        match self.api.qr_token(user_code).await {
            Ok(token) => {
                let expires_at = SystemTime::now()
                    .checked_add(self.timing.scan_for)
                    .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
                    .and_then(|since| i64::try_from(since.as_secs()).ok())
                    .and_then(|second| Timestamp::from_second(second).ok());
                let now = Instant::now();
                self.stage = Stage::Scan(Scan {
                    user_code: user_code.to_owned(),
                    token,
                    expires_at,
                    deadline: now + self.timing.scan_for,
                    next_poll: now + self.timing.poll_every,
                    failures: 0,
                    waiting_code: None,
                    odd: None,
                });
                Ok(())
            }
            Err(ApiError::Refused(code)) => {
                // The SDK documents no codes; the usual reason is a
                // mistyped user code.
                tracing::info!(code, "the app's service did not accept the user code");
                self.refuse(AccountFailure::WrongAnswer)
            }
            Err(ApiError::Offline) => self.refuse(AccountFailure::Offline),
            Err(ApiError::Unexpected(what)) => {
                tracing::warn!(what, "the app's service gave no code to scan");
                self.refuse(AccountFailure::Other)
            }
        }
    }

    async fn finish(&mut self, chosen: &[String]) -> Result<Vec<DeviceConfig>, AccountFailure> {
        let Stage::Review(found) = &mut self.stage else {
            return Err(AccountFailure::Gone);
        };
        let configs = found
            .iter_mut()
            .filter(|found| chosen.contains(&found.thing.id))
            .filter_map(|found| found.config.take())
            .collect();
        // Handed over once; the keys of what was not chosen go now.
        self.stage = Stage::Failed(AccountFailure::Gone);
        Ok(configs)
    }
}

fn scan_step(scan_state: &Scan) -> FlowStep {
    scan(
        format!("{QR_PREFIX}{}", scan_state.token),
        scan_state.expires_at,
    )
}
