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

use std::fmt;

use async_trait::async_trait;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::config::DeviceConfig;
use crate::device::EndpointType;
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

/// `POST /api/v1/accounts/{provider}/sessions`,
/// `GET /api/v1/account-sessions/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AccountSession {
    /// Opaque and unguessable.
    pub id: String,
    pub provider: AccountProviderInfo,
    pub step: AccountStep,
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
        })
    }
}

/// An app things can be brought in from. Implemented by a driver crate and
/// registered in `vesta-drivers`; the Hub only sees `Arc<dyn AccountProvider>`.
#[async_trait]
pub trait AccountProvider: Send + Sync + 'static {
    fn info(&self) -> AccountProviderInfo;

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
}
