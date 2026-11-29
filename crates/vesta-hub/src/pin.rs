//! The settings PIN: what separates "can add a guest" from "can add
//! someone who lives here" for a person standing at the wall panel
//! (`docs/architecture/pairing.md`, threat model, "Someone who can touch
//! the panel").
//!
//! - **4 to 8 digits**, chosen on the panel.
//! - **Stored only as an Argon2id hash** (RFC 9106, RustCrypto's `argon2`)
//!   with a random 128-bit salt, behind a [`PinStore`]: [`JsonPinFile`]
//!   (`0600`, written atomically, with a `schema_version`) or
//!   [`MemoryPinStore`] (`--dev`, tests).
//! - **Checked off the async executor** (`spawn_blocking`), compared in
//!   constant time, **one check at a time**: parallel requests cannot get
//!   more guesses than sequential ones, and at most one hash is in memory.
//! - **Rate limited in memory**: [`FREE_ATTEMPTS`] wrong PINs in a row are
//!   free, then every wrong PIN locks checking for 30 s, 1 min, 2 min, …
//!   up to an hour. While locked nothing is checked at all. A right PIN
//!   starts over.
//! - A PIN is never logged, echoed in an error or kept after the request.
//!
//! Honest limits: a PIN this short cannot survive an offline search of its
//! hash (at most 10⁸ candidates), whatever the hash costs. The slow hash
//! buys time, the `0600` file and the rate limit are the real protection.
//! The lockout lives in memory, so restarting the Hub clears it.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::time::Instant;
use vesta_core::Timestamp;

use crate::dashboard::write_private;

/// Shortest and longest settings PIN, in digits.
pub const MIN_PIN_DIGITS: usize = 4;
pub const MAX_PIN_DIGITS: usize = 8;

/// Wrong PINs in a row before checking locks.
pub(crate) const FREE_ATTEMPTS: u32 = 5;
/// The first lockout; each further wrong PIN doubles it.
pub(crate) const FIRST_LOCKOUT: Duration = Duration::from_secs(30);
/// The longest lockout. At one guess an hour, trying every 4-digit PIN
/// takes over a year.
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

/// `true` for 4 to 8 ASCII digits.
pub(crate) fn is_valid_pin(pin: &str) -> bool {
    (MIN_PIN_DIGITS..=MAX_PIN_DIGITS).contains(&pin.len())
        && pin.bytes().all(|b| b.is_ascii_digit())
}

/// A hashed settings PIN as it is stored: the Argon2id tag, its salt and
/// the parameters it was made with, so they can be raised later without
/// asking anyone for their PIN again. Never the PIN. `Debug` prints
/// nothing of it: with so few possible PINs, the hash is a secret too.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinRecord {
    schema_version: u32,
    algorithm: String,
    memory_kib: u32,
    passes: u32,
    lanes: u32,
    /// Base64, no padding.
    salt: String,
    /// Base64, no padding.
    hash: String,
}

impl fmt::Debug for PinRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PinRecord(<redacted>)")
    }
}

impl PinRecord {
    pub const SCHEMA_VERSION: u32 = 1;

    /// Hashes `pin` with a fresh salt. CPU-heavy: call on a blocking thread.
    fn of(pin: &str) -> anyhow::Result<Self> {
        let mut salt = [0; SALT_BYTES];
        getrandom::fill(&mut salt)
            .map_err(|error| anyhow::anyhow!("the system random generator failed: {error}"))?;
        let mut record = Self {
            schema_version: Self::SCHEMA_VERSION,
            algorithm: ALGORITHM.to_owned(),
            memory_kib: MEMORY_KIB,
            passes: PASSES,
            lanes: LANES,
            salt: STANDARD_NO_PAD.encode(salt),
            hash: String::new(),
        };
        record.hash = STANDARD_NO_PAD.encode(record.tag(pin, &salt)?);
        Ok(record)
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
    /// the record.
    fn decoded(&self) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
        ensure!(
            self.schema_version <= Self::SCHEMA_VERSION,
            "the settings PIN was saved by a newer version of VESTA (schema {})",
            self.schema_version
        );
        ensure!(self.schema_version >= 1, "unknown settings PIN schema 0");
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

/// Where the hashed settings PIN is kept.
pub trait PinStore: Send + Sync + 'static {
    /// The stored PIN; `None` when none has been chosen yet.
    fn load(&self) -> anyhow::Result<Option<PinRecord>>;

    /// Stores `record` so it survives a restart. Called on a blocking
    /// thread, one save at a time. On error nothing may have changed.
    fn save(&self, record: &PinRecord) -> anyhow::Result<()>;
}

/// Keeps the PIN in memory only: a restart forgets it (`vesta-hubd --dev`,
/// tests).
#[derive(Debug, Default)]
pub struct MemoryPinStore(Mutex<Option<PinRecord>>);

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

/// The hashed PIN as a small JSON file (`schema_version` 1), readable by
/// this user only (`0600` on unix) and replaced atomically; its folder is
/// created when missing. Deleting the
/// file is how a forgotten PIN is reset by someone with access to the
/// Hub's storage.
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
        // serde's message could quote the file's contents: keep it out.
        let Ok(record) = serde_json::from_slice::<PinRecord>(&json) else {
            bail!("{} is not a settings PIN file", self.path.display());
        };
        record
            .decoded()
            .with_context(|| format!("cannot use {}", self.path.display()))?;
        Ok(Some(record))
    }

    fn save(&self, record: &PinRecord) -> anyhow::Result<()> {
        let mut json =
            serde_json::to_vec_pretty(record).context("could not encode the PIN hash")?;
        json.push(b'\n');
        // The PIN may be the first thing saved in a new data folder.
        if let Some(dir) = self.path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir)
                .with_context(|| format!("could not create {}", dir.display()))?;
        }
        write_private(&self.path, &json)
            .with_context(|| format!("could not write {}", self.path.display()))
    }
}

/// Wrong PINs in a row and the lockout they earned.
#[derive(Debug, Default)]
struct Limiter {
    failures: u32,
    locked_until: Option<Instant>,
}

impl Limiter {
    fn locked_for(&self, now: Instant) -> Option<Duration> {
        self.locked_until?
            .checked_duration_since(now)
            .filter(|left| !left.is_zero())
    }

    fn failed(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        if let Some(lockout) = lockout_after(self.failures) {
            self.locked_until = Some(now + lockout);
        }
    }
}

/// How long checking locks after `failures` wrong PINs in a row.
fn lockout_after(failures: u32) -> Option<Duration> {
    let doublings = failures.checked_sub(FREE_ATTEMPTS)?;
    let factor = 1_u32.checked_shl(doublings).unwrap_or(u32::MAX);
    Some(FIRST_LOCKOUT.saturating_mul(factor).min(MAX_LOCKOUT))
}

/// Why a PIN was not accepted or not changed.
#[derive(Debug)]
pub(crate) enum PinError {
    /// No PIN has been chosen yet.
    NotSet,
    Wrong,
    /// Too many wrong PINs: nothing was checked.
    Locked {
        retry_after: Duration,
    },
    /// The new PIN is not 4 to 8 digits.
    Invalid,
    /// Hashing or the store failed; nothing changed. Details are for the
    /// Hub's log and never contain a PIN.
    Failed(anyhow::Error),
}

/// The settings PIN of a running Hub: the one place that checks and
/// changes it.
pub(crate) struct Pins {
    store: RwLock<Arc<dyn PinStore>>,
    /// The stored record, cached. Never held across an `.await`.
    record: RwLock<Option<Arc<PinRecord>>>,
    limiter: Mutex<Limiter>,
    /// Held while a PIN is checked or changed: one at a time.
    checking: tokio::sync::Mutex<()>,
}

impl Default for Pins {
    fn default() -> Self {
        Self {
            store: RwLock::new(Arc::new(MemoryPinStore::default())),
            record: RwLock::new(None),
            limiter: Mutex::new(Limiter::default()),
            checking: tokio::sync::Mutex::new(()),
        }
    }
}

impl Pins {
    /// Uses `store` from now on, starting with the PIN it holds.
    pub(crate) fn set_store(&self, store: Arc<dyn PinStore>) -> anyhow::Result<()> {
        let record = store.load()?.map(Arc::new);
        *self.record.write().unwrap_or_else(PoisonError::into_inner) = record;
        *self.store.write().unwrap_or_else(PoisonError::into_inner) = store;
        Ok(())
    }

    fn record(&self) -> Option<Arc<PinRecord>> {
        self.record
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn limiter(&self) -> std::sync::MutexGuard<'_, Limiter> {
        self.limiter.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A PIN has been chosen.
    pub(crate) fn is_set(&self) -> bool {
        self.record().is_some()
    }

    /// When the next PIN will be looked at, if checking is locked.
    pub(crate) fn retry_at(&self) -> Option<Timestamp> {
        let left = self.limiter().locked_for(Instant::now())?;
        Some(Timestamp::now().checked_add(left).unwrap_or(Timestamp::MAX))
    }

    /// Accepts `pin` if it is the settings PIN.
    pub(crate) async fn check(&self, pin: &str) -> Result<(), PinError> {
        let _one_at_a_time = self.checking.lock().await;
        let record = self.record().ok_or(PinError::NotSet)?;
        self.check_against(record, pin).await
    }

    /// Chooses the first PIN, or replaces it when `current` is right.
    pub(crate) async fn set(&self, current: Option<&str>, new: &str) -> Result<(), PinError> {
        if !is_valid_pin(new) {
            return Err(PinError::Invalid);
        }
        let _one_at_a_time = self.checking.lock().await;
        if let Some(record) = self.record() {
            // Not sending the current PIN is not a guess: nothing to count.
            let current = current.ok_or(PinError::Wrong)?;
            self.check_against(record, current).await?;
        }

        let store = Arc::clone(&*self.store.read().unwrap_or_else(PoisonError::into_inner));
        let new = new.to_owned();
        let record = tokio::task::spawn_blocking(move || {
            let record = PinRecord::of(&new)?;
            store.save(&record)?;
            anyhow::Ok(record)
        })
        .await
        .context("PIN task failed")
        .and_then(|saved| saved)
        .map_err(PinError::Failed)?;
        *self.record.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(record));
        Ok(())
    }

    /// Call with `checking` held.
    async fn check_against(&self, record: Arc<PinRecord>, pin: &str) -> Result<(), PinError> {
        if let Some(retry_after) = self.limiter().locked_for(Instant::now()) {
            return Err(PinError::Locked { retry_after });
        }
        // Something that cannot be a PIN is a wrong guess like any other,
        // without spending a hash on it.
        let right = if is_valid_pin(pin) {
            let pin = pin.to_owned();
            tokio::task::spawn_blocking(move || record.matches(&pin))
                .await
                .context("PIN task failed")
                .and_then(|matched| matched)
                .map_err(PinError::Failed)?
        } else {
            false
        };
        let mut limiter = self.limiter();
        if right {
            *limiter = Limiter::default();
            Ok(())
        } else {
            limiter.failed(Instant::now());
            Err(PinError::Wrong)
        }
    }
}

#[cfg(test)]
mod tests {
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
            "１２３４",
            "-123",
            "12.4",
        ] {
            assert!(!is_valid_pin(bad), "{bad}");
        }
    }

    #[test]
    fn a_record_matches_only_its_pin_and_never_holds_it() {
        let record = PinRecord::of("482915").unwrap();
        assert!(record.matches("482915").unwrap());
        assert!(!record.matches("482916").unwrap());
        assert!(!record.matches("4829").unwrap());

        let json = serde_json::to_string(&record).unwrap();
        assert!(!json.contains("482915"));
        assert!(json.contains(r#""schema_version":1"#), "{json}");
        assert!(json.contains(r#""algorithm":"argon2id""#), "{json}");
        assert!(json.contains(r#""memory_kib":19456"#), "{json}");
        assert!(
            json.contains(r#""passes":2"#) && json.contains(r#""lanes":1"#),
            "{json}"
        );
        assert_eq!(format!("{record:?}"), "PinRecord(<redacted>)");

        // A fresh salt every time: the same PIN never hashes the same.
        let again = PinRecord::of("482915").unwrap();
        assert_ne!(record.salt, again.salt);
        assert_ne!(record.hash, again.hash);
        assert!(again.matches("482915").unwrap());
    }

    #[test]
    fn damaged_or_costly_records_are_refused() {
        let good = PinRecord::of("482915").unwrap();
        let with = |edit: &dyn Fn(&mut PinRecord)| {
            let mut record = good.clone();
            edit(&mut record);
            record
        };
        for (case, record) in [
            ("newer schema", with(&|r| r.schema_version = 2)),
            ("other algorithm", with(&|r| r.algorithm = "md5".to_owned())),
            ("huge memory", with(&|r| r.memory_kib = 4 * 1024 * 1024)),
            ("many passes", with(&|r| r.passes = 1000)),
            ("no memory", with(&|r| r.memory_kib = 0)),
            ("bad salt", with(&|r| r.salt = "!".to_owned())),
            ("short hash", with(&|r| r.hash = "AAAA".to_owned())),
        ] {
            assert!(record.matches("482915").is_err(), "{case}");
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

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("vesta-hub-pin-{}-{name}", std::process::id()));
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
        assert!(store.load().unwrap().is_none(), "no file: no PIN yet");

        let record = PinRecord::of("482915").unwrap();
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

        // A file this Hub cannot use stops it instead of unlocking it.
        fs::write(store.path(), r#"{ "pin": "482915" }"#).unwrap();
        let error = format!("{:#}", store.load().unwrap_err());
        assert!(!error.contains("482915"), "{error}");
        let newer = text.replace(r#""schema_version": 1"#, r#""schema_version": 2"#);
        fs::write(store.path(), newer).unwrap();
        assert!(format!("{:#}", store.load().unwrap_err()).contains("newer version"));
    }

    #[tokio::test(start_paused = true)]
    async fn checking_locks_after_five_wrong_pins_and_a_right_one_starts_over() {
        let pins = Pins::default();
        assert!(!pins.is_set());
        assert!(matches!(pins.check("482915").await, Err(PinError::NotSet)));
        assert!(matches!(pins.set(None, "12").await, Err(PinError::Invalid)));
        pins.set(None, "482915").await.unwrap();
        assert!(pins.is_set());

        // Four wrong, then right: the count starts over.
        for _ in 0..FREE_ATTEMPTS - 1 {
            assert!(matches!(pins.check("000000").await, Err(PinError::Wrong)));
        }
        pins.check("482915").await.unwrap();
        for _ in 0..FREE_ATTEMPTS - 1 {
            assert!(matches!(pins.check("000000").await, Err(PinError::Wrong)));
        }
        assert!(pins.retry_at().is_none());

        // The fifth in a row locks for 30 s: even the right PIN waits.
        assert!(matches!(
            pins.check("not a pin").await,
            Err(PinError::Wrong)
        ));
        assert!(pins.retry_at().is_some());
        match pins.check("482915").await {
            Err(PinError::Locked { retry_after }) => assert_eq!(retry_after, FIRST_LOCKOUT),
            other => panic!("unexpected {other:?}"),
        }
        tokio::time::advance(FIRST_LOCKOUT - Duration::from_millis(1)).await;
        assert!(matches!(
            pins.set(Some("482915"), "1111").await,
            Err(PinError::Locked { .. })
        ));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(pins.retry_at().is_none());

        // Still wrong: one guess, then twice as long.
        assert!(matches!(pins.check("000000").await, Err(PinError::Wrong)));
        tokio::time::advance(FIRST_LOCKOUT).await;
        assert!(matches!(
            pins.check("482915").await,
            Err(PinError::Locked { .. })
        ));
        tokio::time::advance(FIRST_LOCKOUT).await;
        pins.check("482915").await.unwrap();
        assert!(matches!(pins.check("000000").await, Err(PinError::Wrong)));
        assert!(pins.retry_at().is_none(), "a right PIN started over");
    }

    #[tokio::test]
    async fn changing_the_pin_needs_the_current_one() {
        let pins = Pins::default();
        pins.set(Some("ignored"), "482915").await.unwrap();
        assert!(matches!(pins.set(None, "1111").await, Err(PinError::Wrong)));
        assert!(matches!(
            pins.set(Some("0000"), "1111").await,
            Err(PinError::Wrong)
        ));
        pins.check("482915").await.unwrap();
        pins.set(Some("482915"), "1111").await.unwrap();
        assert!(matches!(pins.check("482915").await, Err(PinError::Wrong)));
        pins.check("1111").await.unwrap();
    }

    struct Failing;

    impl PinStore for Failing {
        fn load(&self) -> anyhow::Result<Option<PinRecord>> {
            Ok(None)
        }

        fn save(&self, _record: &PinRecord) -> anyhow::Result<()> {
            anyhow::bail!("disk full")
        }
    }

    #[tokio::test]
    async fn a_failed_save_changes_nothing() {
        let pins = Pins::default();
        pins.set_store(Arc::new(Failing)).unwrap();
        assert!(matches!(
            pins.set(None, "482915").await,
            Err(PinError::Failed(_))
        ));
        assert!(!pins.is_set());

        // A store that already holds a PIN brings it along.
        let store = MemoryPinStore::default();
        store.save(&PinRecord::of("482915").unwrap()).unwrap();
        pins.set_store(Arc::new(store)).unwrap();
        assert!(pins.is_set());
        pins.check("482915").await.unwrap();
    }
}
