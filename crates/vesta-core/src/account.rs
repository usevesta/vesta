//! Bringing things in from an app the household already uses (for example
//! the app their lights and plugs came with): the person signs in once on
//! the wall panel, usually by scanning a code with that app, and the home
//! learns those things and from then on controls them locally.
//!
//! Two layers:
//! - **Wire types** ([`AccountProviders`], [`AccountSession`],
//!   [`AccountStep`], …): what the panel and the Hub exchange. They are
//!   brand-free *data*: the app's own name and its instructions arrive as
//!   text supplied by the provider ([`LocalizedText`]), so neither the
//!   frontend nor `vesta-hub` ever knows a brand (AGENTS.md rule 1).
//! - **The seam** ([`AccountProvider`], [`AccountFlow`]): implemented by a
//!   driver crate, registered in `vesta-drivers`. A flow ends by handing
//!   the Hub ready [`DeviceConfig`] entries. Those hold device secrets and
//!   are never serialized to a client.
//!
//! The internet is used only while the person is signing in. Nothing here
//! is needed to keep controlling the home afterwards.
//!
//! The same seam adds **something new**: a device out of its box, not on
//! the home's network yet (`docs/architecture/new-devices.md`). A provider
//! says how it adds things ([`AddWay`]); a new device's flow uses a few
//! more steps ([`FlowStep::Nearby`], [`FlowStep::Pick`], [`FlowStep::Wait`],
//! [`FlowStep::Wifi`], [`FlowStep::Stopped`]), talks to the device through a
//! radio the Hub lends it ([`NearbyRadio`]), receives the home's Wi-Fi as
//! [`WifiCredentials`] (the Hub owns that step), and may leave work that
//! must finish once its devices are saved ([`AccountFlow::saved`]).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use zeroize::Zeroizing;

use crate::config::DeviceConfig;
use crate::device::EndpointType;
use crate::id::DeviceId;
use crate::pairing::QrMatrix;

/// Sign-ins in progress at once; starting more drops the oldest.
pub const MAX_ACCOUNT_SESSIONS: usize = 4;
/// A sign-in nobody touched for this long is dropped.
pub const ACCOUNT_SESSION_IDLE_SECS: u64 = 900;
/// Longest answer a person can type into an [`AccountInput`] (a key made
/// on a vendor's website can be long; a code or a password is shorter).
pub const MAX_ACCOUNT_ANSWER_CHARS: usize = 512;

/// Text a provider supplies in every UI language. Brand-specific words
/// ("Open the app, then Me → Settings") can only come from the driver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LocalizedText {
    pub en: String,
    pub es: String,
}

impl LocalizedText {
    pub fn new(en: impl Into<String>, es: impl Into<String>) -> Self {
        Self {
            en: en.into(),
            es: es.into(),
        }
    }
}

/// How a provider adds things, which also says where the panel offers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AddWay {
    /// Signing in to an app the household uses ("From another app").
    #[default]
    Account,
    /// Finding things already on the home network ("Something already on
    /// your Wi-Fi").
    OnNetwork,
    /// A device out of its box, set up through a radio near it ("Something
    /// new"). One at a time per home, at home only.
    NewNearby,
    /// A device with a code on it or its box (Matter, later). At home only.
    Code,
    /// A device another app shares, with a number that app shows (Matter,
    /// later). At home only.
    Shared,
}

impl AddWay {
    /// The flow takes the home's Wi-Fi or talks to a device near the person:
    /// only from the home network, never from away.
    pub const fn at_home_only(self) -> bool {
        matches!(self, Self::NewNearby | Self::Code | Self::Shared)
    }
}

/// An app the household can bring things in from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AccountProviderInfo {
    /// Stable and opaque to the frontend (`snake_case`). Not a driver key.
    pub id: String,
    /// The app's own name as people know it. Never translated.
    pub name: String,
    /// One line: what comes with it ("Lights, plugs and blinds you use
    /// with this app").
    pub summary: LocalizedText,
    /// How it adds things. Absent: [`AddWay::Account`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub way: Option<AddWay>,
}

impl AccountProviderInfo {
    pub fn way(&self) -> AddWay {
        self.way.unwrap_or_default()
    }
}

/// `GET /api/v1/accounts`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
pub struct AccountProviders {
    pub providers: Vec<AccountProviderInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AccountInputKind {
    /// A short code the app shows (letters and digits): big, spaced input.
    Code,
    Text,
    /// Hidden while typing.
    Secret,
}

/// Something the person types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AccountInput {
    pub kind: AccountInputKind,
    pub label: LocalizedText,
    pub max_chars: u16,
    /// The answer is optional: the panel also offers a way to go on
    /// without it, with this label ("Go on without it"), which sends
    /// `POST …/skip` ([`AccountFlow::skip`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub skip: Option<LocalizedText>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum FoundStatus {
    /// Can be added now.
    Ready,
    /// Already in this home.
    AlreadyAdded,
    /// A kind of thing this home cannot show yet.
    Unsupported,
    /// Known to the app, but it did not answer on the home network (off,
    /// unplugged, or on another network).
    NotFound,
}

/// One thing the app knows about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FoundThing {
    /// Opaque, valid within this sign-in only.
    pub id: String,
    /// Its name in the app.
    pub name: String,
    /// What it is, for the icon.
    pub kind: EndpointType,
    pub status: FoundStatus,
    /// One sentence about it, when the person can do something about it
    /// (e.g. why it cannot be added here, and what to do instead). Plain
    /// words, never an address or a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub note: Option<LocalizedText>,
}

/// Why a sign-in stopped, in terms a person can act on. Details stay in
/// the Hub's log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum AccountFailure {
    /// The code on screen was not scanned in time.
    #[error("the code expired")]
    Expired,
    /// What the person typed was not accepted.
    #[error("the answer was not accepted")]
    WrongAnswer,
    /// The person said no in the app.
    #[error("declined in the app")]
    Declined,
    /// No internet, or the app's service did not answer.
    #[error("the app's service could not be reached")]
    Offline,
    /// The app's service takes no more requests for now (a daily limit).
    #[error("the app's service takes no more requests for now")]
    TryLater,
    /// The app has no things.
    #[error("nothing was found")]
    NothingFound,
    /// There is no such sign-in any more (it timed out or was replaced).
    #[error("this sign-in is gone")]
    Gone,
    /// The things could not be saved in this home.
    #[error("could not save")]
    SaveFailed,
    #[error("something went wrong")]
    Other,
}

/// What the panel shows now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum AccountStep {
    /// Ask for something typed, with numbered instructions.
    Ask {
        title: LocalizedText,
        help: Vec<LocalizedText>,
        input: AccountInput,
        /// The previous answer was refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        error: Option<AccountFailure>,
    },
    /// Show a code to scan with the app. The panel keeps asking for the
    /// session until the step changes.
    Scan {
        title: LocalizedText,
        help: Vec<LocalizedText>,
        qr: QrMatrix,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expires_at: Option<Timestamp>,
    },
    /// Busy (signing in, looking for things). The panel keeps asking.
    Working {
        title: LocalizedText,
    },
    /// What was found; the person chooses what to add.
    Review {
        found: Vec<FoundThing>,
    },
    /// Finished: `added` things are in the home now.
    Done {
        added: u32,
    },
    Failed {
        reason: AccountFailure,
    },
}

/// A step only something new has (`docs/architecture/new-devices.md`),
/// carried in [`AccountSession::new_step`] beside a `step` today's panel
/// already shows (`working` with the same title, or `failed` when it
/// stopped). Its own type until the interface's redesign shows them; then
/// they can join [`AccountStep`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum NewStep {
    /// Something new: do this next to it. A screen with a radio to lend
    /// lends it and moves on; one without says to use a phone.
    Nearby {
        title: LocalizedText,
        help: Vec<LocalizedText>,
    },
    /// Something new: which one is it? One choice, closest first, answered
    /// with its id (`POST …/answer`).
    Pick {
        title: LocalizedText,
        help: Vec<LocalizedText>,
        options: Vec<FoundThing>,
    },
    /// Something new: the flow watches for something the person does (a
    /// switch flipped a number of times). The panel keeps asking.
    Wait {
        title: LocalizedText,
        help: Vec<LocalizedText>,
        /// Show "Now" this long after this answer arrived.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        now_after_ms: Option<u32>,
        /// A way to do without it ("I can't do that"), with this label
        /// (`POST …/skip`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        skip: Option<LocalizedText>,
    },
    /// Something new: which Wi-Fi the device should use, and its password
    /// (`POST …/wifi`). Owned by the Hub, the same for every brand.
    Wifi {
        networks: Vec<SeenNetwork>,
        /// This phone typed the password of this network earlier, and may
        /// use it again (`remembered`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        remembered: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        error: Option<WifiProblem>,
    },
    /// Something new stopped. `help` is what to do (the provider's words:
    /// how to reset this model, say).
    Stopped {
        reason: AddProblem,
        help: Vec<LocalizedText>,
    },
}

/// `POST /api/v1/accounts/{provider}/sessions`,
/// `GET /api/v1/account-sessions/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AccountSession {
    /// Opaque and unguessable.
    pub id: String,
    pub provider: AccountProviderInfo,
    pub step: AccountStep,
    /// Once it is done: the ids the things it added have in the home, so
    /// the panel can ask their names and rooms. Absent before, or when
    /// nothing was added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub new_things: Option<Vec<String>>,
    /// The step of something new to show instead of `step`, when the flow
    /// is at one of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub new_step: Option<NewStep>,
}

/// `POST /api/v1/account-sessions/{id}/answer`: what the person typed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AccountAnswer {
    pub value: String,
}

impl fmt::Debug for AccountAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccountAnswer(<redacted>)")
    }
}

/// `POST /api/v1/account-sessions/{id}/add`: the [`FoundThing::id`]s to add.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
pub struct AccountChoice {
    pub things: Vec<String>,
}

// ---------------------------------------------------------------------------
// Something new: the steps a device out of its box adds
// ---------------------------------------------------------------------------

/// How well a device hears a network, from where it is installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    Weak,
    Fair,
    Good,
}

/// What a network asks of whoever joins it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WifiSecurity {
    /// No password: anyone nearby can use it.
    Open,
    /// A password (WPA, WPA2, WPA3).
    Protected,
    /// A user name as well (enterprise): a device cannot use it.
    NeedsUser,
    /// An old kind (WEP): a device should not use it.
    Old,
    /// Something the device reported that is not listed here: offered with
    /// a password field, and the device's own join decides.
    Unknown,
}

impl WifiSecurity {
    /// A device can be given this network.
    pub const fn usable(self) -> bool {
        !matches!(self, Self::NeedsUser | Self::Old)
    }
}

/// A network the device itself hears (its own scan), never one the phone
/// or the Hub is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SeenNetwork {
    /// Its name; absent for a hidden network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub name: Option<String>,
    pub signal: Signal,
    pub security: WifiSecurity,
}

/// Why the last Wi-Fi answer did not work. The step stays, to try again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WifiProblem {
    /// It could not join (most often the password).
    CouldNotJoin,
    /// It could not join, and it hears that network faintly.
    TooFar,
    /// A network it cannot use (needs a user name, or WEP).
    CannotUse,
    /// That network needs a password and none was given.
    PasswordNeeded,
}

/// Why a flow for something new stopped, in terms a person can act on;
/// what to do next comes as the provider's own help. A closed list of its
/// own beside [`AccountFailure`]: the panel's words for these are written
/// (`new-devices.md`, section 5) and come with the interface's redesign,
/// when the two lists can become one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AddProblem {
    /// Nothing new near the phone.
    NothingNear,
    /// The device stopped waiting to be set up (its window closed).
    StoppedWaiting,
    /// It is already set up (another home, another app, a password on it).
    AlreadySetUp,
    /// Someone changed it: it is not as it left the factory.
    Changed,
    /// Someone else put a password on it while it was being set up.
    PasswordTaken,
    /// It is a kind of thing this home cannot show yet; nothing was changed.
    NotSupported,
    /// The connection with it was lost (too far, or it went quiet).
    OutOfReach,
    /// Two things nearby claim to be it: nothing was sent to either.
    TwoClaim,
    /// The person's check did not match (three tries).
    NoMatch,
    /// It joined the Wi-Fi, but the home cannot find it there.
    NotFoundOnNetwork,
    /// It could not join the Wi-Fi after three tries.
    WifiFailed,
    /// There is no radio to reach it (no phone lent one).
    NoRadio,
    /// Shared from another app: it has no room for one more app; remove
    /// it from an app no longer used, then try again.
    DeviceFull,
    /// Its maker could not be confirmed: it may be newer than this version
    /// of VESTA ("Update VESTA and try again"). Nothing was left on it.
    CantVerify,
    /// It did not pass VESTA's check: it may not be genuine. Nothing was
    /// left on it.
    FailedCheck,
    /// A door lock or an opener whose maker could not be confirmed: never
    /// added. Nothing was left on it.
    LockNotVerified,
    /// The panel's date and time are wrong, so nothing can be checked.
    WrongClock,
    /// The device said no while being added. Nothing was left on it.
    RefusedByDevice,
}

/// `POST /api/v1/account-sessions/{id}/wifi`: the network for the device,
/// and its password, or the one this phone typed for it earlier. Read
/// straight into a [`WifiPassword`]; never written back out.
#[derive(Deserialize, TS)]
pub struct WifiAnswer {
    /// The network's name, as the device listed it or as typed (hidden).
    pub network: String,
    /// Exactly as typed (spaces too); absent for an open network, or with
    /// `remembered`.
    #[serde(default)]
    #[ts(optional, as = "Option<String>")]
    pub password: Option<WifiPassword>,
    /// Use the password this phone typed for `network` earlier. Taken only
    /// from the phone's app after its own face or fingerprint check (the
    /// `vesta-confirmed-by` header its own code sets, never the page).
    #[serde(default)]
    pub remembered: bool,
}

impl fmt::Debug for WifiAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WifiAnswer")
            .field("network", &self.network)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("remembered", &self.remembered)
            .finish()
    }
}

/// Longest network name (an SSID is at most 32 bytes).
pub const MAX_WIFI_NAME_BYTES: usize = 32;
/// Longest Wi-Fi password taken.
pub const MAX_WIFI_PASSWORD_CHARS: usize = 64;

/// The home's Wi-Fi password, held by the Hub for a moment: never
/// serialized, printed as `<redacted>`, wiped from memory when dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct WifiPassword(Zeroizing<String>);

impl WifiPassword {
    /// Exactly as typed.
    pub fn new(password: String) -> Self {
        Self(Zeroizing::new(password))
    }

    /// For the one request that gives it to the device.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for WifiPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl<'de> Deserialize<'de> for WifiPassword {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::new)
    }
}

/// The network a device is given: its name and, unless it is open, its
/// password. A flow drops it once it has been sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiCredentials {
    pub network: String,
    pub password: Option<WifiPassword>,
}

// ---------------------------------------------------------------------------
// The seam between the Hub and a driver crate
// ---------------------------------------------------------------------------

/// What a flow wants on screen. Like [`AccountStep`], except that a code to
/// scan is still its text (the Hub draws it) and there is no `Done`: the
/// Hub says that once it has added the devices.
#[derive(Clone, PartialEq, Eq)]
pub enum FlowStep {
    Ask {
        title: LocalizedText,
        help: Vec<LocalizedText>,
        input: AccountInput,
        error: Option<AccountFailure>,
    },
    Scan {
        title: LocalizedText,
        help: Vec<LocalizedText>,
        /// What the app expects to scan. Short-lived; never logged.
        payload: String,
        expires_at: Option<Timestamp>,
    },
    Working {
        title: LocalizedText,
    },
    Review {
        found: Vec<FoundThing>,
    },
    Failed {
        reason: AccountFailure,
    },
    /// See [`NewStep::Nearby`]: the flow needs a radio near the device
    /// and has none yet.
    Nearby {
        title: LocalizedText,
        help: Vec<LocalizedText>,
    },
    /// See [`NewStep::Pick`].
    Pick {
        title: LocalizedText,
        help: Vec<LocalizedText>,
        options: Vec<FoundThing>,
    },
    /// See [`NewStep::Wait`].
    Wait {
        title: LocalizedText,
        help: Vec<LocalizedText>,
        now_after: Option<Duration>,
        skip: Option<LocalizedText>,
    },
    /// The flow needs the home's Wi-Fi: the networks the device hears. The
    /// Hub asks for it and calls [`AccountFlow::wifi`].
    Wifi {
        networks: Vec<SeenNetwork>,
        error: Option<WifiProblem>,
    },
    /// See [`NewStep::Stopped`].
    Stopped {
        reason: AddProblem,
        help: Vec<LocalizedText>,
    },
}

impl fmt::Debug for FlowStep {
    /// Without the code to scan.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ask { .. } => "FlowStep::Ask",
            Self::Scan { .. } => "FlowStep::Scan(<redacted>)",
            Self::Working { .. } => "FlowStep::Working",
            Self::Review { .. } => "FlowStep::Review",
            Self::Failed { .. } => "FlowStep::Failed",
            Self::Nearby { .. } => "FlowStep::Nearby",
            Self::Pick { .. } => "FlowStep::Pick",
            Self::Wait { .. } => "FlowStep::Wait",
            Self::Wifi { .. } => "FlowStep::Wifi",
            Self::Stopped { .. } => "FlowStep::Stopped",
        })
    }
}

/// An app things can be brought in from. Implemented by a driver crate and
/// registered in `vesta-drivers`; the Hub only sees `Arc<dyn AccountProvider>`.
#[async_trait]
pub trait AccountProvider: Send + Sync + 'static {
    fn info(&self) -> AccountProviderInfo;

    /// What its devices look like over the air, for a provider that adds
    /// something new through a borrowed radio ([`AddWay::NewNearby`]).
    /// Given to the device lending its radio, never to the page; that
    /// device applies rules of its own on top (vendor ids only, nothing
    /// standard, no pairing).
    fn radio_filter(&self) -> Option<RadioFilter> {
        None
    }

    /// Starts a sign-in. `existing` is the home's current devices, so the
    /// flow can mark what is already added and pick ids that are free.
    async fn begin(
        &self,
        existing: Vec<DeviceConfig>,
    ) -> Result<Box<dyn AccountFlow>, AccountFailure>;
}

/// One sign-in in progress. Dropped when it finishes, fails, is cancelled
/// or sits idle: whatever it learned from the app's service (tokens) must
/// die with it.
#[async_trait]
pub trait AccountFlow: Send + 'static {
    /// What to show now. Called every second or two while the panel shows
    /// this sign-in, so this is where a flow checks whether the code was
    /// scanned. Must return quickly (a few seconds at most).
    async fn step(&mut self) -> FlowStep;

    /// The person typed `value` for the current [`FlowStep::Ask`].
    async fn answer(&mut self, value: &str) -> Result<(), AccountFailure>;

    /// The person chose to go on without answering the current
    /// [`FlowStep::Ask`], whose input offers it ([`AccountInput::skip`]).
    /// A flow that offers no such thing refuses (the default).
    async fn skip(&mut self) -> Result<(), AccountFailure> {
        Err(AccountFailure::Other)
    }

    /// The person chose these [`FoundThing::id`]s in [`FlowStep::Review`].
    /// A flow with something more to ask about them (an optional key, say)
    /// returns `true`: its [`step`](Self::step) is then an `Ask`, and once
    /// that is answered or skipped the Hub calls this again with the same
    /// choice. `false` (the default): nothing more to ask, the Hub goes on
    /// to [`finish`](Self::finish).
    async fn more_to_ask(&mut self, _chosen: &[String]) -> Result<bool, AccountFailure> {
        Ok(false)
    }

    /// The person chose these [`FoundThing::id`]s in [`FlowStep::Review`]:
    /// the device entries to add to the home, with ids that are not in
    /// `existing`. They carry device secrets.
    async fn finish(&mut self, chosen: &[String]) -> Result<Vec<DeviceConfig>, AccountFailure>;

    /// A person chose a thing in [`FlowStep::Pick`]: refused like an
    /// answer when it is not one of the options. The default takes it as
    /// an [`answer`](Self::answer).
    async fn pick(&mut self, id: &str) -> Result<(), AccountFailure> {
        self.answer(id).await
    }

    /// The home's Wi-Fi for the device, after [`FlowStep::Wifi`]. Refused
    /// by a flow that never asks for it (the default). Drop it once sent.
    async fn wifi(&mut self, _credentials: WifiCredentials) -> Result<(), AccountFailure> {
        Err(AccountFailure::Other)
    }

    /// A radio near the device, lent for this flow (by a phone, later the
    /// panel's own). Until then a flow that needs one shows
    /// [`FlowStep::Nearby`].
    fn attach_radio(&mut self, _radio: Arc<dyn NearbyRadio>) {}

    /// The radio lent is gone (the person left the flow, the phone left).
    fn radio_gone(&mut self) {}

    /// The entries [`finish`](Self::finish) handed over are saved, under
    /// these ids. Returns work that must finish whatever happens to the
    /// session afterwards (a new device given its password, say); the Hub
    /// runs it in a task of its own. The default leaves none.
    async fn saved(&mut self, _added: &[AddedDevice]) -> Option<Box<dyn AfterSaving>> {
        None
    }

    /// The flow ends before anything it found was saved: the person left,
    /// the session expired or made room for another, or the Hub ended it
    /// (too many refused answers or passwords, a step that failed or took
    /// too long, a crash). Undo what can be undone on the device (Matter's
    /// commissioning, later). Called before the flow is dropped, within a
    /// few seconds; the default does nothing.
    async fn cancel(&mut self) {}
}

/// A device a flow handed over, as it is now in the home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedDevice {
    /// The id the flow gave it.
    pub asked: DeviceId,
    /// The id it has in the home (another when that one was taken).
    pub id: DeviceId,
}

/// Work a flow leaves once its devices are saved; see
/// [`AccountFlow::saved`]. It runs to its end, or until the Hub stops.
/// `home` lets it change the entries its flow added, and only those, and
/// only while each is as this work left it: a device given its password
/// marks its entry protected, one someone else took is removed.
#[async_trait]
pub trait AfterSaving: Send + 'static {
    async fn run(self: Box<Self>, home: Arc<dyn SavedDevices>);
}

/// The changes the work after saving may make to the home: on the entries
/// its flow added only, and only while each is as this work last left it
/// (removed by the household, edited, or its id given to another device
/// since: refused). Given by the Hub.
#[async_trait]
pub trait SavedDevices: Send + Sync {
    /// Whether `id` is still in the home as this work last left it. Asked
    /// before anything is sent to the device that cannot be taken back.
    async fn still_there(&self, id: &DeviceId) -> bool;

    /// Replaces the driver settings of `id`: its name, room, parts and
    /// screens stay, and the device starts again with the new ones.
    async fn set_config(&self, id: &DeviceId, config: serde_json::Value) -> Result<(), SavedError>;

    /// Takes `id` out of the home.
    async fn remove(&self, id: &DeviceId) -> Result<(), SavedError>;
}

/// Why the home did not make a change after saving.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SavedError {
    /// Not an entry this work may change, or not as it left it.
    #[error("not an entry this work may change")]
    NotAllowed,
    /// The driver cannot run with those settings: nothing was saved.
    #[error("the driver cannot run with those settings")]
    Invalid,
    /// It could not be saved.
    #[error("the home could not save it")]
    Failed,
}

// ---------------------------------------------------------------------------
// The borrowed radio: brand-free Bluetooth LE operations a flow speaks its
// devices' protocol over
// ---------------------------------------------------------------------------

/// A 128-bit Bluetooth UUID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GattUuid(pub u128);

impl GattUuid {
    /// The Bluetooth Base UUID, `00000000-0000-1000-8000-00805F9B34FB`:
    /// every service and characteristic the Bluetooth SIG assigns (the
    /// 16- and 32-bit ones) is this with its number in the first 32 bits
    /// (Bluetooth Core Specification, Vol 3, Part B, 2.5.1).
    pub const BASE: Self = Self(0x0000_0000_0000_1000_8000_0080_5F9B_34FB);

    /// The full UUID of an assigned 16-bit number (`0x1812`, say).
    pub const fn assigned(number: u16) -> Self {
        Self(Self::BASE.0 | ((number as u128) << 96))
    }

    /// Assigned by the Bluetooth SIG (a standard service or
    /// characteristic, under the Base UUID), not a vendor's own 128-bit one.
    pub const fn is_standard(self) -> bool {
        self.0 & ((1u128 << 96) - 1) == Self::BASE.0
    }

    /// Its assigned number, when [standard](Self::is_standard).
    pub const fn number(self) -> Option<u32> {
        if self.is_standard() {
            // The top 32 bits: always fits.
            Some((self.0 >> 96) as u32)
        } else {
            None
        }
    }
}

impl fmt::Display for GattUuid {
    /// The usual form, `5f6d4f53-5f52-5043-5f53-56435f49445f`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let v = self.0;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            (v >> 96) as u32,
            (v >> 80) as u16,
            (v >> 64) as u16,
            (v >> 48) as u16,
            v & 0xFFFF_FFFF_FFFF
        )
    }
}

impl std::str::FromStr for GattUuid {
    type Err = InvalidGattUuid;

    /// The usual form only: 36 characters, hyphens where they belong.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let bytes = text.as_bytes();
        if bytes.len() != 36 {
            return Err(InvalidGattUuid);
        }
        let mut value = 0u128;
        for (at, byte) in bytes.iter().enumerate() {
            if matches!(at, 8 | 13 | 18 | 23) {
                if *byte != b'-' {
                    return Err(InvalidGattUuid);
                }
                continue;
            }
            let digit = char::from(*byte).to_digit(16).ok_or(InvalidGattUuid)?;
            value = (value << 4) | u128::from(digit);
        }
        Ok(Self(value))
    }
}

/// Not a UUID in its usual form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a UUID in its usual form")]
pub struct InvalidGattUuid;

/// What a provider's devices look like over the air: the vendor
/// manufacturer ids in their advertisements and the vendor GATT services
/// they offer. The device lending its radio narrows to it, and refuses
/// anything standard whatever the filter says.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RadioFilter {
    pub manufacturer_ids: Vec<u16>,
    pub services: Vec<GattUuid>,
}

/// One advertisement heard, valid within the flow that heard it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advert {
    /// Opaque, never a phone's own identifier for it, and the same for the
    /// same device for the whole flow (a scan again gives it again).
    pub id: String,
    /// Its manufacturer data, by manufacturer id (advertisement and scan
    /// response).
    pub manufacturer_data: Vec<(u16, Vec<u8>)>,
    pub services: Vec<GattUuid>,
    /// Received signal strength, in dBm.
    pub rssi: i16,
}

/// Why a radio operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RadioError {
    #[error("no radio is lent any more")]
    Gone,
    #[error("the device is out of reach")]
    OutOfReach,
    #[error("the radio did not do it in time")]
    Timeout,
    #[error("the radio refused it (outside what it lends)")]
    Refused,
}

/// A radio lent to a flow (a phone's, over the link).
#[async_trait]
pub trait NearbyRadio: Send + Sync {
    /// Advertisements matching the provider's filter, heard for `listen`.
    async fn scan(&self, listen: Duration) -> Result<Vec<Advert>, RadioError>;
    async fn connect(&self, advert: &str) -> Result<Box<dyn GattLink>, RadioError>;
}

/// One connection to a device through a lent radio.
#[async_trait]
pub trait GattLink: Send {
    /// The largest write and read the radio negotiated, so a flow sizes
    /// its chunks.
    fn mtu(&self) -> usize;
    async fn write(
        &mut self,
        service: GattUuid,
        characteristic: GattUuid,
        bytes: &[u8],
    ) -> Result<(), RadioError>;
    async fn read(
        &mut self,
        service: GattUuid,
        characteristic: GattUuid,
    ) -> Result<Vec<u8>, RadioError>;
    /// What the device notifies or indicates on a characteristic (Matter's
    /// commissioning over Bluetooth needs it), until the link closes.
    async fn subscribe(
        &mut self,
        service: GattUuid,
        characteristic: GattUuid,
    ) -> Result<tokio::sync::mpsc::Receiver<Vec<u8>>, RadioError>;
    async fn close(self: Box<Self>);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn standard_uuids_are_told_from_vendor_ones() {
        let hid = GattUuid::assigned(0x1812);
        assert_eq!(hid.to_string(), "00001812-0000-1000-8000-00805f9b34fb");
        assert!(hid.is_standard());
        assert_eq!(hid.number(), Some(0x1812));
        // A vendor's own service (Shelly's RPC service, from its docs).
        let vendor: GattUuid = "5f6d4f53-5f52-5043-5f53-56435f49445f".parse().unwrap();
        assert!(!vendor.is_standard());
        assert_eq!(vendor.number(), None);
        assert_eq!(vendor.to_string(), "5f6d4f53-5f52-5043-5f53-56435f49445f");
        // One bit off the Base UUID is a vendor's.
        assert!(!GattUuid(GattUuid::BASE.0 ^ 1).is_standard());
        for bad in [
            "",
            "5f6d4f53-5f52-5043-5f53-56435f49445",
            "5f6d4f53_5f52-5043-5f53-56435f49445f",
            "5f6d4f53-5f52-5043-5f53-56435f49445g",
            "+f6d4f53-5f52-5043-5f53-56435f49445f",
        ] {
            assert_eq!(bad.parse::<GattUuid>(), Err(InvalidGattUuid), "{bad}");
        }
    }
}
