//! The settings PIN: what separates "can add a guest" from "can add or
//! remove someone who lives here" for a person standing at the wall panel
//! (`docs/architecture/pairing.md`, threat model, "Someone who can touch
//! the panel").
//!
//! - **4 to 8 digits**, chosen on the panel. Anything else is refused as
//!   invalid and never counted as a guess: it cannot be the PIN.
//! - **Stored only as an Argon2id hash** (RFC 9106, RustCrypto's `argon2`)
//!   with a random 128-bit salt, behind a [`PinStore`]: [`JsonPinFile`]
//!   (`0600`, written atomically and fsynced, `schema_version` 2; version 1
//!   files are still read) or [`MemoryPinStore`] (`--dev`, tests).
//! - **Checked off the async executor** (`spawn_blocking`), compared in
//!   constant time, **one check at a time**: parallel requests cannot get
//!   more guesses than sequential ones, and at most one hash is in memory.
//! - **Rate limited across restarts**: [`FREE_ATTEMPTS`] wrong PINs in a
//!   row are free, then every wrong PIN locks checking for 30 s, 1 min,
//!   2 min, … up to an hour. While locked nothing is checked at all. A
//!   right PIN starts over. The count and the end of the lock are saved
//!   with the hash, and a guess is counted (saved as wrong) **before** it
//!   is looked at: a guess that cannot be recorded is not checked, and
//!   restarting the Hub or cutting its power, even in the middle of a
//!   check, gives no fresh guesses.
//! - **Fails closed** ([`PinState::Unknown`]): a record this Hub cannot
//!   use (damaged, from a newer version, unreadable) or no record at all
//!   while the home has phones of people who live here means "there is a
//!   PIN, and it cannot be checked". Every check is refused and no new PIN
//!   can be chosen from the panel; the rest of the home keeps working.
//!   Only a home without such phones (the installer's first step) or a
//!   record cleared on purpose by someone with the Hub's storage
//!   ([`PinRecord::cleared`]) lets the panel choose one.
//! - **One step**: a check or a change runs to its end as a task of its
//!   own, holding the one-at-a-time lock, and every save updates memory in
//!   the same blocking step. A request dropped half way (the panel went
//!   away) cannot leave memory and the store disagreeing, nor a change
//!   unannounced: every admin hears that the PIN was chosen or changed.
//! - A PIN is never logged, echoed in an error or kept after the request.
//!
//! Honest limits: a PIN this short cannot survive an offline search of its
//! hash (at most 10⁸ candidates), whatever the hash costs. The slow hash
//! buys time, the `0600` file and the rate limit are the real protection.
//! The lock runs on the monotonic clock while the Hub runs and on the wall
//! clock across a restart: a clock set ahead while the Hub is off ends a
//! lock early (it never resets the count), and a clock set back never makes
//! a lock longer than the count earned.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::broadcast;
use tokio::time::Instant;
use vesta_core::{PairingAlert, PairingAlertKind, Timestamp};

use crate::dashboard::write_private;

/// Shortest and longest settings PIN, in digits.
pub const MIN_PIN_DIGITS: usize = 4;
pub const MAX_PIN_DIGITS: usize = 8;

/// Wrong PINs in a row before checking locks.
pub(crate) const FREE_ATTEMPTS: u32 = 5;
/// The first lockout; each further wrong PIN doubles it.
pub(crate) const FIRST_LOCKOUT: Duration = Duration::from_secs(30);
/// The longest lockout. Once it is reached, one guess an hour: trying
/// every 4-digit PIN takes about 14 months (10 000 hours), and the right
/// one turns up after about 7 months on average; 6 digits take over a
/// century. This holds only because the count survives restarts.
pub(crate) const MAX_LOCKOUT: Duration = Duration::from_secs(60 * 60);

// Argon2id with OWASP's baseline parameters (also the crate's defaults):
// 19 MiB of memory, 2 passes, 1 lane, a 32-byte tag. One hash fills
// 2 × 19 MiB. Measured: about 12 ms on a recent laptop core (optimized;
// the workspace optimizes `argon2` in debug builds too). Estimated from
// that: 0.1 to 0.3 s on one core of a low-end Android tablet (Cortex-A53
// class). Slow enough to matter per guess, far below a second for the
// person typing, and little enough memory for a tablet that is also
// running the panel. One lane: the Hub must not need several cores for a
// PIN.
const MEMORY_KIB: u32 = 19 * 1024;
const PASSES: u32 = 2;
const LANES: u32 = 1;
const HASH_BYTES: usize = 32;
const SALT_BYTES: usize = 16;
const ALGORITHM: &str = "argon2id";
/// Upper bounds for a stored record: a damaged or planted file must not
/// make the Hub allocate gigabytes or hash for minutes.
const MAX_MEMORY_KIB: u32 = 64 * 1024;
const MAX_PASSES: u32 = 8;
const MAX_LANES: u32 = 4;
/// PIN alerts buffered per admin session.
const ALERTS_BUFFERED: usize = 8;

/// `true` for 4 to 8 ASCII digits.
pub(crate) fn is_valid_pin(pin: &str) -> bool {
    (MIN_PIN_DIGITS..=MAX_PIN_DIGITS).contains(&pin.len())
        && pin.bytes().all(|b| b.is_ascii_digit())
}

/// The Argon2id hash of a PIN: the tag, its salt and the parameters it
/// was made with, so they can be raised later without asking anyone for
/// their PIN again. Never the PIN. The field names are those of the
/// schema 1 file, which was this and nothing else.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PinHash {
    algorithm: String,
    memory_kib: u32,
    passes: u32,
    lanes: u32,
    /// Base64, no padding.
    salt: String,
    /// Base64, no padding.
    hash: String,
}

impl PinHash {
    /// Hashes `pin` with a fresh salt. CPU-heavy: call on a blocking thread.
    fn of(pin: &str) -> anyhow::Result<Self> {
        let mut salt = [0; SALT_BYTES];
        getrandom::fill(&mut salt)
            .map_err(|error| anyhow::anyhow!("the system random generator failed: {error}"))?;
        let mut hash = Self {
            algorithm: ALGORITHM.to_owned(),
            memory_kib: MEMORY_KIB,
            passes: PASSES,
            lanes: LANES,
            salt: STANDARD_NO_PAD.encode(salt),
            hash: String::new(),
        };
        hash.hash = STANDARD_NO_PAD.encode(hash.tag(pin, &salt)?);
        Ok(hash)
    }

    fn tag(&self, pin: &str, salt: &[u8]) -> anyhow::Result<[u8; HASH_BYTES]> {
        let params = Params::new(self.memory_kib, self.passes, self.lanes, Some(HASH_BYTES))
            .map_err(|error| anyhow::anyhow!("invalid PIN hash parameters: {error}"))?;
        let mut tag = [0; HASH_BYTES];
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(pin.as_bytes(), salt, &mut tag)
            .map_err(|error| anyhow::anyhow!("could not hash the PIN: {error}"))?;
        Ok(tag)
    }

    /// Salt and tag, after checking that this Hub can and should verify
    /// the hash.
    fn decoded(&self) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
        ensure!(self.algorithm == ALGORITHM, "unknown PIN hash algorithm");
        ensure!(
            self.memory_kib <= MAX_MEMORY_KIB
                && self.passes <= MAX_PASSES
                && self.lanes <= MAX_LANES,
            "PIN hash parameters are out of range"
        );
        Params::new(self.memory_kib, self.passes, self.lanes, Some(HASH_BYTES))
            .map_err(|error| anyhow::anyhow!("invalid PIN hash parameters: {error}"))?;
        let salt = STANDARD_NO_PAD
            .decode(&self.salt)
            .ok()
            .filter(|salt| (8..=64).contains(&salt.len()))
            .context("the PIN salt is damaged")?;
        let hash = STANDARD_NO_PAD
            .decode(&self.hash)
            .ok()
            .filter(|hash| hash.len() == HASH_BYTES)
            .context("the PIN hash is damaged")?;
        Ok((salt, hash))
    }

    /// Whether `pin` is the hashed PIN, in constant time with respect to
    /// the tags. CPU-heavy: call on a blocking thread.
    fn matches(&self, pin: &str) -> anyhow::Result<bool> {
        let (salt, hash) = self.decoded()?;
        let tag = self.tag(pin, &salt)?;
        Ok(bool::from(tag.as_slice().ct_eq(&hash)))
    }
}

/// What a [`PinStore`] keeps: the hash of the settings PIN, if one was
/// chosen, and the wrong PINs in a row with the lock they earned. `Debug`
/// prints nothing of it: with so few possible PINs, the hash is a secret
/// too.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct PinRecord {
    hash: Option<PinHash>,
    failures: u32,
    /// Wall-clock end of the lock, for the next start of the Hub.
    locked_until: Option<Timestamp>,
}

impl fmt::Debug for PinRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PinRecord(<redacted>)")
    }
}

/// How a record is written (`schema_version` 2).
#[derive(Serialize, Deserialize)]
struct RecordFile {
    schema_version: u32,
    /// `null`: no PIN (cleared on purpose).
    pin_hash: Option<PinHash>,
    #[serde(default)]
    failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    locked_until: Option<Timestamp>,
}

#[derive(Deserialize)]
struct SchemaVersion {
    schema_version: u32,
}

impl PinRecord {
    pub const SCHEMA_VERSION: u32 = 2;

    /// No PIN, on purpose: written by someone with the Hub's storage to
    /// let the panel choose a new PIN (a forgotten one), even though the
    /// home has phones of people who live here. Every admin hears when it
    /// is chosen. Also how a fresh [`MemoryPinStore::cleared`] starts.
    pub fn cleared() -> Self {
        Self::default()
    }

    /// A settings PIN has been chosen.
    pub fn has_pin(&self) -> bool {
        self.hash.is_some()
    }

    /// Wrong PINs in a row so far.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// The record as JSON. Never holds the PIN.
    pub(crate) fn to_json(&self) -> anyhow::Result<Vec<u8>> {
        let file = RecordFile {
            schema_version: Self::SCHEMA_VERSION,
            pin_hash: self.hash.clone(),
            failures: self.failures,
            locked_until: self.locked_until,
        };
        let mut json = serde_json::to_vec_pretty(&file).context("could not encode the PIN")?;
        json.push(b'\n');
        Ok(json)
    }

    /// Reads a record written by this or an earlier version (schema 1:
    /// the hash alone). Refuses what this Hub cannot use: a newer schema,
    /// a damaged file, a hash it should not verify. Errors never quote the
    /// file: it holds the hash.
    pub(crate) fn from_json(json: &[u8]) -> anyhow::Result<Self> {
        let Ok(SchemaVersion { schema_version }) = serde_json::from_slice(json) else {
            bail!("not a settings PIN record");
        };
        let record = match schema_version {
            1 => {
                let Ok(hash) = serde_json::from_slice::<PinHash>(json) else {
                    bail!("a damaged settings PIN record (schema 1)");
                };
                Self {
                    hash: Some(hash),
                    ..Self::default()
                }
            }
            2 => {
                let Ok(file) = serde_json::from_slice::<RecordFile>(json) else {
                    bail!("a damaged settings PIN record (schema 2)");
                };
                Self {
                    hash: file.pin_hash,
                    failures: file.failures,
                    locked_until: file.locked_until,
                }
            }
            newer if newer > Self::SCHEMA_VERSION => {
                bail!("the settings PIN was saved by a newer version of VESTA (schema {newer})")
            }
            other => bail!("unknown settings PIN schema {other}"),
        };
        if let Some(hash) = &record.hash {
            hash.decoded()?;
        }
        Ok(record)
    }

    /// The lock this record still holds `now` (on the wall clock), on the
    /// monotonic clock from `instant`. Never longer than the count earned.
    fn lock_from(&self, now: Timestamp, instant: Instant) -> Option<Instant> {
        let earned = lockout_after(self.failures)?;
        let left = Duration::try_from(self.locked_until?.duration_since(now)).ok()?;
        (!left.is_zero()).then(|| instant + left.min(earned))
    }
}

/// Where the settings PIN and its count of wrong guesses are kept.
pub trait PinStore: Send + Sync + 'static {
    /// What is stored; `None` when nothing is (no file yet). An error
    /// means there is something this Hub cannot use: the PIN then counts
    /// as set but unknown, so return an error rather than `None` when in
    /// doubt.
    fn load(&self) -> anyhow::Result<Option<PinRecord>>;

    /// Stores `record` so it survives a restart (and a power cut, once
    /// this returns). Called on a blocking thread, one save at a time. On
    /// error nothing may have changed.
    fn save(&self, record: &PinRecord) -> anyhow::Result<()>;
}

/// Keeps the PIN in memory only: a restart forgets it (`vesta-hubd --dev`,
/// tests). [`MemoryPinStore::default`] holds nothing, like a PIN file that
/// does not exist; [`MemoryPinStore::cleared`] holds a cleared record.
#[derive(Debug, Default)]
pub struct MemoryPinStore(Mutex<Option<PinRecord>>);

impl MemoryPinStore {
    /// Starts with [`PinRecord::cleared`]: the panel may choose a PIN even
    /// if the home already has phones of people who live here. For a
    /// simulated home, whose phones are made up and forgotten with the PIN.
    pub fn cleared() -> Self {
        Self(Mutex::new(Some(PinRecord::cleared())))
    }
}

impl PinStore for MemoryPinStore {
    fn load(&self) -> anyhow::Result<Option<PinRecord>> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone())
    }

    fn save(&self, record: &PinRecord) -> anyhow::Result<()> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(record.clone());
        Ok(())
    }
}

/// The PIN record as a small JSON file, readable by this user only
/// (`0600` on unix), replaced atomically and fsynced; its folder is
/// created when missing. A file this Hub cannot use is never overwritten
/// from the panel (see [`PinState::Unknown`]); how the owner recovers is
/// in `docs/architecture/pairing.md`.
#[derive(Debug, Clone)]
pub struct JsonPinFile {
    path: PathBuf,
}

impl JsonPinFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl PinStore for JsonPinFile {
    fn load(&self) -> anyhow::Result<Option<PinRecord>> {
        let json = match fs::read(&self.path) {
            Ok(json) => json,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("could not read {}", self.path.display()));
            }
        };
        PinRecord::from_json(&json)
            .map(Some)
            .with_context(|| format!("cannot use {}", self.path.display()))
    }

    fn save(&self, record: &PinRecord) -> anyhow::Result<()> {
        let json = record.to_json()?;
        // The PIN may be the first thing saved in a new data folder.
        if let Some(dir) = self.path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir)
                .with_context(|| format!("could not create {}", dir.display()))?;
        }
        write_private(&self.path, &json)
            .with_context(|| format!("could not write {}", self.path.display()))
    }
}

/// How long checking locks after `failures` wrong PINs in a row.
fn lockout_after(failures: u32) -> Option<Duration> {
    let doublings = failures.checked_sub(FREE_ATTEMPTS)?;
    let factor = 1_u32.checked_shl(doublings).unwrap_or(u32::MAX);
    Some(FIRST_LOCKOUT.saturating_mul(factor).min(MAX_LOCKOUT))
}

/// The settings PIN as the routes see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PinState {
    /// None chosen: the panel may choose the first one.
    NotSet,
    Set,
    /// There is one (or must be), and this Hub cannot check it.
    Unknown,
}

/// Why a PIN was not accepted or not changed.
#[derive(Debug)]
pub(crate) enum PinError {
    /// No PIN has been chosen yet.
    NotSet,
    /// See [`PinState::Unknown`]: nothing was checked or changed.
    Unknown,
    Wrong,
    /// Too many wrong PINs: nothing was checked.
    Locked {
        retry_after: Duration,
    },
    /// Not 4 to 8 digits: nothing was checked or counted.
    Invalid,
    /// Hashing or the store failed; nothing changed (a guess may have
    /// been counted). Details are for the Hub's log and never contain a
    /// PIN.
    Failed(anyhow::Error),
}

/// What the store held when it was opened, kept up to date with every
/// save.
#[derive(Clone)]
enum Stored {
    /// Nothing at all (no file).
    Missing,
    /// Something this Hub cannot use.
    Unusable,
    Record(PinRecord),
}

impl Stored {
    fn state(&self, household: bool) -> PinState {
        match self {
            Self::Record(record) if record.has_pin() => PinState::Set,
            // Cleared on purpose.
            Self::Record(_) => PinState::NotSet,
            Self::Missing if household => PinState::Unknown,
            Self::Missing => PinState::NotSet,
            Self::Unusable => PinState::Unknown,
        }
    }
}

struct Memory {
    stored: Stored,
    /// When checking unlocks, on the monotonic clock.
    locked_until: Option<Instant>,
}

struct Inner {
    store: RwLock<Arc<dyn PinStore>>,
    /// Never held across an `.await`.
    memory: Mutex<Memory>,
    /// Held for a whole check or change: one at a time.
    checking: tokio::sync::Mutex<()>,
    /// What admins hear from the Hub itself: the settings PIN chosen or
    /// changed, and a phone set up again with it ([`Pins::announce`]).
    alerts: broadcast::Sender<PairingAlert>,
}

/// The settings PIN of a running Hub: the one place that checks and
/// changes it. Starts with a [`MemoryPinStore`] that holds nothing.
pub(crate) struct Pins {
    inner: Arc<Inner>,
}

impl Default for Pins {
    fn default() -> Self {
        Self {
            inner: Arc::new(Inner {
                store: RwLock::new(Arc::new(MemoryPinStore::default())),
                memory: Mutex::new(Memory {
                    stored: Stored::Missing,
                    locked_until: None,
                }),
                checking: tokio::sync::Mutex::new(()),
                alerts: broadcast::channel(ALERTS_BUFFERED).0,
            }),
        }
    }
}

/// Whether a PIN was chosen for the first time or changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PinChange {
    Chosen,
    Changed,
}

impl Pins {
    /// Uses `store` from now on, starting with what it holds. A store
    /// this Hub cannot read does not stop it: the PIN counts as set but
    /// unknown, and the log says why.
    pub(crate) fn set_store(&self, store: Arc<dyn PinStore>) {
        let stored = match store.load() {
            Ok(None) => Stored::Missing,
            Ok(Some(record)) => Stored::Record(record),
            Err(error) => {
                tracing::error!(
                    error = %format!("{error:#}"),
                    "the settings PIN cannot be read: nothing that needs it can be done \
                     (adding or removing someone who lives here) until it is fixed; \
                     everything else keeps working (docs/architecture/pairing.md)"
                );
                Stored::Unusable
            }
        };
        let locked_until = match &stored {
            Stored::Record(record) => record.lock_from(Timestamp::now(), Instant::now()),
            Stored::Missing | Stored::Unusable => None,
        };
        *self.inner.memory() = Memory {
            stored,
            locked_until,
        };
        *self
            .inner
            .store
            .write()
            .unwrap_or_else(PoisonError::into_inner) = store;
    }

    /// The PIN as the panel sees it. `household`: the home has phones of
    /// people who live here (anyone who is not a guest), so it must have a
    /// PIN even when none is stored.
    pub(crate) fn state(&self, household: bool) -> PinState {
        self.inner.state(household)
    }

    /// When the next PIN will be looked at, if checking is locked.
    pub(crate) fn retry_at(&self) -> Option<Timestamp> {
        let left = self.inner.locked_for(Instant::now())?;
        Some(Timestamp::now().checked_add(left).unwrap_or(Timestamp::MAX))
    }

    /// "The settings PIN was chosen / changed", and what else the Hub
    /// announces with it ([`Pins::announce`]), as it happens.
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<PairingAlert> {
        self.inner.alerts.subscribe()
    }

    /// Tells every admin listening something the settings PIN was used
    /// for. Nobody listening is fine.
    pub(crate) fn announce(&self, alert: PairingAlert) {
        let _ = self.inner.alerts.send(alert);
    }

    /// Accepts `pin` if it is the settings PIN.
    pub(crate) async fn check(&self, pin: &str, household: bool) -> Result<(), PinError> {
        let inner = Arc::clone(&self.inner);
        let pin = pin.to_owned();
        one_step(async move {
            let _one_at_a_time = inner.checking.lock().await;
            let record = inner.usable(household)?;
            inner.verify(&record, pin).await?;
            // A right PIN starts over. If that cannot be saved, the count
            // stays as saved: stricter, never looser.
            let reset = PinRecord {
                failures: 0,
                locked_until: None,
                ..record
            };
            if let Err(failure) = inner.save(reset).await {
                tracing::warn!(error = %format!("{failure:#}"), "could not save the settings PIN");
            }
            Ok(())
        })
        .await
    }

    /// Chooses the first PIN, or replaces it when `current` is right.
    /// Every admin hears about it.
    pub(crate) async fn set(
        &self,
        current: Option<&str>,
        new: &str,
        household: bool,
    ) -> Result<PinChange, PinError> {
        if !is_valid_pin(new) {
            return Err(PinError::Invalid);
        }
        let inner = Arc::clone(&self.inner);
        let current = current.map(str::to_owned);
        let new = new.to_owned();
        one_step(async move {
            let _one_at_a_time = inner.checking.lock().await;
            let change = match inner.usable(household) {
                Ok(record) => {
                    // Not sending the current PIN is not a guess: nothing
                    // to count.
                    let current = current.ok_or(PinError::Wrong)?;
                    inner.verify(&record, current).await?;
                    PinChange::Changed
                }
                Err(PinError::NotSet) => PinChange::Chosen,
                Err(refused) => return Err(refused),
            };
            let store = inner.current_store();
            let memory = Arc::clone(&inner);
            tokio::task::spawn_blocking(move || {
                let record = PinRecord {
                    hash: Some(PinHash::of(&new)?),
                    ..PinRecord::default()
                };
                memory.save_now(&*store, record)
            })
            .await
            .context("PIN task failed")
            .and_then(|saved| saved)
            .map_err(PinError::Failed)?;
            match change {
                PinChange::Chosen => tracing::info!("a settings PIN was chosen"),
                PinChange::Changed => tracing::info!("the settings PIN was changed"),
            }
            let alert = match change {
                PinChange::Chosen => PairingAlertKind::PinChosen,
                PinChange::Changed => PairingAlertKind::PinChanged,
            };
            // No admin is listening: nobody to tell.
            let _ = inner.alerts.send(PairingAlert {
                kind: alert,
                phone: None,
                invitation: None,
            });
            Ok(change)
        })
        .await
    }
}

/// Runs `step` to its end as a task of its own: dropping the request that
/// awaits it does not stop it half way.
async fn one_step<T: Send + 'static>(
    step: impl Future<Output = Result<T, PinError>> + Send + 'static,
) -> Result<T, PinError> {
    tokio::spawn(step)
        .await
        .map_err(|failed| PinError::Failed(anyhow::anyhow!("PIN task failed: {failed}")))?
}

impl Inner {
    fn memory(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn current_store(&self) -> Arc<dyn PinStore> {
        Arc::clone(&*self.store.read().unwrap_or_else(PoisonError::into_inner))
    }

    fn state(&self, household: bool) -> PinState {
        self.memory().stored.state(household)
    }

    /// The record holding the PIN to check against.
    fn usable(&self, household: bool) -> Result<PinRecord, PinError> {
        let memory = self.memory();
        match (&memory.stored, memory.stored.state(household)) {
            (Stored::Record(record), PinState::Set) => Ok(record.clone()),
            (_, PinState::NotSet) => Err(PinError::NotSet),
            _ => Err(PinError::Unknown),
        }
    }

    fn locked_for(&self, now: Instant) -> Option<Duration> {
        self.memory()
            .locked_until?
            .checked_duration_since(now)
            .filter(|left| !left.is_zero())
    }

    /// Saves `record` and, only once it is saved, remembers it. On a
    /// blocking thread.
    fn save_now(&self, store: &dyn PinStore, record: PinRecord) -> anyhow::Result<()> {
        store.save(&record)?;
        self.memory().stored = Stored::Record(record);
        Ok(())
    }

    async fn save(self: &Arc<Self>, record: PinRecord) -> anyhow::Result<()> {
        let store = self.current_store();
        let memory = Arc::clone(self);
        tokio::task::spawn_blocking(move || memory.save_now(&*store, record))
            .await
            .context("PIN task failed")
            .and_then(|saved| saved)
    }

    /// Whether `pin` is the PIN in `record`. Call with `checking` held.
    /// The guess is saved as wrong before it is looked at; on a right PIN
    /// the caller saves what comes next.
    async fn verify(self: &Arc<Self>, record: &PinRecord, pin: String) -> Result<(), PinError> {
        if let Some(retry_after) = self.locked_for(Instant::now()) {
            return Err(PinError::Locked { retry_after });
        }
        if !is_valid_pin(&pin) {
            return Err(PinError::Invalid);
        }
        let Some(hash) = record.hash.clone() else {
            return Err(PinError::NotSet);
        };
        let failures = record.failures.saturating_add(1);
        let lockout = lockout_after(failures);
        let counted = PinRecord {
            failures,
            locked_until: lockout.map(|lockout| {
                Timestamp::now()
                    .checked_add(lockout)
                    .unwrap_or(Timestamp::MAX)
            }),
            ..record.clone()
        };
        // A guess that cannot be counted is not looked at.
        self.save(counted).await.map_err(PinError::Failed)?;

        let right = tokio::task::spawn_blocking(move || hash.matches(&pin))
            .await
            .context("PIN task failed")
            .and_then(|matched| matched)
            .map_err(PinError::Failed)?;
        if right {
            Ok(())
        } else {
            self.memory().locked_until = lockout.map(|lockout| Instant::now() + lockout);
            Err(PinError::Wrong)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn pins_are_four_to_eight_digits() {
        for ok in ["0000", "1234", "12345678", "00000000"] {
            assert!(is_valid_pin(ok), "{ok}");
        }
        for bad in [
            "",
            "123",
            "123456789",
            "12a4",
            "12 4",
            " 1234",
            "1234\n",
            "１２３４",
            "-123",
            "12.4",
        ] {
            assert!(!is_valid_pin(bad), "{bad}");
        }
    }

    fn with_pin(pin: &str) -> PinRecord {
        PinRecord {
            hash: Some(PinHash::of(pin).unwrap()),
            ..PinRecord::default()
        }
    }

    #[test]
    fn a_record_matches_only_its_pin_and_never_holds_it() {
        let hash = PinHash::of("482915").unwrap();
        assert!(hash.matches("482915").unwrap());
        assert!(!hash.matches("482916").unwrap());
        assert!(!hash.matches("4829").unwrap());

        let record = PinRecord {
            hash: Some(hash.clone()),
            ..PinRecord::default()
        };
        let json = String::from_utf8(record.to_json().unwrap()).unwrap();
        assert!(!json.contains("482915"));
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["schema_version"], 2);
        assert_eq!(value["failures"], 0);
        assert!(value.get("locked_until").is_none());
        let stored = &value["pin_hash"];
        assert_eq!(stored["algorithm"], "argon2id");
        assert_eq!(stored["memory_kib"], 19456);
        assert_eq!(
            (&stored["passes"], &stored["lanes"]),
            (&2.into(), &1.into())
        );
        assert_eq!(format!("{record:?}"), "PinRecord(<redacted>)");
        assert_eq!(PinRecord::from_json(json.as_bytes()).unwrap(), record);

        // A fresh salt every time: the same PIN never hashes the same.
        let again = PinHash::of("482915").unwrap();
        assert_ne!(hash.salt, again.salt);
        assert_ne!(hash.hash, again.hash);
        assert!(again.matches("482915").unwrap());
    }

    #[test]
    fn schema_one_files_are_still_read() {
        // What the first version wrote: the hash alone.
        let hash = PinHash::of("482915").unwrap();
        let mut v1 = serde_json::to_value(&hash).unwrap();
        v1["schema_version"] = 1.into();
        let record = PinRecord::from_json(v1.to_string().as_bytes()).unwrap();
        assert!(record.has_pin());
        assert_eq!(record.failures(), 0);
        assert!(record.hash.unwrap().matches("482915").unwrap());

        let cleared = PinRecord::cleared().to_json().unwrap();
        let cleared = PinRecord::from_json(&cleared).unwrap();
        assert!(!cleared.has_pin());
    }

    #[test]
    fn damaged_newer_or_costly_records_are_refused() {
        let good = serde_json::to_value(RecordFile {
            schema_version: 2,
            pin_hash: Some(PinHash::of("482915").unwrap()),
            failures: 0,
            locked_until: None,
        })
        .unwrap();
        let with = |edit: &dyn Fn(&mut serde_json::Value)| {
            let mut record = good.clone();
            edit(&mut record);
            record.to_string()
        };
        for (case, json) in [
            ("newer schema", with(&|r| r["schema_version"] = 3.into())),
            ("schema 0", with(&|r| r["schema_version"] = 0.into())),
            ("no schema", with(&|r| r["schema_version"] = "two".into())),
            (
                "other algorithm",
                with(&|r| r["pin_hash"]["algorithm"] = "md5".into()),
            ),
            (
                "huge memory",
                with(&|r| r["pin_hash"]["memory_kib"] = (4 * 1024 * 1024).into()),
            ),
            (
                "many passes",
                with(&|r| r["pin_hash"]["passes"] = 1000.into()),
            ),
            (
                "no memory",
                with(&|r| r["pin_hash"]["memory_kib"] = 0.into()),
            ),
            ("bad salt", with(&|r| r["pin_hash"]["salt"] = "!".into())),
            (
                "short hash",
                with(&|r| r["pin_hash"]["hash"] = "AAAA".into()),
            ),
            ("bad count", with(&|r| r["failures"] = (-1).into())),
            ("no hash field", with(&|r| r["pin_hash"] = "x".into())),
            ("truncated", good.to_string()[..20].to_owned()),
            ("a PIN in the clear", r#"{ "pin": "482915" }"#.to_owned()),
        ] {
            let refused = PinRecord::from_json(json.as_bytes());
            assert!(refused.is_err(), "{case}");
            let message = format!("{:#}", refused.unwrap_err());
            assert!(!message.contains("482915"), "{case}: {message}");
        }
    }

    #[test]
    fn lockouts_grow_from_thirty_seconds_to_an_hour() {
        for free in 0..FREE_ATTEMPTS {
            assert_eq!(lockout_after(free), None, "{free}");
        }
        let secs = |failures| lockout_after(failures).unwrap().as_secs();
        assert_eq!(secs(5), 30);
        assert_eq!(secs(6), 60);
        assert_eq!(secs(7), 120);
        assert_eq!(secs(11), 1920);
        assert_eq!(secs(12), 3600);
        assert_eq!(secs(40), 3600);
        assert_eq!(secs(u32::MAX), 3600);
    }

    #[tokio::test(start_paused = true)]
    async fn a_saved_lock_holds_what_is_left_of_it_and_never_more() {
        let now = Timestamp::now();
        let instant = Instant::now();
        let record = |failures, until: Option<Duration>| PinRecord {
            failures,
            locked_until: until.map(|until| now.checked_add(until).unwrap()),
            ..with_pin("482915")
        };
        let left = |record: PinRecord| {
            record
                .lock_from(now, instant)
                .map(|until| until.duration_since(instant).as_secs())
        };
        assert_eq!(left(record(5, Some(Duration::from_secs(20)))), Some(20));
        assert_eq!(left(record(6, Some(Duration::from_secs(60)))), Some(60));
        // A clock set back while the Hub was off: never more than earned.
        assert_eq!(left(record(5, Some(Duration::from_secs(7200)))), Some(30));
        // Over, or never earned.
        assert_eq!(left(record(5, None)), None);
        let past = PinRecord {
            locked_until: now.checked_sub(Duration::from_secs(1)).ok(),
            ..record(9, None)
        };
        assert_eq!(left(past), None);
        assert_eq!(left(record(4, Some(Duration::from_secs(30)))), None);
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("vesta-hub-pin-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_pin_file_round_trips_privately() {
        let dir = TempDir::new("file");
        let store = JsonPinFile::new(dir.0.join("settings-pin.json"));
        assert!(store.load().unwrap().is_none(), "no file: nothing stored");

        let record = PinRecord {
            failures: 6,
            locked_until: Some(Timestamp::now()),
            ..with_pin("482915")
        };
        store.save(&record).unwrap();
        assert_eq!(store.load().unwrap().as_ref(), Some(&record));
        let text = fs::read_to_string(store.path()).unwrap();
        assert!(text.ends_with("}\n") && !text.contains("482915"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            // Also when an older, readable file is replaced.
            fs::set_permissions(store.path(), fs::Permissions::from_mode(0o644)).unwrap();
            store.save(&record).unwrap();
            let mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let names: Vec<_> = fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["settings-pin.json"], "no temporary files left");

        // A file this Hub cannot use is an error, not "no PIN".
        fs::write(store.path(), r#"{ "pin": "482915" }"#).unwrap();
        let error = format!("{:#}", store.load().unwrap_err());
        assert!(!error.contains("482915"), "{error}");
        let newer = text.replace(r#""schema_version": 2"#, r#""schema_version": 3"#);
        fs::write(store.path(), newer).unwrap();
        assert!(format!("{:#}", store.load().unwrap_err()).contains("newer version"));
    }

    #[tokio::test(start_paused = true)]
    async fn checking_locks_after_five_wrong_pins_and_a_right_one_starts_over() {
        let pins = Pins::default();
        assert_eq!(pins.state(false), PinState::NotSet);
        assert!(matches!(
            pins.check("482915", false).await,
            Err(PinError::NotSet)
        ));
        assert!(matches!(
            pins.set(None, "12", false).await,
            Err(PinError::Invalid)
        ));
        assert_eq!(
            pins.set(None, "482915", false).await.unwrap(),
            PinChange::Chosen
        );
        assert_eq!(pins.state(false), PinState::Set);

        // Four wrong, then right: the count starts over.
        for _ in 0..FREE_ATTEMPTS - 1 {
            assert!(matches!(
                pins.check("000000", false).await,
                Err(PinError::Wrong)
            ));
        }
        pins.check("482915", false).await.unwrap();
        for _ in 0..FREE_ATTEMPTS - 1 {
            assert!(matches!(
                pins.check("000000", false).await,
                Err(PinError::Wrong)
            ));
        }
        // What cannot be a PIN is refused and not counted.
        for invalid in ["not a pin", " 482915", "482915 ", "12"] {
            assert!(matches!(
                pins.check(invalid, false).await,
                Err(PinError::Invalid)
            ));
        }
        assert!(pins.retry_at().is_none());

        // The fifth wrong one in a row locks for 30 s: even the right PIN waits.
        assert!(matches!(
            pins.check("000000", false).await,
            Err(PinError::Wrong)
        ));
        assert!(pins.retry_at().is_some());
        match pins.check("482915", false).await {
            Err(PinError::Locked { retry_after }) => assert_eq!(retry_after, FIRST_LOCKOUT),
            other => panic!("unexpected {other:?}"),
        }
        tokio::time::advance(FIRST_LOCKOUT - Duration::from_millis(1)).await;
        assert!(matches!(
            pins.set(Some("482915"), "1111", false).await,
            Err(PinError::Locked { .. })
        ));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(pins.retry_at().is_none());

        // Still wrong: one guess, then twice as long.
        assert!(matches!(
            pins.check("000000", false).await,
            Err(PinError::Wrong)
        ));
        tokio::time::advance(FIRST_LOCKOUT).await;
        assert!(matches!(
            pins.check("482915", false).await,
            Err(PinError::Locked { .. })
        ));
        tokio::time::advance(FIRST_LOCKOUT).await;
        pins.check("482915", false).await.unwrap();
        assert!(matches!(
            pins.check("000000", false).await,
            Err(PinError::Wrong)
        ));
        assert!(pins.retry_at().is_none(), "a right PIN started over");
    }

    #[tokio::test]
    async fn changing_the_pin_needs_the_current_one_and_is_announced() {
        let pins = Pins::default();
        let mut alerts = pins.subscribe();
        pins.set(Some("ignored"), "482915", false).await.unwrap();
        assert_eq!(alerts.try_recv().unwrap().kind, PairingAlertKind::PinChosen);
        assert!(matches!(
            pins.set(None, "1111", true).await,
            Err(PinError::Wrong)
        ));
        assert!(matches!(
            pins.set(Some("0000"), "1111", true).await,
            Err(PinError::Wrong)
        ));
        assert!(alerts.try_recv().is_err(), "refusals change nothing");
        pins.check("482915", true).await.unwrap();
        assert_eq!(
            pins.set(Some("482915"), "1111", true).await.unwrap(),
            PinChange::Changed
        );
        assert_eq!(
            alerts.try_recv().unwrap().kind,
            PairingAlertKind::PinChanged
        );
        assert!(matches!(
            pins.check("482915", true).await,
            Err(PinError::Wrong)
        ));
        pins.check("1111", true).await.unwrap();
    }

    #[tokio::test]
    async fn without_a_record_a_home_with_its_people_fails_closed() {
        // Nothing stored (a PIN file that does not exist).
        let pins = Pins::default();
        assert_eq!(pins.state(false), PinState::NotSet, "a new home");
        assert_eq!(pins.state(true), PinState::Unknown, "a home with phones");
        assert!(matches!(
            pins.check("482915", true).await,
            Err(PinError::Unknown)
        ));
        assert!(matches!(
            pins.set(None, "482915", true).await,
            Err(PinError::Unknown)
        ));
        assert_eq!(pins.state(true), PinState::Unknown, "nothing was chosen");

        // Cleared on purpose: the panel may choose one.
        pins.set_store(Arc::new(MemoryPinStore::cleared()));
        assert_eq!(pins.state(true), PinState::NotSet);
        pins.set(None, "482915", true).await.unwrap();
        pins.check("482915", true).await.unwrap();

        // A store that cannot be read: unknown, whoever has phones.
        struct Broken;

        impl PinStore for Broken {
            fn load(&self) -> anyhow::Result<Option<PinRecord>> {
                anyhow::bail!("damaged")
            }

            fn save(&self, _record: &PinRecord) -> anyhow::Result<()> {
                panic!("an unusable record is never overwritten")
            }
        }

        pins.set_store(Arc::new(Broken));
        for household in [false, true] {
            assert_eq!(pins.state(household), PinState::Unknown);
            assert!(matches!(
                pins.check("482915", household).await,
                Err(PinError::Unknown)
            ));
            assert!(matches!(
                pins.set(None, "1111", household).await,
                Err(PinError::Unknown)
            ));
        }
    }

    /// Counts saves, and can be told to fail.
    #[derive(Default)]
    struct Recording {
        saved: Mutex<Vec<PinRecord>>,
        fail: std::sync::atomic::AtomicBool,
    }

    impl PinStore for Arc<Recording> {
        fn load(&self) -> anyhow::Result<Option<PinRecord>> {
            Ok(self.saved.lock().unwrap().last().cloned())
        }

        fn save(&self, record: &PinRecord) -> anyhow::Result<()> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("disk full");
            }
            self.saved.lock().unwrap().push(record.clone());
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_guess_is_saved_as_wrong_before_it_is_looked_at() {
        let store = Arc::new(Recording::default());
        let pins = Pins::default();
        pins.set_store(Arc::new(Arc::clone(&store)));
        pins.set(None, "482915", false).await.unwrap();
        assert_eq!(store.saved.lock().unwrap().len(), 1);

        // Wrong: one save, made before the answer, counting it.
        assert!(matches!(
            pins.check("000000", false).await,
            Err(PinError::Wrong)
        ));
        assert_eq!(store.saved.lock().unwrap().last().unwrap().failures(), 1);
        // Right: counted first, then started over.
        pins.check("482915", false).await.unwrap();
        let counts: Vec<u32> = store
            .saved
            .lock()
            .unwrap()
            .iter()
            .map(PinRecord::failures)
            .collect();
        assert_eq!(counts, [0, 1, 2, 0]);

        // A guess that cannot be counted is not checked: not even a right one.
        store.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(matches!(
            pins.check("482915", false).await,
            Err(PinError::Failed(_))
        ));
        assert!(matches!(
            pins.set(None, "1111", false).await,
            Err(PinError::Wrong)
        ));
        assert!(matches!(
            pins.set(Some("482915"), "1111", false).await,
            Err(PinError::Failed(_))
        ));
        store.fail.store(false, std::sync::atomic::Ordering::SeqCst);
        pins.check("482915", false).await.unwrap();
    }

    #[tokio::test]
    async fn a_failed_save_changes_nothing() {
        struct Failing;

        impl PinStore for Failing {
            fn load(&self) -> anyhow::Result<Option<PinRecord>> {
                Ok(None)
            }

            fn save(&self, _record: &PinRecord) -> anyhow::Result<()> {
                anyhow::bail!("disk full")
            }
        }

        let pins = Pins::default();
        pins.set_store(Arc::new(Failing));
        assert!(matches!(
            pins.set(None, "482915", false).await,
            Err(PinError::Failed(_))
        ));
        assert_eq!(pins.state(false), PinState::NotSet);

        // A store that already holds a PIN brings it along.
        let store = MemoryPinStore::default();
        store.save(&with_pin("482915")).unwrap();
        pins.set_store(Arc::new(store));
        assert_eq!(pins.state(false), PinState::Set);
        pins.check("482915", false).await.unwrap();
    }

    /// Saves only when told to, so a test can drop the request mid-save.
    struct Gated {
        inner: MemoryPinStore,
        go: Mutex<mpsc::Receiver<()>>,
        started: Mutex<mpsc::Sender<()>>,
    }

    impl PinStore for Gated {
        fn load(&self) -> anyhow::Result<Option<PinRecord>> {
            self.inner.load()
        }

        fn save(&self, record: &PinRecord) -> anyhow::Result<()> {
            let _ = self.started.lock().unwrap().send(());
            self.go.lock().unwrap().recv()?;
            self.inner.save(record)
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_change_dropped_half_way_still_finishes_in_one_piece() {
        let (go, gate) = mpsc::channel();
        let (started_tx, started) = mpsc::channel();
        let store = Arc::new(Gated {
            inner: MemoryPinStore::cleared(),
            go: Mutex::new(gate),
            started: Mutex::new(started_tx),
        });
        let pins = Arc::new(Pins::default());
        pins.set_store(Arc::clone(&store) as Arc<dyn PinStore>);
        let mut alerts = pins.subscribe();

        // The request goes away while the new PIN is being saved.
        let request = {
            let pins = Arc::clone(&pins);
            tokio::spawn(async move { pins.set(None, "482915", true).await })
        };
        tokio::task::spawn_blocking(move || started.recv().unwrap())
            .await
            .unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        // Let that save through, and the two of the check below.
        for _ in 0..3 {
            go.send(()).unwrap();
        }

        // The change finished: the store, memory and the admins agree.
        let checked =
            tokio::time::timeout(Duration::from_secs(5), pins.check("482915", true)).await;
        assert!(
            matches!(checked, Ok(Ok(()))),
            "the new PIN works: {checked:?}"
        );
        assert!(store.inner.load().unwrap().unwrap().has_pin());
        assert_eq!(
            alerts.recv().await.unwrap().kind,
            PairingAlertKind::PinChosen
        );
    }
}
