//! What the home keeps on disk (`pairing.md`, "Data at rest"):
//!
//! - `clients.json`: the phones of this home. Public keys only, plus name,
//!   role and created/expires/last-seen times, and for a phone that joined
//!   by invitation, who invited it. No pairing secret is ever written.
//! - `invitations.json`: the open invitations (`host/invites.rs`).
//! - `identity.key`: the home's secret key (32 raw bytes), made on first
//!   start; or, where the app has an OS keystore to seal it with (the
//!   Android wall tablet), `identity.sealed`: the same key sealed by a key
//!   the keystore holds ([`load_or_create_sealed_identity`]), and no
//!   `identity.key` at all once it was moved.
//! - `link.json`: the port the link listened on, so the next start listens
//!   on the same one and phones find the home where they left it.
//! - `lookup.key`: the secret the home's name on the home network is
//!   derived from (32 raw bytes), made on first start and given to each
//!   phone when it is added, so phones find the home when its address
//!   changes (`lookup`).
//!
//! All are written to a temporary file and renamed, with mode 0600 on
//! unix. On Android the data dir is app-private storage, left out of every
//! backup and device transfer by the app's manifest (`pairing.md`, "Data at
//! rest").

use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use iroh::{EndpointId, SecretKey};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use vesta_core::pairing::{MAX_PHONE_NAME_CHARS, PairingGrant, Phone, PhoneRole};

use crate::RandomError;
use crate::lookup::{LookupSecret, SECRET_LEN};
use crate::seal::{KeySealer, KeyStoreError};

pub const CLIENTS_FILE: &str = "clients.json";
pub const IDENTITY_FILE: &str = "identity.key";
/// The home's key sealed by the OS keystore ([`load_or_create_sealed_identity`]).
pub const IDENTITY_SEALED_FILE: &str = "identity.sealed";
/// The public half of the sealed key (32 bytes, not secret: it is the
/// home's address). It tells whether a plain `identity.key` is the home's
/// own when the sealed one cannot be opened.
pub const IDENTITY_PUBLIC_FILE: &str = "identity.pub";
/// Where the link listened last time.
pub const LINK_FILE: &str = "link.json";
/// Version of `link.json`.
pub const LINK_SCHEMA_VERSION: u32 = 1;
/// The secret the home's name on the home network is derived from.
pub const LOOKUP_FILE: &str = "lookup.key";
/// The home's open invitations.
pub const INVITATIONS_FILE: &str = "invitations.json";
/// Held (an OS file lock) by the one hub that uses the data directory.
pub const LOCK_FILE: &str = "clients.lock";
/// Version of `clients.json`.
pub const CLIENTS_SCHEMA_VERSION: u32 = 1;
/// Small backwards corrections of the clock (a time sync) are not treated
/// as "the clock cannot be trusted".
const CLOCK_SLACK_SECS: i64 = 5;
/// How often the latest time seen and last-seen times reach the disk when
/// nothing else is saved.
const FLUSH_EVERY_SECS: i64 = 60;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("could not read or write {file}")]
    Io {
        file: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("{file} is damaged")]
    Damaged { file: &'static str },
    #[error("{CLIENTS_FILE} was written by a newer version (schema {found})")]
    NewerSchema { found: u32 },
    #[error("{file} was written by a newer version (schema {found})")]
    NewerFile { file: &'static str, found: u32 },
    #[error(transparent)]
    Random(#[from] RandomError),
    /// Two hubs on one directory would overwrite each other's list of
    /// phones (and undo each other's removals).
    #[error("another hub is already using this data directory")]
    InUse,
    /// The home's sealed key is there but will never open: the keystore's
    /// key that sealed it is gone (the app's data restored without it, the
    /// keystore reset) or the file was changed. Nothing is replaced: a new
    /// key would be a new home, and every phone would have to be added
    /// again; only the household decides that.
    #[error("{IDENTITY_SEALED_FILE} cannot be opened: the key that sealed it is gone")]
    SealedKeyGone,
    /// No key at all, sealed or not, in a folder that lists phones: the
    /// home's key was lost. Nothing is made in its place, for the same
    /// reason.
    #[error("the home's key is missing from a folder that lists phones")]
    IdentityMissing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClientsFile {
    schema_version: u32,
    /// Opaque name of this home for its phones. Not a key.
    home_id: String,
    /// The latest time this home has seen. Time never counts as earlier
    /// than this, so setting the clock back does not bring a guest back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest_time: Option<Timestamp>,
    phones: Vec<StoredPhone>,
}

/// The time, for decisions about guests.
#[derive(Debug, Clone, Copy)]
struct Now {
    /// The clock, but never earlier than a time this home already saw.
    at: Timestamp,
    /// False while the clock reads clearly earlier than that: then nobody
    /// knows what time it is, and guests count as expired (`pairing.md`,
    /// "Roles").
    trusted: bool,
}

/// One phone as stored. `key` is its public key (iroh `EndpointId`); it
/// stays in this file and never reaches the API, which names a phone by
/// `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredPhone {
    id: String,
    key: EndpointId,
    name: String,
    role: PhoneRole,
    added_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_seen_at: Option<Timestamp>,
    /// It has used the home from away at least once (its admins were told
    /// then). Optional: a file without it reads as never.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    used_away: bool,
    /// Joined by invitation, from away: who invited it. Optional, so a hub
    /// of an older version reads the file (and writes it back without).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    invited_by: Option<Inviter>,
    /// Joined by invitation: who typed the number that let it in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    let_in_by: Option<Inviter>,
}

/// Who made an invitation, and so who invited a phone that joined by it
/// (the Hub's API type, stored as it travels).
pub use vesta_core::Inviter;

impl StoredPhone {
    /// Its time is over for good: it can be deleted.
    fn gone(&self, now: Now) -> bool {
        self.expires_at.is_some_and(|until| until <= now.at)
    }

    /// Not to be listed or accepted now: gone, or a guest while the time
    /// cannot be trusted.
    fn expired(&self, now: Now) -> bool {
        self.expires_at.is_some() && (!now.trusted || self.gone(now))
    }

    fn phone(&self, connected: bool) -> Phone {
        Phone {
            id: self.id.clone(),
            name: self.name.clone(),
            role: self.role,
            added_at: self.added_at,
            expires_at: self.expires_at,
            last_seen_at: self.last_seen_at,
            connected,
            invited_by: self.invited_by.clone(),
            let_in_by: self.let_in_by.clone(),
        }
    }
}

/// The phones of this home, in memory and in `clients.json`.
#[derive(Debug)]
pub struct PhoneStore {
    path: PathBuf,
    file: ClientsFile,
    /// The latest time seen, in memory (see [`ClientsFile::latest_time`]).
    floor: Option<Timestamp>,
    /// The floor as last written.
    saved_floor: Option<Timestamp>,
    /// Memory holds a removal the file does not: save again soon.
    retry: bool,
    /// The lock on the data directory, for as long as this store lives.
    lock: Option<std::fs::File>,
}

impl PhoneStore {
    /// Loads `clients.json` from `dir`, or starts an empty list (the file
    /// appears with the first phone).
    pub fn open(dir: &Path) -> Result<Self, StoreError> {
        let lock = lock_dir(dir)?;
        let path = dir.join(CLIENTS_FILE);
        let file = match std::fs::read(&path) {
            Ok(bytes) => {
                #[derive(Deserialize)]
                struct Version {
                    schema_version: u32,
                }
                let version: Version =
                    serde_json::from_slice(&bytes).map_err(|_| damaged(CLIENTS_FILE))?;
                if version.schema_version > CLIENTS_SCHEMA_VERSION {
                    return Err(StoreError::NewerSchema {
                        found: version.schema_version,
                    });
                }
                serde_json::from_slice(&bytes).map_err(|_| damaged(CLIENTS_FILE))?
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => ClientsFile {
                schema_version: CLIENTS_SCHEMA_VERSION,
                home_id: opaque_id()?,
                latest_time: None,
                phones: Vec::new(),
            },
            Err(source) => return Err(io(CLIENTS_FILE, source)),
        };
        sweep_temp_files(dir);
        // Time never counts as earlier than anything already written.
        let floor = file
            .phones
            .iter()
            .flat_map(|p| [Some(p.added_at), p.last_seen_at])
            .chain([file.latest_time])
            .flatten()
            .max();
        Ok(Self {
            path,
            file,
            floor,
            saved_floor: floor,
            retry: false,
            lock,
        })
    }

    /// Gives the data directory back (the hub is shutting down).
    pub fn release(&mut self) {
        self.lock = None;
    }

    /// Reads the clock: the result never goes back, and says whether the
    /// clock can be trusted for guests.
    fn observe(&mut self, clock: Timestamp) -> Now {
        let at = match self.floor {
            Some(floor) if floor > clock => floor,
            _ => {
                self.floor = Some(clock);
                clock
            }
        };
        let trusted = clock
            .checked_add(SignedDuration::from_secs(CLOCK_SLACK_SECS))
            .is_ok_and(|with_slack| with_slack >= at);
        Now { at, trusted }
    }

    pub fn home_id(&self) -> &str {
        &self.file.home_id
    }

    /// The latest time this home has seen, as far as this list knows.
    pub fn latest_time(&self) -> Option<Timestamp> {
        self.floor
    }

    /// The id of the phone with this key, if it joined by invitation.
    pub fn invited_phone(&self, key: &EndpointId) -> Option<String> {
        self.file
            .phones
            .iter()
            .find(|p| p.key == *key && p.invited_by.is_some())
            .map(|p| p.id.clone())
    }

    /// Every phone that may still use the home, oldest first. `connected`
    /// says which keys have a connection open right now.
    pub fn list(
        &mut self,
        clock: Timestamp,
        connected: impl Fn(&EndpointId) -> bool,
    ) -> Vec<Phone> {
        let now = self.observe(clock);
        let mut phones: Vec<&StoredPhone> = self
            .file
            .phones
            .iter()
            .filter(|p| !p.expired(now))
            .collect();
        phones.sort_by_key(|p| p.added_at);
        phones.iter().map(|p| p.phone(connected(&p.key))).collect()
    }

    /// Key, role and end time (guests) of every phone that may use the
    /// home now: for the gate in front of the handshake, which keeps a
    /// copy.
    pub fn current(&mut self, clock: Timestamp) -> Vec<(EndpointId, PhoneRole, Option<Timestamp>)> {
        let now = self.observe(clock);
        self.file
            .phones
            .iter()
            .filter(|p| !p.expired(now))
            .map(|p| (p.key, p.role, p.expires_at))
            .collect()
    }

    /// The phone with this key, unless it is unknown or its time is over.
    pub fn by_key(&mut self, key: &EndpointId, clock: Timestamp) -> Option<Phone> {
        let now = self.observe(clock);
        self.file
            .phones
            .iter()
            .find(|p| p.key == *key && !p.expired(now))
            .map(|p| p.phone(false))
    }

    /// The phone with this id, unless it is unknown or its time is over.
    pub fn by_id(&mut self, id: &str, clock: Timestamp) -> Option<Phone> {
        let now = self.observe(clock);
        self.stored(id, now).map(|p| p.phone(false))
    }

    /// The key behind an id: for closing that phone's connections.
    pub fn key_of(&self, id: &str) -> Option<EndpointId> {
        self.file.phones.iter().find(|p| p.id == id).map(|p| p.key)
    }

    /// Whether `key` is in the file at all, a guest whose time is over
    /// included: an invitation never makes or changes such a phone.
    pub fn has_key(&self, key: &EndpointId) -> bool {
        self.file.phones.iter().any(|p| p.key == *key)
    }

    /// Who invited the phone with this id, if it joined by invitation.
    pub fn invited_by(&self, id: &str) -> Option<Inviter> {
        self.file
            .phones
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.invited_by.clone())
    }

    /// The ids of the phones that `inviter` invited or let in and that are
    /// still listed: what "Remove them too?" offers when it is removed.
    pub fn invited(&mut self, inviter: &Inviter, clock: Timestamp) -> Vec<String> {
        let now = self.observe(clock);
        self.file
            .phones
            .iter()
            .filter(|p| {
                !p.expired(now)
                    && (p.invited_by.as_ref() == Some(inviter)
                        || p.let_in_by.as_ref() == Some(inviter))
            })
            .map(|p| p.id.clone())
            .collect()
    }

    /// Keys of guests that must not be connected now: their time is over,
    /// or the clock cannot be trusted.
    pub fn expired_keys(&mut self, clock: Timestamp) -> Vec<EndpointId> {
        let now = self.observe(clock);
        self.file
            .phones
            .iter()
            .filter(|p| p.expired(now))
            .map(|p| p.key)
            .collect()
    }

    /// Deletes guests whose time is over, from memory at once and from the
    /// file (retried by [`PhoneStore::flush`] if that fails). Returns their
    /// keys. Guests are never deleted just because the clock is untrusted.
    pub fn purge(&mut self, clock: Timestamp) -> Vec<EndpointId> {
        let now = self.observe(clock);
        let gone: Vec<EndpointId> = self
            .file
            .phones
            .iter()
            .filter(|p| p.gone(now))
            .map(|p| p.key)
            .collect();
        if !gone.is_empty() {
            self.file.phones.retain(|p| !p.gone(now));
            self.retry = true;
            if let Err(err) = self.save() {
                tracing::warn!("could not save the list of phones: {err}");
            }
        }
        gone
    }

    /// Writes what only memory holds: a removal whose save failed (at
    /// once), or last-seen times and the latest time seen (once a minute).
    pub fn flush(&mut self, clock: Timestamp) -> Result<(), StoreError> {
        let now = self.observe(clock);
        let due = match self.saved_floor {
            Some(saved) => now.at.duration_since(saved).as_secs() >= FLUSH_EVERY_SECS,
            None => true,
        };
        // An empty home has nothing worth a file yet.
        if self.retry || (due && !self.file.phones.is_empty()) {
            self.save()?;
        }
        Ok(())
    }

    /// Adds the phone that just presented a valid pairing secret. A key
    /// that pairs again keeps its id and gets the new grant.
    pub fn add(
        &mut self,
        key: EndpointId,
        suggested_name: &str,
        grant: PairingGrant,
        clock: Timestamp,
    ) -> Result<Phone, StoreError> {
        let now = self.observe(clock);
        let mut next = self.file.clone();
        next.phones.retain(|p| !p.gone(now) || p.key == key);
        let expires_at = match grant.role {
            PhoneRole::Guest => grant.guest_until,
            _ => None,
        };
        let phone = if let Some(existing) = next.phones.iter_mut().find(|p| p.key == key) {
            existing.role = grant.role;
            existing.expires_at = expires_at;
            existing.clone()
        } else {
            let stored = StoredPhone {
                id: opaque_id()?,
                key,
                name: clean_name(suggested_name).unwrap_or_else(|| "Phone".to_owned()),
                role: grant.role,
                added_at: now.at,
                expires_at,
                last_seen_at: None,
                invited_by: None,
                let_in_by: None,
                used_away: false,
            };
            next.phones.push(stored.clone());
            stored
        };
        self.commit(next)?;
        Ok(phone.phone(false))
    }

    /// Adds a phone an admin let in by invitation, with the invitation's
    /// grant, and who invited it. Unlike [`PhoneStore::add`] it never
    /// touches an entry that exists: a key already in the file (a guest
    /// whose time is over included) is [`AddInvitedError::Exists`], and
    /// nothing changes.
    pub fn add_invited(
        &mut self,
        key: EndpointId,
        name: &str,
        grant: PairingGrant,
        invited_by: Inviter,
        let_in_by: Option<Inviter>,
        clock: Timestamp,
    ) -> Result<Phone, AddInvitedError> {
        if self.has_key(&key) {
            return Err(AddInvitedError::Exists);
        }
        let now = self.observe(clock);
        let mut next = self.file.clone();
        let expires_at = match grant.role {
            PhoneRole::Guest => grant.guest_until,
            _ => None,
        };
        let stored = StoredPhone {
            id: opaque_id()?,
            key,
            name: clean_name(name).unwrap_or_else(|| "Phone".to_owned()),
            role: grant.role,
            added_at: now.at,
            expires_at,
            last_seen_at: None,
            used_away: false,
            invited_by: Some(invited_by),
            let_in_by,
        };
        next.phones.push(stored.clone());
        self.commit(next)?;
        Ok(stored.phone(false))
    }

    /// `None`: no such phone. `Some(Err)`: the name is not acceptable or
    /// the file could not be saved.
    pub fn rename(
        &mut self,
        id: &str,
        name: &str,
        clock: Timestamp,
    ) -> Option<Result<Phone, RenameError>> {
        let now = self.observe(clock);
        self.stored(id, now)?;
        let Some(name) =
            clean_name(name).filter(|n| n.chars().count() == name.trim().chars().count())
        else {
            return Some(Err(RenameError::InvalidName));
        };
        let mut next = self.file.clone();
        let mut renamed = None;
        for phone in &mut next.phones {
            if phone.id == id {
                phone.name = name.clone();
                renamed = Some(phone.phone(false));
            }
        }
        match self.commit(next) {
            Ok(()) => renamed.map(Ok),
            Err(err) => Some(Err(RenameError::Store(err))),
        }
    }

    /// Removes a phone. It is gone from memory at once, **whether or not
    /// the file could be saved**: a removal never fails open. On `Err` the
    /// file still names the phone; [`PhoneStore::flush`] saves again.
    /// `Ok(None)`: no such phone.
    pub fn remove(&mut self, id: &str) -> Result<Option<EndpointId>, StoreError> {
        let Some(key) = self.key_of(id) else {
            return Ok(None);
        };
        self.file.phones.retain(|p| p.id != id);
        self.retry = true;
        self.save()?;
        Ok(Some(key))
    }

    /// Notes that the phone talked to the home now. Memory only: it reaches
    /// the file with the next save or [`PhoneStore::flush`].
    pub fn touch(&mut self, key: &EndpointId, clock: Timestamp) {
        let now = self.observe(clock);
        if let Some(phone) = self.file.phones.iter_mut().find(|p| p.key == *key) {
            phone.last_seen_at = Some(now.at);
        }
    }

    /// Notes that the phone used the home from away; `true` the first time.
    /// Memory only, like [`PhoneStore::touch`]: it reaches the file with
    /// the next save or [`PhoneStore::flush`] (a restart before that tells
    /// the admins once more, never not at all).
    pub fn mark_used_away(&mut self, key: &EndpointId) -> bool {
        match self.file.phones.iter_mut().find(|p| p.key == *key) {
            Some(phone) if !phone.used_away => {
                phone.used_away = true;
                self.retry = true;
                true
            }
            _ => false,
        }
    }

    fn stored(&self, id: &str, now: Now) -> Option<&StoredPhone> {
        self.file
            .phones
            .iter()
            .find(|p| p.id == id && !p.expired(now))
    }

    /// Saves first, then changes memory: a failed write changes nothing.
    /// For changes that grant something (a new phone, a new name).
    fn commit(&mut self, mut next: ClientsFile) -> Result<(), StoreError> {
        next.latest_time = self.floor;
        write_clients(&self.path, &next)?;
        self.file = next;
        self.saved_floor = self.floor;
        self.retry = false;
        Ok(())
    }

    /// Writes memory as it is.
    fn save(&mut self) -> Result<(), StoreError> {
        self.file.latest_time = self.floor;
        write_clients(&self.path, &self.file)?;
        self.saved_floor = self.floor;
        self.retry = false;
        Ok(())
    }
}

fn write_clients(path: &Path, file: &ClientsFile) -> Result<(), StoreError> {
    let bytes = serde_json::to_vec_pretty(file).map_err(|_| damaged(CLIENTS_FILE))?;
    crate::write_private(path, &bytes).map_err(|e| io(CLIENTS_FILE, e))
}

/// Takes the lock on the data directory. `None`: there is no directory
/// yet, so nobody to share it with.
fn lock_dir(dir: &Path) -> Result<Option<std::fs::File>, StoreError> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = match options.open(dir.join(LOCK_FILE)) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(io(LOCK_FILE, source)),
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Err(StoreError::InUse),
        Err(std::fs::TryLockError::Error(source)) => Err(io(LOCK_FILE, source)),
    }
}

/// Temporary files left by a crash in the middle of a save.
fn sweep_temp_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let ours = [
            CLIENTS_FILE,
            IDENTITY_FILE,
            IDENTITY_SEALED_FILE,
            IDENTITY_PUBLIC_FILE,
            INVITATIONS_FILE,
            LINK_FILE,
            LOOKUP_FILE,
        ]
        .iter()
        .any(|file| name.starts_with(&format!(".{file}.")));
        if ours && name.ends_with(".tmp") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Why a phone let in by invitation was not added.
#[derive(Debug, thiserror::Error)]
pub enum AddInvitedError {
    /// The key is already in the list: an invitation never changes a phone.
    #[error("this key is already one of the home's phones")]
    Exists,
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<RandomError> for AddInvitedError {
    fn from(err: RandomError) -> Self {
        Self::Store(StoreError::Random(err))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RenameError {
    #[error("a phone's name must have 1 to {MAX_PHONE_NAME_CHARS} characters")]
    InvalidName,
    #[error(transparent)]
    Store(StoreError),
}

/// The one rule for a phone's name, shared with the Hub (which applies it
/// to names the household types): trims, drops control, invisible and
/// text-reordering characters, cuts to [`MAX_PHONE_NAME_CHARS`].
pub use vesta_core::clean_phone_name as clean_name;

/// 128 random bits as text: names a phone, a home or an invitation
/// without being a key.
pub(crate) fn opaque_id() -> Result<String, RandomError> {
    let mut bytes = [0u8; 16];
    crate::os_random(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

#[derive(Debug, Serialize, Deserialize)]
struct LinkFile {
    schema_version: u32,
    port: u16,
}

/// The port the link listened on last time (`link.json` in `dir`), if it
/// was saved. A damaged file is [`StoreError::Damaged`] (the caller takes
/// any free port and saves that one); one written by a newer version is
/// [`StoreError::NewerFile`] (better left as it is).
pub fn load_link_port(dir: &Path) -> Result<Option<u16>, StoreError> {
    let bytes = match std::fs::read(dir.join(LINK_FILE)) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(io(LINK_FILE, source)),
    };
    #[derive(Deserialize)]
    struct Version {
        schema_version: u32,
    }
    let version: Version = serde_json::from_slice(&bytes).map_err(|_| damaged(LINK_FILE))?;
    if version.schema_version > LINK_SCHEMA_VERSION {
        return Err(StoreError::NewerFile {
            file: LINK_FILE,
            found: version.schema_version,
        });
    }
    let file: LinkFile = serde_json::from_slice(&bytes).map_err(|_| damaged(LINK_FILE))?;
    Ok((file.port != 0).then_some(file.port))
}

/// Remembers the port the link listens on (`link.json` in `dir`).
pub fn save_link_port(dir: &Path, port: u16) -> Result<(), StoreError> {
    let file = LinkFile {
        schema_version: LINK_SCHEMA_VERSION,
        port,
    };
    let bytes = serde_json::to_vec_pretty(&file).map_err(|_| damaged(LINK_FILE))?;
    crate::write_private(&dir.join(LINK_FILE), &bytes).map_err(|e| io(LINK_FILE, e))
}

/// The home's secret key from `identity.key` in `dir`, created on first
/// start. The public half is the home's address for its phones.
///
/// It never makes a new key over an old home: a folder whose key a
/// keystore sealed (`identity.sealed`, which this path cannot open) is
/// [`StoreError::SealedKeyGone`], and one that lists phones but has no key
/// is [`StoreError::IdentityMissing`].
pub fn load_or_create_identity(dir: &Path) -> Result<SecretKey, StoreError> {
    let path = dir.join(IDENTITY_FILE);
    match std::fs::read(&path) {
        Ok(mut bytes) => {
            let key: Result<[u8; 32], _> = bytes.as_slice().try_into();
            bytes.fill(0);
            let key = key.map_err(|_| damaged(IDENTITY_FILE))?;
            tighten(&path).map_err(|e| io(IDENTITY_FILE, e))?;
            Ok(SecretKey::from_bytes(&key))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // A home whose key a keystore sealed (the Android wall tablet)
            // is not opened by this build: never a new key over it.
            let sealed = dir
                .join(IDENTITY_SEALED_FILE)
                .try_exists()
                .map_err(|e| io(IDENTITY_SEALED_FILE, e))?;
            if sealed {
                return Err(StoreError::SealedKeyGone);
            }
            // Nor over a home that lists phones: its key was lost.
            let lists_phones = dir
                .join(CLIENTS_FILE)
                .try_exists()
                .map_err(|e| io(CLIENTS_FILE, e))?;
            if lists_phones {
                return Err(StoreError::IdentityMissing);
            }
            std::fs::create_dir_all(dir).map_err(|e| io(IDENTITY_FILE, e))?;
            let key = crate::new_secret_key()?;
            crate::write_private(&path, &key.to_bytes()).map_err(|e| io(IDENTITY_FILE, e))?;
            Ok(key)
        }
        Err(source) => Err(io(IDENTITY_FILE, source)),
    }
}

/// Largest sealed key read back: a nonce, the key and a tag are a few
/// dozen bytes; anything far larger is not one of ours.
const MAX_SEALED_IDENTITY_BYTES: u64 = 4096;

/// The home's secret key, kept sealed by `sealer` in `identity.sealed`
/// (the Android wall tablet, where the Android Keystore holds the key that
/// seals it: `pairing.md`, "Identities"). Made on first start, or moved
/// there from a plain `identity.key` left by an earlier version: the home
/// keeps its identity, and no phone has to be added again.
///
/// The move never leaves a moment without a readable key, wherever the
/// process is killed: the sealed copy is written beside the plain one
/// (atomically), read back, opened and compared, and only then is the
/// plain one removed. A start that finds both uses the sealed one once it
/// opens and removes the plain one; a sealed copy that does not open while
/// the plain one is still there is made again from it, and a keystore that
/// does not answer right now leaves the plain key in use for this run, but
/// only when the plain key is provably the home's: its public half is the
/// one kept beside the sealed key (`identity.pub`). When the keystore cannot
/// seal right now, the plain key is used for this run and the move is tried
/// again at the next start.
///
/// It never makes a new key over an old home: a sealed key that will not
/// open is [`StoreError::SealedKeyGone`], and no key at all in a folder
/// that lists phones is [`StoreError::IdentityMissing`]. Either leaves the
/// folder as it was; what to do is the household's choice.
pub fn load_or_create_sealed_identity(
    dir: &Path,
    sealer: &dyn KeySealer,
) -> Result<SecretKey, StoreError> {
    let sealed_path = dir.join(IDENTITY_SEALED_FILE);
    let plain_path = dir.join(IDENTITY_FILE);
    let plain = read_plain_identity(&plain_path)?;
    let Some(sealed) = read_sealed_identity(&sealed_path)? else {
        return match plain {
            Plain::Key(key) => Ok(seal_and_retire(dir, sealer, *key)),
            Plain::Damaged => Err(damaged(IDENTITY_FILE)),
            Plain::Missing => {
                let lists_phones = dir
                    .join(CLIENTS_FILE)
                    .try_exists()
                    .map_err(|e| io(CLIENTS_FILE, e))?;
                if lists_phones {
                    return Err(StoreError::IdentityMissing);
                }
                create_sealed_identity(dir, sealer)
            }
        };
    };
    // An empty answer stands for a file far too large to be ours.
    let opened = if sealed.is_empty() {
        Err(KeyStoreError::Damaged)
    } else {
        sealer.open(&sealed)
    };
    match opened {
        Ok(mut bytes) => {
            let key = SecretKey::from_bytes(&bytes);
            bytes.fill(0);
            tighten(&sealed_path).map_err(|e| io(IDENTITY_SEALED_FILE, e))?;
            if !is_the_homes(dir, &key)? {
                // Missing or changed: the sealed key, which opened, is right.
                let written =
                    crate::write_private(&dir.join(IDENTITY_PUBLIC_FILE), key.public().as_bytes());
                if let Err(error) = written {
                    tracing::warn!(%error, "could not write {IDENTITY_PUBLIC_FILE}");
                }
            }
            retire_plain(dir, &plain, &key);
            Ok(key)
        }
        Err(KeyStoreError::Damaged) => match plain {
            Plain::Key(key) if is_the_homes(dir, &key)? => {
                tracing::warn!(
                    "{IDENTITY_SEALED_FILE} does not open but {IDENTITY_FILE}, the same key, is \
                     still there: sealing it again from it"
                );
                Ok(seal_and_retire(dir, sealer, *key))
            }
            Plain::Key(_) | Plain::Missing | Plain::Damaged => Err(StoreError::SealedKeyGone),
        },
        Err(KeyStoreError::Io(source)) => match plain {
            Plain::Key(key) if is_the_homes(dir, &key)? => {
                tracing::warn!(
                    "the keystore did not open the home's key right now: using {IDENTITY_FILE}, \
                     the same key and still there, for this run"
                );
                Ok(*key)
            }
            Plain::Key(_) | Plain::Missing | Plain::Damaged => {
                Err(io(IDENTITY_SEALED_FILE, source))
            }
        },
    }
}

/// Whether `key` is the one whose public half was kept beside the sealed
/// key. Without that record nothing can tell, and the answer is no.
fn is_the_homes(dir: &Path, key: &SecretKey) -> Result<bool, StoreError> {
    match std::fs::read(dir.join(IDENTITY_PUBLIC_FILE)) {
        Ok(bytes) => Ok(bytes.as_slice() == key.public().as_bytes()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(io(IDENTITY_PUBLIC_FILE, source)),
    }
}

/// What `identity.key` holds.
enum Plain {
    Missing,
    Key(Box<SecretKey>),
    /// Not 32 bytes: not a key.
    Damaged,
}

fn read_plain_identity(path: &Path) -> Result<Plain, StoreError> {
    match std::fs::read(path) {
        Ok(mut bytes) => {
            let key: Result<[u8; 32], _> = bytes.as_slice().try_into();
            bytes.fill(0);
            Ok(match key {
                Ok(mut key) => {
                    let secret = SecretKey::from_bytes(&key);
                    key.fill(0);
                    Plain::Key(Box::new(secret))
                }
                Err(_) => Plain::Damaged,
            })
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Plain::Missing),
        Err(source) => Err(io(IDENTITY_FILE, source)),
    }
}

fn read_sealed_identity(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
    match std::fs::metadata(path) {
        // Not ours: it opens nothing (see the caller).
        Ok(meta) if meta.len() > MAX_SEALED_IDENTITY_BYTES => Ok(Some(Vec::new())),
        Ok(_) => match std::fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(io(IDENTITY_SEALED_FILE, source)),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io(IDENTITY_SEALED_FILE, source)),
    }
}

/// A new home: a new key, sealed, proved to open, never written in the
/// clear.
fn create_sealed_identity(dir: &Path, sealer: &dyn KeySealer) -> Result<SecretKey, StoreError> {
    std::fs::create_dir_all(dir).map_err(|e| io(IDENTITY_SEALED_FILE, e))?;
    let key = crate::new_secret_key()?;
    seal_identity(dir, sealer, &key)?;
    Ok(key)
}

/// Seals `key` into `identity.sealed` and proves it opens to the same key.
/// A copy that opens to something else is removed.
fn seal_identity(dir: &Path, sealer: &dyn KeySealer, key: &SecretKey) -> Result<(), StoreError> {
    let path = dir.join(IDENTITY_SEALED_FILE);
    // The public half first: whatever is sealed below is this key.
    crate::write_private(&dir.join(IDENTITY_PUBLIC_FILE), key.public().as_bytes())
        .map_err(|e| io(IDENTITY_PUBLIC_FILE, e))?;
    let mut bytes = key.to_bytes();
    let sealed = sealer.seal(&bytes);
    bytes.fill(0);
    let sealed = sealed.map_err(|e| keystore(IDENTITY_SEALED_FILE, e))?;
    crate::write_private(&path, &sealed).map_err(|e| io(IDENTITY_SEALED_FILE, e))?;
    let back = std::fs::read(&path).map_err(|e| io(IDENTITY_SEALED_FILE, e))?;
    let mut opened = sealer
        .open(&back)
        .map_err(|e| keystore(IDENTITY_SEALED_FILE, e))?;
    let same = SecretKey::from_bytes(&opened).public() == key.public();
    opened.fill(0);
    if !same {
        let _ = std::fs::remove_file(&path);
        return Err(damaged(IDENTITY_SEALED_FILE));
    }
    Ok(())
}

/// Moves a plain key into `identity.sealed` and removes the plain one once
/// the sealed one is proved; if that cannot be done now, the plain key
/// stays (and is used) until the next start tries again.
fn seal_and_retire(dir: &Path, sealer: &dyn KeySealer, key: SecretKey) -> SecretKey {
    match seal_identity(dir, sealer, &key) {
        Ok(()) => {
            remove_plain(dir);
            tracing::info!("the home's key is now sealed by the keystore; its plain copy is gone");
        }
        Err(error) => tracing::warn!(
            "the home's key stays in {IDENTITY_FILE} for now ({error}): sealing it is tried again \
             at the next start"
        ),
    }
    key
}

/// The sealed key opened: a plain copy of the same key, or a damaged one,
/// is removed. A plain key that is a *different* key was put there by
/// someone else: it is not used, and left as it is.
fn retire_plain(dir: &Path, plain: &Plain, key: &SecretKey) {
    match plain {
        Plain::Missing => {}
        Plain::Key(other) if other.public() != key.public() => tracing::error!(
            "{IDENTITY_FILE} holds another key than the home's sealed one: it is not used, and \
             left as it is"
        ),
        Plain::Key(_) | Plain::Damaged => remove_plain(dir),
    }
}

fn remove_plain(dir: &Path) {
    let removed = match std::fs::remove_file(dir.join(IDENTITY_FILE)) {
        Ok(()) => sync_dir(dir),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    };
    if let Err(error) = removed {
        tracing::warn!(
            %error,
            "could not remove the plain {IDENTITY_FILE}: it is removed at the next start"
        );
    }
}

/// The removal itself must survive a power cut.
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn keystore(file: &'static str, error: KeyStoreError) -> StoreError {
    match error {
        KeyStoreError::Io(source) => io(file, source),
        KeyStoreError::Damaged => damaged(file),
    }
}

/// The secret the home's name on the home network is derived from
/// (`lookup.key` in `dir`), created on first start with the OS CSPRNG.
///
/// A file of the wrong size is replaced with a new secret, and the log says
/// so: the link must not stop over it, and the old secret is unusable
/// anyway. Phones added before then keep reaching the home at the
/// addresses they know, but cannot find it by name if its address changes
/// until they are added again. Any other read error is an error, as for
/// `identity.key`.
pub fn load_or_create_lookup_secret(dir: &Path) -> Result<LookupSecret, StoreError> {
    let path = dir.join(LOOKUP_FILE);
    match std::fs::read(&path) {
        Ok(mut bytes) => {
            let secret: Result<[u8; SECRET_LEN], _> = bytes.as_slice().try_into();
            bytes.fill(0);
            match secret {
                Ok(mut secret) => {
                    tighten(&path).map_err(|e| io(LOOKUP_FILE, e))?;
                    let secret_key = LookupSecret::from_bytes(secret);
                    secret.fill(0);
                    Ok(secret_key)
                }
                Err(_) => {
                    tracing::warn!(
                        "{LOOKUP_FILE} was damaged: made a new one. Phones added before cannot \
                         find this home by name if its address changes, until they are added again"
                    );
                    create_lookup_secret(dir, &path)
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => create_lookup_secret(dir, &path),
        Err(source) => Err(io(LOOKUP_FILE, source)),
    }
}

fn create_lookup_secret(dir: &Path, path: &Path) -> Result<LookupSecret, StoreError> {
    std::fs::create_dir_all(dir).map_err(|e| io(LOOKUP_FILE, e))?;
    let secret = LookupSecret::generate()?;
    crate::write_private(path, secret.expose()).map_err(|e| io(LOOKUP_FILE, e))?;
    Ok(secret)
}

/// A key file readable by others (copied by hand, restored from a backup)
/// is made private again.
fn tighten(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)?.permissions().mode();
        if mode & 0o077 != 0 {
            tracing::warn!(
                file = %path.file_name().and_then(|n| n.to_str()).unwrap_or("?"),
                "a key file of the home was readable by others; made it private"
            );
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn io(file: &'static str, source: std::io::Error) -> StoreError {
    StoreError::Io { file, source }
}

fn damaged(file: &'static str) -> StoreError {
    StoreError::Damaged { file }
}

#[cfg(test)]
mod link_port_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn temp_dir() -> PathBuf {
        let mut suffix = [0u8; 8];
        crate::os_random(&mut suffix).unwrap();
        let name: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("vesta-link-port-{name}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_links_port_is_remembered_privately() {
        let dir = temp_dir();
        assert_eq!(load_link_port(&dir).unwrap(), None);
        save_link_port(&dir, 40123).unwrap();
        assert_eq!(load_link_port(&dir).unwrap(), Some(40123));
        save_link_port(&dir, 40124).unwrap();
        assert_eq!(load_link_port(&dir).unwrap(), Some(40124));
        let raw = std::fs::read_to_string(dir.join(LINK_FILE)).unwrap();
        assert!(raw.contains("\"schema_version\": 1"), "{raw}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(LINK_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_damaged_or_newer_link_file_is_reported() {
        let dir = temp_dir();
        std::fs::write(dir.join(LINK_FILE), b"not json").unwrap();
        assert!(matches!(
            load_link_port(&dir),
            Err(StoreError::Damaged { file: LINK_FILE })
        ));
        std::fs::write(dir.join(LINK_FILE), br#"{"schema_version": 1, "port": 0}"#).unwrap();
        assert_eq!(load_link_port(&dir).unwrap(), None, "port 0 means none");
        std::fs::write(
            dir.join(LINK_FILE),
            br#"{"schema_version": 2, "ports": [1, 2]}"#,
        )
        .unwrap();
        assert!(matches!(
            load_link_port(&dir),
            Err(StoreError::NewerFile { found: 2, .. })
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod sealed_tests;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let mut suffix = [0u8; 8];
        crate::os_random(&mut suffix).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "vesta-link-{name}-{}",
            URL_SAFE_NO_PAD.encode(suffix)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + secs).unwrap()
    }

    /// A restart: the old store lets go of the directory first.
    fn reopen(store: PhoneStore, dir: &Path) -> PhoneStore {
        drop(store);
        PhoneStore::open(dir).unwrap()
    }

    fn key() -> EndpointId {
        crate::new_secret_key().unwrap().public()
    }

    fn member() -> PairingGrant {
        PairingGrant {
            role: PhoneRole::Member,
            guest_until: None,
        }
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn identity_is_created_once_and_private() {
        let dir = temp_dir("identity");
        let first = load_or_create_identity(&dir).unwrap();
        let again = load_or_create_identity(&dir).unwrap();
        assert_eq!(first.public(), again.public());
        assert_eq!(std::fs::read(dir.join(IDENTITY_FILE)).unwrap().len(), 32);
        #[cfg(unix)]
        assert_eq!(mode(&dir.join(IDENTITY_FILE)), 0o600);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join(IDENTITY_FILE);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            load_or_create_identity(&dir).unwrap();
            assert_eq!(mode(&path), 0o600);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_lookup_secret_is_created_once_private_and_apart_from_the_identity() {
        let dir = temp_dir("lookup");
        let first = load_or_create_lookup_secret(&dir).unwrap();
        let again = load_or_create_lookup_secret(&dir).unwrap();
        assert_eq!(
            first, again,
            "the same secret, so the same name, every start"
        );
        let path = dir.join(LOOKUP_FILE);
        assert_eq!(std::fs::read(&path).unwrap(), first.expose());
        let identity = load_or_create_identity(&dir).unwrap();
        assert_ne!(&identity.to_bytes(), first.expose());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(mode(&path), 0o600);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            load_or_create_lookup_secret(&dir).unwrap();
            assert_eq!(mode(&path), 0o600);
        }

        // A damaged file does not stop the home: a new secret replaces it.
        std::fs::write(&path, b"short").unwrap();
        let replaced = load_or_create_lookup_secret(&dir).unwrap();
        assert_ne!(replaced, first);
        assert_eq!(load_or_create_lookup_secret(&dir).unwrap(), replaced);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_damaged_identity_is_an_error_not_a_new_home() {
        let dir = temp_dir("identity-damaged");
        std::fs::write(dir.join(IDENTITY_FILE), b"short").unwrap();
        assert!(matches!(
            load_or_create_identity(&dir),
            Err(StoreError::Damaged { .. })
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn phones_survive_a_restart_with_public_data_only() {
        let dir = temp_dir("clients");
        let mut store = PhoneStore::open(&dir).unwrap();
        assert!(store.list(at(0), |_| false).is_empty());
        let home_id = store.home_id().to_owned();

        let phone_key = key();
        let added = store
            .add(phone_key, "  Kitchen tablet ", member(), at(0))
            .unwrap();
        assert_eq!(added.name, "Kitchen tablet");
        assert_eq!(added.role, PhoneRole::Member);
        assert_eq!(added.added_at, at(0));
        assert!(added.expires_at.is_none() && added.last_seen_at.is_none());
        // Opaque: 128 random bits, nothing derived from the key.
        assert_eq!(added.id.len(), 22);
        assert_ne!(added.id, phone_key.to_string());

        let path = dir.join(CLIENTS_FILE);
        #[cfg(unix)]
        assert_eq!(mode(&path), 0o600);
        let text = std::fs::read_to_string(&path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["phones"][0]["key"], phone_key.to_string());
        // No temporary file is left behind: the list and the lock.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);

        let mut store = reopen(store, &dir);
        assert_eq!(store.home_id(), home_id);
        assert_eq!(store.list(at(1), |_| false), vec![added.clone()]);
        assert_eq!(store.by_key(&phone_key, at(1)), Some(added.clone()));
        assert_eq!(store.by_id(&added.id, at(1)), Some(added));
        assert!(store.by_key(&key(), at(1)).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn expired_guests_are_neither_listed_nor_accepted() {
        let dir = temp_dir("guests");
        let mut store = PhoneStore::open(&dir).unwrap();
        let guest_key = key();
        let grant = PairingGrant {
            role: PhoneRole::Guest,
            guest_until: Some(at(100)),
        };
        let guest = store.add(guest_key, "Guest", grant, at(0)).unwrap();
        assert_eq!(guest.expires_at, Some(at(100)));
        let member_phone = store.add(key(), "Hall phone", member(), at(1)).unwrap();

        assert_eq!(store.list(at(99), |_| false).len(), 2);
        assert!(store.by_key(&guest_key, at(99)).is_some());
        assert!(store.expired_keys(at(99)).is_empty());

        assert_eq!(store.list(at(100), |_| false), vec![member_phone]);
        assert!(store.by_key(&guest_key, at(100)).is_none());
        assert!(store.by_id(&guest.id, at(100)).is_none());
        assert_eq!(store.expired_keys(at(100)), vec![guest_key]);
        assert!(store.rename(&guest.id, "Back again", at(100)).is_none());

        // The next change drops it from the file too.
        store.add(key(), "Another", member(), at(101)).unwrap();
        assert!(store.key_of(&guest.id).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rename_remove_and_last_seen() {
        let dir = temp_dir("edit");
        let mut store = PhoneStore::open(&dir).unwrap();
        let phone_key = key();
        let phone = store.add(phone_key, "", member(), at(0)).unwrap();
        assert_eq!(
            phone.name, "Phone",
            "an empty suggestion gets a placeholder"
        );

        let renamed = store
            .rename(&phone.id, "  Hall phone  ", at(1))
            .unwrap()
            .unwrap();
        assert_eq!(renamed.name, "Hall phone");
        assert!(matches!(
            store.rename(&phone.id, "   ", at(1)),
            Some(Err(RenameError::InvalidName))
        ));
        let long = "x".repeat(MAX_PHONE_NAME_CHARS + 1);
        assert!(matches!(
            store.rename(&phone.id, &long, at(1)),
            Some(Err(RenameError::InvalidName))
        ));
        assert!(
            store
                .rename(&phone.id, &"x".repeat(MAX_PHONE_NAME_CHARS), at(1))
                .unwrap()
                .is_ok()
        );
        assert!(store.rename("nobody", "Name", at(1)).is_none());

        store.touch(&phone_key, at(5));
        assert_eq!(
            store.by_id(&phone.id, at(6)).unwrap().last_seen_at,
            Some(at(5))
        );
        assert!(store.list(at(6), |k| *k == phone_key)[0].connected);

        assert_eq!(store.remove(&phone.id).unwrap(), Some(phone_key));
        assert_eq!(store.remove(&phone.id).unwrap(), None);
        assert!(reopen(store, &dir).list(at(7), |_| false).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn guest_until(secs: i64) -> PairingGrant {
        PairingGrant {
            role: PhoneRole::Guest,
            guest_until: Some(at(secs)),
        }
    }

    #[test]
    fn an_expired_guest_is_deleted_and_a_clock_set_back_does_not_revive_it() {
        let dir = temp_dir("clock-back");
        let mut store = PhoneStore::open(&dir).unwrap();
        let guest_key = key();
        store
            .add(guest_key, "Guest", guest_until(100), at(0))
            .unwrap();
        assert!(store.purge(at(99)).is_empty());
        assert_eq!(store.purge(at(100)), vec![guest_key]);
        assert!(store.purge(at(100)).is_empty(), "deleted once");
        let text = std::fs::read_to_string(dir.join(CLIENTS_FILE)).unwrap();
        assert!(!text.contains(&guest_key.to_string()), "gone from the file");

        // The clock goes back, in this run and after a restart.
        assert!(store.by_key(&guest_key, at(10)).is_none());
        let mut store = reopen(store, &dir);
        assert!(store.by_key(&guest_key, at(10)).is_none());
        assert!(store.list(at(10), |_| false).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn time_never_counts_as_earlier_than_what_the_home_already_saw() {
        let dir = temp_dir("floor");
        let mut store = PhoneStore::open(&dir).unwrap();
        let guest_key = key();
        let member_key = key();
        store
            .add(guest_key, "Guest", guest_until(100), at(0))
            .unwrap();
        store
            .add(member_key, "Hall phone", member(), at(1))
            .unwrap();
        // The home lives past the guest's end; nothing deletes the guest
        // (say the save failed), only the latest time reaches the file.
        store.touch(&member_key, at(150));
        store.flush(at(150)).unwrap();

        // Restart with a clock that says "before the end".
        let mut store = reopen(store, &dir);
        assert!(store.by_key(&guest_key, at(50)).is_none());
        assert_eq!(store.expired_keys(at(50)), vec![guest_key]);
        // Members do not depend on the time.
        assert!(store.by_key(&member_key, at(50)).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn without_a_trustworthy_clock_guests_wait_but_are_not_deleted() {
        let dir = temp_dir("untrusted");
        let mut store = PhoneStore::open(&dir).unwrap();
        let guest_key = key();
        store
            .add(guest_key, "Guest", guest_until(1_000), at(0))
            .unwrap();
        store.touch(&guest_key, at(500));
        store.flush(at(500)).unwrap();

        let mut store = reopen(store, &dir);
        // The clock reads earlier than a time already seen: nobody knows
        // what time it is, so guests count as expired...
        assert!(store.by_key(&guest_key, at(10)).is_none());
        assert!(store.list(at(10), |_| false).is_empty());
        assert_eq!(store.expired_keys(at(10)), vec![guest_key]);
        // ...but a guest with time left is not deleted for it.
        assert!(store.purge(at(10)).is_empty());
        // A few seconds back is a time sync, not a lost clock.
        assert!(store.by_key(&guest_key, at(497)).is_some());
        // The clock is right again: the guest is back until its end.
        assert!(store.by_key(&guest_key, at(600)).is_some());
        assert!(store.by_key(&guest_key, at(1_000)).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_removal_takes_effect_even_when_the_save_fails() {
        let dir = temp_dir("remove-fails");
        let mut store = PhoneStore::open(&dir).unwrap();
        let phone_key = key();
        let phone = store.add(phone_key, "Lost phone", member(), at(0)).unwrap();

        // The disk stops taking writes.
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(store.remove(&phone.id).is_err());
        assert!(store.by_key(&phone_key, at(1)).is_none());
        assert!(store.by_id(&phone.id, at(1)).is_none());
        assert!(store.list(at(1), |_| false).is_empty());
        assert!(store.flush(at(2)).is_err(), "still trying");

        // It works again: the removal reaches the file without anyone
        // asking a second time.
        std::fs::create_dir_all(&dir).unwrap();
        store.flush(at(3)).unwrap();
        let mut reopened = reopen(store, &dir);
        assert!(reopened.list(at(4), |_| false).is_empty());
        assert!(reopened.by_key(&phone_key, at(4)).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn last_seen_is_kept_in_memory_and_saved_with_the_next_flush() {
        let dir = temp_dir("last-seen");
        let mut store = PhoneStore::open(&dir).unwrap();
        let phone_key = key();
        store.add(phone_key, "Hall phone", member(), at(0)).unwrap();
        let before = std::fs::read(dir.join(CLIENTS_FILE)).unwrap();
        store.touch(&phone_key, at(5));
        store.flush(at(5)).unwrap();
        assert_eq!(
            std::fs::read(dir.join(CLIENTS_FILE)).unwrap(),
            before,
            "not yet"
        );
        store.flush(at(61)).unwrap();
        let mut reopened = reopen(store, &dir);
        assert_eq!(
            reopened.by_key(&phone_key, at(62)).unwrap().last_seen_at,
            Some(at(5))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn two_hubs_cannot_share_a_data_directory() {
        let dir = temp_dir("lock");
        let first = PhoneStore::open(&dir).unwrap();
        assert!(matches!(PhoneStore::open(&dir), Err(StoreError::InUse)));
        // Shutting down (or crashing: the OS drops the lock) frees it.
        let mut first = first;
        first.release();
        let second = PhoneStore::open(&dir).unwrap();
        assert!(matches!(PhoneStore::open(&dir), Err(StoreError::InUse)));
        drop(second);
        drop(first);
        PhoneStore::open(&dir).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn files_left_by_a_crash_in_the_middle_of_a_save_are_swept() {
        let dir = temp_dir("sweep");
        let leftover = dir.join(".clients.json.0011223344556677.tmp");
        std::fs::write(&leftover, b"{").unwrap();
        std::fs::write(dir.join("notes.tmp"), b"not ours").unwrap();
        PhoneStore::open(&dir).unwrap();
        assert!(!leftover.exists());
        assert!(dir.join("notes.tmp").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_key_that_pairs_again_keeps_its_id() {
        let dir = temp_dir("again");
        let mut store = PhoneStore::open(&dir).unwrap();
        let phone_key = key();
        let first = store.add(phone_key, "Hall phone", member(), at(0)).unwrap();
        let admin = PairingGrant {
            role: PhoneRole::Admin,
            guest_until: None,
        };
        let second = store.add(phone_key, "Other name", admin, at(9)).unwrap();
        assert_eq!(second.id, first.id);
        assert_eq!(second.name, "Hall phone");
        assert_eq!(second.role, PhoneRole::Admin);
        assert_eq!(store.list(at(10), |_| false).len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn damaged_or_newer_files_are_refused() {
        let dir = temp_dir("damaged");
        std::fs::write(dir.join(CLIENTS_FILE), b"{ not json").unwrap();
        assert!(matches!(
            PhoneStore::open(&dir),
            Err(StoreError::Damaged { .. })
        ));
        std::fs::write(
            dir.join(CLIENTS_FILE),
            br#"{"schema_version": 2, "home_id": "x", "phones": [], "new": true}"#,
        )
        .unwrap();
        assert!(matches!(
            PhoneStore::open(&dir),
            Err(StoreError::NewerSchema { found: 2 })
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_save_changes_nothing() {
        let dir = temp_dir("readonly");
        let mut store = PhoneStore::open(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(store.add(key(), "Hall phone", member(), at(0)).is_err());
        assert!(store.list(at(0), |_| false).is_empty());
    }
}
