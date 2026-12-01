//! The homes this phone was added to (`pairing.md`, "Data at rest" and
//! "Multiple homes").
//!
//! - `homes.json` in the app's private data folder: per home its public key
//!   (the hub's `EndpointId`), the opaque home id, the home's name and an
//!   optional name given on this phone, the role, a guest's end time and
//!   the addresses where it answered, and the home's lookup secret (to find
//!   it on the home network when those addresses stop working). Plus which
//!   home is active: one at a time. Written to a temporary file and
//!   renamed, mode `0600` on unix, with a `schema_version` (2; version 1
//!   files, from before homes carried a lookup secret, are still read).
//! - What ties the phone's check before a sensitive command to the faces
//!   and fingers set up when it joined (`tie`, optional; `away-from-home.md`,
//!   section 3): kept here so it goes with its home, opaque to the link (the
//!   app reads it, and fails closed on what it cannot read).
//! - The phone's private key for each home goes to a [`KeyStore`], never to
//!   this file: the OS keystore where the app has one (see
//!   [`SealedFileKeyStore`](crate::client::SealedFileKeyStore) and the
//!   app's own stores), a `0600` file per home
//!   ([`FileKeyStore`](crate::client::FileKeyStore)) where it has none.
//!
//! - The invitations this phone answered and is waiting on
//!   ([`Claim`](crate::client::invitation::Claim): the door, its relays,
//!   the door's commitment and this phone's value; never the invitation's
//!   secret), in `invitations`, an optional field of version 2 that an
//!   older app reads and writes back without. This phone's key for that
//!   home waits in the [`KeyStore`] under the door's key until it is let
//!   in; `invitation_keys` names those keys (the only ones an invitation
//!   may write or remove) and `spent_invitations` the doors this phone is
//!   done with, so a link is never answered twice from it.
//!
//! Every change locks `homes.lock` (an OS file lock) and reads the file
//! again first, so two programs using the same folder (the developer's
//! `phone` example, say) never undo each other's changes.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use iroh::{EndpointId, SecretKey};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use vesta_core::pairing::PhoneRole;

use crate::away::RelayList;
use crate::client::invitation::Claim;
use crate::client::{Home, Joined, KeyStore, KeyStoreError, MAX_HOME_NAME_CHARS};
use crate::lookup::LookupSecret;
use crate::payload::is_home_network;

pub const HOMES_FILE: &str = "homes.json";
/// Held while `homes.json` is being changed.
pub const LOCK_FILE: &str = "homes.lock";
/// Version of `homes.json`. 2 added the lookup secret: an older version
/// refuses the file instead of writing it back without the secrets.
pub const HOMES_SCHEMA_VERSION: u32 = 2;
/// Addresses remembered per home, newest first.
pub const MAX_CACHED_ADDRS: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum HomesError {
    #[error("could not read or write the list of homes")]
    Io(#[source] std::io::Error),
    #[error("{HOMES_FILE} is damaged")]
    Damaged,
    #[error("{HOMES_FILE} was written by a newer version (schema {found})")]
    NewerSchema { found: u32 },
    #[error("a home's name must have 1 to {MAX_HOME_NAME_CHARS} characters, all visible")]
    InvalidName,
    /// This phone was never added to that home (or it was removed here).
    #[error("this phone has no such home")]
    NotFound,
    /// The key for that home is gone or unusable (a restored or reset
    /// phone): the app says "Add this phone again".
    #[error("this phone's key for the home is missing")]
    KeyMissing,
    #[error(transparent)]
    Key(#[from] KeyStoreError),
    /// An invitation named a home this phone already has (its key or its
    /// id): an invitation never replaces a home.
    #[error("this phone already uses that home")]
    AlreadyHere,
    /// This phone opened that invitation before: it is answered once.
    #[error("this phone already opened that invitation")]
    AlreadyOpened,
}

impl HomesError {
    /// The only way forward is to add this phone to that home again.
    pub fn needs_adding_again(&self) -> bool {
        matches!(self, Self::KeyMissing | Self::Key(KeyStoreError::Damaged))
    }
}

/// A key [`Homes::keep_key_first`] kept before the home accepted it, and
/// the one it replaced. Hand it to [`Homes::add_kept`] once the home
/// accepted, or to [`Homes::restore_key`] if it did not; dropped, the new
/// key simply stays.
pub struct KeptKey {
    hub: EndpointId,
    previous: Option<SecretKey>,
}

impl std::fmt::Debug for KeptKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeptKey")
            .field("hub", &self.hub)
            .field("previous", &self.previous.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// One home as this phone knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeEntry {
    /// What the home told this phone when it joined (its name as of the
    /// last connection, [`Homes::learn_home_name`]), and where it answers.
    pub home: Home,
    /// A name given on this phone ("rename locally"); `None`: the home's own.
    pub name: Option<String>,
    pub added_at: Timestamp,
    /// What ties this phone's check before a sensitive command to the faces
    /// and fingers set up when it joined this home, as the app wrote it
    /// ([`Homes::set_tie`]); `None`: not tied yet. Joining the home again
    /// starts without one.
    pub tie: Option<serde_json::Value>,
}

impl HomeEntry {
    /// What to call this home on screen. Empty only if the home sent no
    /// usable name and nobody named it here: the app shows its own word.
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.home.home_name)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct HomesFile {
    schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active: Option<EndpointId>,
    homes: Vec<StoredHome>,
    /// Invitations this phone answered, waiting for an admin.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    invitations: Vec<Claim>,
    /// The doors this phone keeps a key for (an invitation joined, not yet
    /// let in or forgotten): the keystore names it may write and remove.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    invitation_keys: Vec<EndpointId>,
    /// Doors of invitations this phone is done with, the latest
    /// [`MAX_SPENT_INVITATIONS`]: never answered again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    spent_invitations: Vec<EndpointId>,
}

/// Spent invitations remembered: far more than anyone opens.
pub const MAX_SPENT_INVITATIONS: usize = 64;

/// Remembers `door` as spent, the latest kept.
/// Whether `name` is a door this file keeps a key or an answer for: a
/// name no home may take.
fn taken_by_an_invitation(file: &HomesFile, name: &EndpointId) -> bool {
    file.invitation_keys.contains(name)
        || file.invitations.iter().any(|claim| claim.door() == *name)
}

fn spend(file: &mut HomesFile, door: EndpointId) {
    file.spent_invitations.retain(|kept| *kept != door);
    file.spent_invitations.push(door);
    let extra = file
        .spent_invitations
        .len()
        .saturating_sub(MAX_SPENT_INVITATIONS);
    file.spent_invitations.drain(..extra);
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredHome {
    hub: EndpointId,
    home_id: String,
    home_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    role: PhoneRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<Timestamp>,
    addrs: Vec<SocketAddr>,
    added_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lookup: Option<LookupSecret>,
    /// Optional in version 2: an older app reads the file, ignores it and
    /// writes it back without it; the phone learns it again on its next
    /// connection. Kept as text and read leniently, so an entry this
    /// version cannot use never makes the whole file unreadable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relays: Option<Vec<String>>,
    /// Optional, opaque to the link: the app's ([`HomeEntry::tie`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tie: Option<serde_json::Value>,
}

impl StoredHome {
    fn entry(&self) -> HomeEntry {
        HomeEntry {
            home: Home {
                hub: self.hub,
                home_id: self.home_id.clone(),
                home_name: self.home_name.clone(),
                role: self.role,
                expires_at: self.expires_at,
                addrs: self.addrs.clone(),
                lookup: self.lookup.clone(),
                relays: self.relays.as_ref().map(|relays| {
                    // A relay on loopback only from a home on loopback, or
                    // where tests use iroh's relay for tests (an invited
                    // home has no address to tell).
                    RelayList::received(
                        relays,
                        crate::client::on_loopback(&self.addrs) || crate::loopback_relays_ok(),
                    )
                }),
            },
            name: self.name.clone(),
            added_at: self.added_at,
            tie: self.tie.clone(),
        }
    }
}

/// The homes of this phone, in memory and in `homes.json`.
pub struct Homes {
    dir: PathBuf,
    keys: Box<dyn KeyStore>,
    file: Mutex<HomesFile>,
}

impl std::fmt::Debug for Homes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Homes")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl Homes {
    /// Loads `homes.json` from `dir` (the app's private data folder), or
    /// starts with no homes. A damaged file or one from a newer version is
    /// an error, never silently replaced.
    pub fn open(
        dir: impl Into<PathBuf>,
        keys: impl KeyStore + 'static,
    ) -> Result<Self, HomesError> {
        let dir = dir.into();
        crate::create_private_dir(&dir).map_err(HomesError::Io)?;
        sweep_temp_files(&dir);
        let file = read(&dir)?;
        Ok(Self {
            dir,
            keys: Box::new(keys),
            file: Mutex::new(file),
        })
    }

    fn lock(&self) -> MutexGuard<'_, HomesFile> {
        self.file.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every home, in the order they were added.
    pub fn list(&self) -> Vec<HomeEntry> {
        self.lock().homes.iter().map(StoredHome::entry).collect()
    }

    pub fn get(&self, hub: &EndpointId) -> Option<HomeEntry> {
        self.lock()
            .homes
            .iter()
            .find(|home| home.hub == *hub)
            .map(StoredHome::entry)
    }

    /// The one home the app shows now, if any.
    pub fn active(&self) -> Option<HomeEntry> {
        let file = self.lock();
        let active = file.active?;
        file.homes
            .iter()
            .find(|home| home.hub == active)
            .map(StoredHome::entry)
    }

    /// Keeps a home this phone just joined: its key first, then the entry.
    /// Joining a home that is already here replaces it (and its key). The
    /// first home becomes the active one; otherwise the active home stays.
    pub fn add(&self, joined: Joined) -> Result<HomeEntry, HomesError> {
        let Joined { home, key } = joined;
        self.keys.save(&home.hub, &key)?;
        drop(key);
        let hub = home.hub;
        let added = self.add_entry(home);
        if added.is_err() {
            // Not kept: no key without an entry.
            let _ = self.keys.remove(&hub);
        }
        added
    }

    /// The entry for a home whose key is saved already.
    fn add_entry(&self, home: Home) -> Result<HomeEntry, HomesError> {
        let stored = stored_home(home);
        let entry = stored.entry();
        self.change(|file| {
            if let Some(old) = file.homes.iter_mut().find(|h| h.hub == stored.hub) {
                *old = stored;
            } else {
                file.homes.push(stored);
            }
            if file.active.is_none() {
                file.active = Some(entry.home.hub);
            }
            Ok(())
        })?;
        Ok(entry)
    }

    /// Keeps this phone's new key for `hub` **before** the home is asked to
    /// accept it ([`client::prepare`](crate::client::prepare)), since the
    /// home lists a phone as soon as it accepts and the phone cannot
    /// withdraw: a key that cannot be kept then leaves nothing on the home.
    /// The key this phone had for `hub` (joining a home again) is kept in
    /// memory until [`Homes::add_kept`] or [`Homes::restore_key`].
    pub fn keep_key_first(&self, hub: &EndpointId, key: &SecretKey) -> Result<KeptKey, HomesError> {
        let previous = match self.keys.load(hub) {
            Ok(previous) => previous,
            // Unusable anyway: nothing to put back.
            Err(KeyStoreError::Damaged) => None,
            Err(err) => return Err(err.into()),
        };
        self.keys.save(hub, key)?;
        Ok(KeptKey {
            hub: *hub,
            previous,
        })
    }

    /// Joining did not go through: the key this phone had for that home is
    /// back, or the new one is gone.
    pub fn restore_key(&self, kept: KeptKey) -> Result<(), HomesError> {
        let KeptKey { hub, previous } = kept;
        match previous {
            Some(previous) => self.keys.save(&hub, &previous)?,
            None => self.keys.remove(&hub)?,
        }
        Ok(())
    }

    /// Keeps a home this phone just joined, whose key
    /// [`Homes::keep_key_first`] already kept. If the entry cannot be saved
    /// the key is put back as it was ([`Homes::restore_key`]); the home lists
    /// the phone by then, and only the home's side can remove it.
    pub fn add_kept(&self, joined: Joined, kept: KeptKey) -> Result<HomeEntry, HomesError> {
        let Joined { home, key } = joined;
        debug_assert_eq!(home.hub, kept.hub);
        drop(key);
        match self.add_entry(home) {
            Ok(entry) => Ok(entry),
            Err(err) => {
                let _ = self.restore_key(kept);
                Err(err)
            }
        }
    }

    /// Keeps this phone's new key for the home behind an invitation, under
    /// the invitation's door, when the person taps "Join" (before the
    /// claim; "Not now" keeps nothing). A door this phone has seen before
    /// is [`HomesError::AlreadyOpened`] (an invitation is answered once from
    /// a phone, never again after it is forgotten), and one whose id is the
    /// key of a home this phone has is [`HomesError::AlreadyHere`]: a link
    /// can never make this phone overwrite or forget a home's key. Keys of
    /// homes and of invitations share the keystore's names, so this is what
    /// keeps them apart.
    pub fn keep_invitation_key(
        &self,
        door: &EndpointId,
        key: &SecretKey,
    ) -> Result<(), HomesError> {
        let door = *door;
        let keys = &self.keys;
        self.change(|file| {
            if file.homes.iter().any(|home| home.hub == door) {
                return Err(HomesError::AlreadyHere);
            }
            if file.invitation_keys.contains(&door)
                || file.spent_invitations.contains(&door)
                || file.invitations.iter().any(|claim| claim.door() == door)
            {
                return Err(HomesError::AlreadyOpened);
            }
            // A key under that name that this file does not account for:
            // never overwritten.
            match keys.load(&door) {
                Ok(None) | Err(KeyStoreError::Damaged) => {}
                Ok(Some(_)) => return Err(HomesError::AlreadyOpened),
                Err(err) => return Err(err.into()),
            }
            file.invitation_keys.push(door);
            Ok(())
        })?;
        if let Err(err) = self.keys.save(&door, key) {
            let _ = self.change(|file| {
                file.invitation_keys.retain(|kept| *kept != door);
                Ok(())
            });
            return Err(err.into());
        }
        Ok(())
    }

    /// Whether a link with this door must not be looked at or answered
    /// from this phone: its key is kept, its claim waits, this phone is done
    /// with it, or it is the key of a home here. Asked before anything is
    /// sent for a link.
    pub fn opened_before(&self, door: &EndpointId) -> bool {
        let file = self.lock();
        file.homes.iter().any(|home| home.hub == *door)
            || file.invitation_keys.contains(door)
            || file.spent_invitations.contains(door)
            || file.invitations.iter().any(|claim| claim.door() == *door)
    }

    /// Lets go of the key kept for the invitation of `door` when nothing
    /// was claimed with it (the door was not reached after "Join"), so that
    /// the same link can be answered later: its door never got a value from
    /// this phone. A claim kept for it is [`HomesError::AlreadyOpened`] and
    /// nothing changes; only a key this file kept for an invitation is
    /// removed, never a home's.
    pub fn drop_unanswered(&self, door: &EndpointId) -> Result<(), HomesError> {
        let door = *door;
        let mut ours = false;
        self.change(|file| {
            if file.invitations.iter().any(|claim| claim.door() == door) {
                return Err(HomesError::AlreadyOpened);
            }
            ours = file.invitation_keys.contains(&door)
                && !file.homes.iter().any(|home| home.hub == door);
            file.invitation_keys.retain(|kept| *kept != door);
            Ok(())
        })?;
        if ours {
            self.keys.remove(&door)?;
        }
        Ok(())
    }

    /// Lets go of every key kept at a "Join" whose door was never reached
    /// (no answer kept for it): what a run that stopped there left (closed
    /// or killed meanwhile). Its door never got a value from this phone, so
    /// the link can be answered later. For the app's start, before any
    /// "Join"; never a home's key. How many were let go.
    pub fn drop_all_unanswered(&self) -> Result<usize, HomesError> {
        let unanswered = |file: &HomesFile| -> Vec<EndpointId> {
            file.invitation_keys
                .iter()
                .filter(|door| {
                    !file.invitations.iter().any(|claim| claim.door() == **door)
                        && !file.homes.iter().any(|home| home.hub == **door)
                })
                .copied()
                .collect()
        };
        // Nothing to let go (nearly always): the file is not written.
        if unanswered(&self.lock()).is_empty() {
            return Ok(0);
        }
        let mut dropped = Vec::new();
        self.change(|file| {
            dropped = unanswered(file);
            file.invitation_keys.retain(|door| !dropped.contains(door));
            Ok(())
        })?;
        for door in &dropped {
            self.keys.remove(door)?;
        }
        Ok(dropped.len())
    }

    /// This phone's key for the home behind the invitation of `door`.
    pub fn invitation_key(&self, door: &EndpointId) -> Result<SecretKey, HomesError> {
        if !self.lock().invitation_keys.contains(door) {
            return Err(HomesError::KeyMissing);
        }
        match self.keys.load(door) {
            Ok(Some(key)) => Ok(key),
            Ok(None) => Err(HomesError::KeyMissing),
            Err(err) => Err(err.into()),
        }
    }

    /// Keeps an invitation this phone is answering, before its value is
    /// sent (the `keep` of [`claim`](crate::client::invitation::claim)):
    /// only for a door whose key [`Homes::keep_invitation_key`] kept, and
    /// only once.
    pub fn keep_claim(&self, claim: &Claim) -> Result<(), HomesError> {
        let claim = claim.clone();
        self.change(|file| {
            if !file.invitation_keys.contains(&claim.door()) {
                return Err(HomesError::KeyMissing);
            }
            if file
                .invitations
                .iter()
                .any(|kept| kept.door() == claim.door())
            {
                return Err(HomesError::AlreadyOpened);
            }
            file.invitations.push(claim);
            Ok(())
        })
    }

    /// The invitations this phone answered and is waiting on.
    pub fn claims(&self) -> Vec<Claim> {
        self.lock().invitations.clone()
    }

    /// Forgets an invitation (not let in, ended, or someone else's) and
    /// this phone's key for it. Its door is remembered as spent, so the
    /// same link is never answered again from this phone. Only a key this
    /// file kept for an invitation is removed: never a home's.
    pub fn forget_invitation(&self, door: &EndpointId) -> Result<(), HomesError> {
        let door = *door;
        let mut ours = false;
        self.change(|file| {
            ours = file.invitation_keys.contains(&door)
                && !file.homes.iter().any(|home| home.hub == door);
            file.invitations.retain(|kept| kept.door() != door);
            file.invitation_keys.retain(|kept| *kept != door);
            spend(file, door);
            Ok(())
        })?;
        if ours {
            self.keys.remove(&door)?;
        }
        Ok(())
    }

    /// Keeps the home this phone was let into by the invitation of `door`:
    /// its key moves from the door's name to the home's, and the
    /// invitation is forgotten. **Never replaces a home**: one with the
    /// same key or the same opaque id is [`HomesError::AlreadyHere`], and
    /// nothing changes. **Never takes another invitation's name** either:
    /// the home's key is a name the door chooses, so one that this file
    /// keeps for an invitation, or that the keystore holds without this
    /// file accounting for it, is refused the same way.
    pub fn add_invited(&self, joined: Joined, door: &EndpointId) -> Result<HomeEntry, HomesError> {
        let Joined { home, key } = joined;
        let door = *door;
        let hub = home.hub;
        if hub == door {
            return Err(HomesError::AlreadyHere);
        }
        let keys = &self.keys;
        let mut added = None;
        let mut saved = false;
        // Checked, the key saved and the home kept in one step under the
        // file's locks, as `keep_invitation_key` reserves its names: no
        // invitation can take the name in between.
        let result = self.change(|file| {
            if file
                .homes
                .iter()
                .any(|kept| kept.hub == hub || kept.home_id == home.home_id)
                || taken_by_an_invitation(file, &hub)
                || !file.invitation_keys.contains(&door)
            {
                return Err(HomesError::AlreadyHere);
            }
            // A key under that name that this file does not account for:
            // never overwritten.
            match keys.load(&hub) {
                Ok(None) | Err(KeyStoreError::Damaged) => {}
                Ok(Some(_)) => return Err(HomesError::AlreadyHere),
                Err(err) => return Err(err.into()),
            }
            keys.save(&hub, &key)?;
            saved = true;
            let stored = stored_home(home);
            added = Some(stored.entry());
            file.homes.push(stored);
            if file.active.is_none() {
                file.active = Some(hub);
            }
            file.invitations.retain(|kept| kept.door() != door);
            file.invitation_keys.retain(|kept| *kept != door);
            spend(file, door);
            Ok(())
        });
        drop(key);
        match (result, added) {
            (Ok(()), Some(entry)) => {
                let _ = self.keys.remove(&door);
                Ok(entry)
            }
            (result, _) => {
                // Not kept: no key without an entry (only the one saved
                // here, under a name nobody else holds).
                if saved {
                    let _ = self.keys.remove(&hub);
                }
                Err(result.err().unwrap_or(HomesError::Damaged))
            }
        }
    }

    /// Names a home on this phone only, as typed (trimmed), or refuses the
    /// name: the rule for every name the household types (no invisible,
    /// text-reordering or control characters, at most
    /// [`MAX_HOME_NAME_CHARS`]). An empty name goes back to the home's own.
    pub fn rename(&self, hub: &EndpointId, name: &str) -> Result<(), HomesError> {
        let name = if name.trim().is_empty() {
            None
        } else {
            Some(vesta_core::typed_name(name, MAX_HOME_NAME_CHARS).ok_or(HomesError::InvalidName)?)
        };
        self.change(|file| {
            let home = file
                .homes
                .iter_mut()
                .find(|home| home.hub == *hub)
                .ok_or(HomesError::NotFound)?;
            home.name = name;
            Ok(())
        })
    }

    /// Keeps what ties this phone's check to the faces and fingers set up
    /// now, for `hub`, in place of the one before, which it answers (the
    /// app forgets what that one held, such as an Android key).
    pub fn set_tie(
        &self,
        hub: &EndpointId,
        tie: serde_json::Value,
    ) -> Result<Option<serde_json::Value>, HomesError> {
        let mut before = None;
        self.change(|file| {
            let home = file
                .homes
                .iter_mut()
                .find(|home| home.hub == *hub)
                .ok_or(HomesError::NotFound)?;
            before = home.tie.replace(tie);
            Ok(())
        })?;
        Ok(before)
    }

    /// Makes `hub` the active home, or none. Use
    /// [`PhoneProxy::switch_home`](crate::proxy::PhoneProxy::switch_home)
    /// while a proxy runs, so it follows.
    pub fn set_active(&self, hub: Option<&EndpointId>) -> Result<(), HomesError> {
        self.change(|file| {
            if let Some(hub) = hub
                && !file.homes.iter().any(|home| home.hub == *hub)
            {
                return Err(HomesError::NotFound);
            }
            file.active = hub.copied();
            Ok(())
        })
    }

    /// "Remove this home": deletes this phone's key for it, then its entry.
    /// If it was the active home, no home is active afterwards. Removing a
    /// home that is not here is fine.
    pub fn remove(&self, hub: &EndpointId) -> Result<(), HomesError> {
        // The secret first: if the list cannot be saved afterwards, what is
        // left is an entry without a key ("Add this phone again"), never a
        // key nobody can see.
        self.keys.remove(hub)?;
        self.change(|file| {
            file.homes.retain(|home| home.hub != *hub);
            if file.active == Some(*hub) {
                file.active = None;
            }
            Ok(())
        })
    }

    /// This phone's key for `hub`, to connect with.
    pub fn key(&self, hub: &EndpointId) -> Result<SecretKey, HomesError> {
        if self.get(hub).is_none() {
            return Err(HomesError::NotFound);
        }
        self.keys.load(hub)?.ok_or(HomesError::KeyMissing)
    }

    /// Remembers where the home answered, newest first. Only home-network
    /// addresses; nothing is written when nothing changed.
    pub fn remember_addrs(&self, hub: &EndpointId, seen: &[SocketAddr]) -> Result<(), HomesError> {
        let current = match self.get(hub) {
            Some(entry) => entry.home.addrs,
            None => return Err(HomesError::NotFound),
        };
        let merged = home_addrs(seen.iter().chain(current.iter()).copied());
        if merged == current {
            return Ok(());
        }
        self.change(|file| {
            let home = file
                .homes
                .iter_mut()
                .find(|home| home.hub == *hub)
                .ok_or(HomesError::NotFound)?;
            home.addrs = home_addrs(seen.iter().chain(home.addrs.iter()).copied());
            Ok(())
        })
    }

    /// Keeps the home-network addresses the home says it has now, after
    /// the one where it last answered (which stays first) and before the
    /// rest: told addresses can never push out the one that works.
    /// Nothing is written when nothing changed.
    pub fn learn_home_addrs(
        &self,
        hub: &EndpointId,
        told: &[SocketAddr],
    ) -> Result<(), HomesError> {
        let merge = |current: &[SocketAddr]| {
            home_addrs(
                current
                    .iter()
                    .take(1)
                    .chain(told)
                    .chain(current.iter().skip(1))
                    .copied(),
            )
        };
        let current = match self.get(hub) {
            Some(entry) => entry.home.addrs,
            None => return Err(HomesError::NotFound),
        };
        if merge(&current) == current {
            return Ok(());
        }
        self.change(|file| {
            let home = file
                .homes
                .iter_mut()
                .find(|home| home.hub == *hub)
                .ok_or(HomesError::NotFound)?;
            home.addrs = merge(&home.addrs);
            Ok(())
        })
    }

    /// The home's own name as it says it now: it may have been named or
    /// renamed after this phone joined. Cleaned like the name it sent then;
    /// one with nothing left to show is ignored. A name given on this phone
    /// still wins on screen. Nothing is written when nothing changed.
    pub fn learn_home_name(&self, hub: &EndpointId, home_name: &str) -> Result<(), HomesError> {
        let Some(home_name) = vesta_core::clean_name(home_name, MAX_HOME_NAME_CHARS) else {
            return Ok(());
        };
        match self.get(hub) {
            Some(entry) if entry.home.home_name == home_name => return Ok(()),
            Some(_) => {}
            None => return Err(HomesError::NotFound),
        }
        self.change(|file| {
            let home = file
                .homes
                .iter_mut()
                .find(|home| home.hub == *hub)
                .ok_or(HomesError::NotFound)?;
            home.home_name = home_name;
            Ok(())
        })
    }

    /// Where the home says it can be reached away from home now: its
    /// relays, the one it is on first (empty: not now). Nothing is written
    /// when nothing changed.
    pub fn learn_relays(&self, hub: &EndpointId, relays: RelayList) -> Result<(), HomesError> {
        match self.get(hub) {
            Some(entry) if entry.home.relays.as_ref() == Some(&relays) => return Ok(()),
            Some(_) => {}
            None => return Err(HomesError::NotFound),
        }
        self.change(|file| {
            let home = file
                .homes
                .iter_mut()
                .find(|home| home.hub == *hub)
                .ok_or(HomesError::NotFound)?;
            home.relays = Some(relays.to_strings());
            Ok(())
        })
    }

    /// Reads the file again under the lock, applies `apply`, writes it, and
    /// only then changes what this process sees.
    fn change(
        &self,
        apply: impl FnOnce(&mut HomesFile) -> Result<(), HomesError>,
    ) -> Result<(), HomesError> {
        let mut memory = self.lock();
        let _lock = lock_dir(&self.dir)?;
        let mut file = read(&self.dir)?;
        apply(&mut file)?;
        file.schema_version = HOMES_SCHEMA_VERSION;
        let bytes = serde_json::to_vec_pretty(&file).map_err(|_| HomesError::Damaged)?;
        crate::write_private(&self.dir.join(HOMES_FILE), &bytes).map_err(HomesError::Io)?;
        *memory = file;
        Ok(())
    }
}

/// A home just joined, as stored.
fn stored_home(home: Home) -> StoredHome {
    StoredHome {
        hub: home.hub,
        home_id: home.home_id,
        home_name: vesta_core::clean_name(&home.home_name, MAX_HOME_NAME_CHARS).unwrap_or_default(),
        name: None,
        role: home.role,
        expires_at: home.expires_at,
        addrs: home_addrs(home.addrs.iter().copied()),
        added_at: Timestamp::now(),
        lookup: home.lookup,
        relays: home.relays.map(|relays| relays.to_strings()),
        // A home joined (again) starts with no tie: "not tied yet".
        tie: None,
    }
}

/// Home-network addresses only, each once, at most [`MAX_CACHED_ADDRS`].
fn home_addrs(addrs: impl Iterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut out: Vec<SocketAddr> = Vec::new();
    for addr in addrs {
        if is_home_network(addr.ip()) && addr.port() != 0 && !out.contains(&addr) {
            out.push(addr);
        }
    }
    out.truncate(MAX_CACHED_ADDRS);
    out
}

fn read(dir: &Path) -> Result<HomesFile, HomesError> {
    let bytes = match std::fs::read(dir.join(HOMES_FILE)) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(HomesFile {
                schema_version: HOMES_SCHEMA_VERSION,
                ..HomesFile::default()
            });
        }
        Err(err) => return Err(HomesError::Io(err)),
    };
    #[derive(Deserialize)]
    struct Version {
        schema_version: u32,
    }
    let version: Version = serde_json::from_slice(&bytes).map_err(|_| HomesError::Damaged)?;
    if version.schema_version > HOMES_SCHEMA_VERSION {
        return Err(HomesError::NewerSchema {
            found: version.schema_version,
        });
    }
    let file: HomesFile = serde_json::from_slice(&bytes).map_err(|_| HomesError::Damaged)?;
    Ok(file)
}

/// Waits for the lock (changes are short); released when dropped.
fn lock_dir(dir: &Path) -> Result<std::fs::File, HomesError> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(dir.join(LOCK_FILE)).map_err(HomesError::Io)?;
    file.lock().map_err(HomesError::Io)?;
    Ok(file)
}

/// Temporary files left by a crash in the middle of a save.
fn sweep_temp_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let prefix = format!(".{HOMES_FILE}.");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(&prefix) && name.ends_with(".tmp") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    use super::*;
    use crate::client::FileKeyStore;

    fn temp_dir() -> PathBuf {
        let mut suffix = [0u8; 8];
        crate::os_random(&mut suffix).unwrap();
        let name: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
        std::env::temp_dir().join(format!("vesta-homes-{name}"))
    }

    fn open(dir: &Path) -> Homes {
        Homes::open(dir, FileKeyStore::new(dir.join("keys"))).unwrap()
    }

    fn joined(name: &str, role: PhoneRole) -> Joined {
        let hub = crate::new_secret_key().unwrap().public();
        Joined {
            home: Home {
                hub,
                home_id: format!("id-{name}"),
                home_name: name.to_owned(),
                role,
                expires_at: None,
                addrs: vec![
                    "192.168.1.20:4000".parse().unwrap(),
                    // Never kept: not a home-network address.
                    "203.0.113.7:4000".parse().unwrap(),
                ],
                lookup: Some(crate::lookup::LookupSecret::generate().unwrap()),
                relays: None,
            },
            key: crate::new_secret_key().unwrap(),
        }
    }

    #[test]
    fn homes_are_kept_with_their_keys_and_survive_a_restart() {
        let dir = temp_dir();
        let homes = open(&dir);
        assert!(homes.list().is_empty());
        assert!(homes.active().is_none());

        let first = joined("Home", PhoneRole::Member);
        let first_key = first.key.public();
        let first = homes.add(first).unwrap();
        assert_eq!(first.home.addrs, ["192.168.1.20:4000".parse().unwrap()]);
        let second = homes.add(joined("Beach house", PhoneRole::Guest)).unwrap();
        assert_eq!(
            homes.active().unwrap().home.hub,
            first.home.hub,
            "the first home becomes active, later ones do not"
        );
        assert_eq!(homes.key(&first.home.hub).unwrap().public(), first_key);

        assert!(matches!(
            homes.rename(&second.home.hub, "Beach\u{200B}"),
            Err(HomesError::InvalidName)
        ));
        homes.rename(&second.home.hub, "  Beach ").unwrap();
        assert_eq!(homes.get(&second.home.hub).unwrap().display_name(), "Beach");
        homes.set_active(Some(&second.home.hub)).unwrap();
        drop(homes);

        let homes = open(&dir);
        assert_eq!(homes.list().len(), 2);
        assert_eq!(homes.active().unwrap().home.hub, second.home.hub);
        assert_eq!(homes.active().unwrap().display_name(), "Beach");
        homes.rename(&second.home.hub, " ").unwrap();
        assert_eq!(
            homes.get(&second.home.hub).unwrap().display_name(),
            "Beach house",
            "an empty name goes back to the home's own"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for private in [dir.clone(), dir.join("keys")] {
                let mode = std::fs::metadata(&private).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o700, "{}", private.display());
            }
        }
        let raw = std::fs::read_to_string(dir.join(HOMES_FILE)).unwrap();
        assert!(raw.contains("\"schema_version\": 2"));
        assert!(!raw.contains("203.0.113.7"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(HOMES_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn removing_a_home_deletes_its_key_and_entry() {
        let dir = temp_dir();
        let homes = open(&dir);
        let home = homes.add(joined("Home", PhoneRole::Admin)).unwrap();
        let hub = home.home.hub;
        let keys = FileKeyStore::new(dir.join("keys"));
        assert!(keys.load(&hub).unwrap().is_some());

        homes.remove(&hub).unwrap();
        assert!(keys.load(&hub).unwrap().is_none(), "the key is gone");
        assert!(homes.get(&hub).is_none());
        assert!(homes.active().is_none(), "nothing is active any more");
        assert!(matches!(homes.key(&hub), Err(HomesError::NotFound)));
        homes.remove(&hub).unwrap();
        assert!(open(&dir).list().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_lost_key_means_adding_the_phone_again() {
        let dir = temp_dir();
        let homes = open(&dir);
        let home = homes.add(joined("Home", PhoneRole::Member)).unwrap();
        FileKeyStore::new(dir.join("keys"))
            .remove(&home.home.hub)
            .unwrap();
        let err = homes.key(&home.home.hub).unwrap_err();
        assert!(matches!(err, HomesError::KeyMissing));
        assert!(err.needs_adding_again());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_lookup_secret_is_kept_and_version_1_files_are_still_read() {
        let dir = temp_dir();
        let homes = open(&dir);
        let joined = joined("Home", PhoneRole::Member);
        let secret = joined.home.lookup.clone().unwrap();
        let hub = homes.add(joined).unwrap().home.hub;
        drop(homes);
        let homes = open(&dir);
        assert_eq!(homes.get(&hub).unwrap().home.lookup, Some(secret.clone()));
        let raw = std::fs::read_to_string(dir.join(HOMES_FILE)).unwrap();
        assert!(raw.contains(&URL_SAFE_NO_PAD.encode(secret.expose())));
        drop(homes);

        // A file from before homes carried a secret: read, and such a home
        // is simply never looked up.
        let old = format!(
            r#"{{"schema_version": 1, "active": "{hub}", "homes": [{{"hub": "{hub}",
            "home_id": "id", "home_name": "Home", "role": "member",
            "addrs": ["192.168.1.20:4000"], "added_at": "2026-01-01T00:00:00Z"}}]}}"#
        );
        std::fs::write(dir.join(HOMES_FILE), old).unwrap();
        let homes = open(&dir);
        assert_eq!(homes.get(&hub).unwrap().home.lookup, None);
        homes.rename(&hub, "Flat").unwrap();
        let raw = std::fs::read_to_string(dir.join(HOMES_FILE)).unwrap();
        assert!(raw.contains("\"schema_version\": 2"), "written back as 2");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The home's relays are kept, an entry from before has none (`None`:
    /// never told), and an older app of version 2 reads the file, since
    /// it ignores what it does not know.
    #[test]
    fn the_relays_are_an_optional_field_of_version_2() {
        let dir = temp_dir();
        let homes = open(&dir);
        let mut joined = joined("Home", PhoneRole::Member);
        let relays = RelayList::parse(["https://relay.example"]).unwrap();
        joined.home.relays = Some(relays.clone());
        let hub = homes.add(joined).unwrap().home.hub;
        drop(homes);
        let homes = open(&dir);
        assert_eq!(homes.get(&hub).unwrap().home.relays, Some(relays));
        homes.learn_relays(&hub, RelayList::default()).unwrap();
        assert_eq!(
            homes.get(&hub).unwrap().home.relays,
            Some(RelayList::default())
        );
        let raw = std::fs::read_to_string(dir.join(HOMES_FILE)).unwrap();
        assert!(raw.contains("\"schema_version\": 2"));
        assert!(raw.contains("\"relays\": []"));

        // How an older app of version 2 reads it: no field for relays.
        #[derive(Deserialize)]
        struct Older {
            schema_version: u32,
            homes: Vec<OlderHome>,
        }
        #[derive(Deserialize)]
        struct OlderHome {
            home_name: String,
        }
        let older: Older = serde_json::from_str(&raw).unwrap();
        assert_eq!(older.schema_version, 2);
        assert_eq!(older.homes[0].home_name, "Home");

        // An entry without the field: never told.
        let mut file: serde_json::Value = serde_json::from_str(&raw).unwrap();
        file["homes"][0].as_object_mut().unwrap().remove("relays");
        std::fs::write(dir.join(HOMES_FILE), file.to_string()).unwrap();
        drop(homes);
        assert_eq!(open(&dir).get(&hub).unwrap().home.relays, None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A key store whose writes fail while `fail` is set (an OS keystore
    /// that refuses: a locked device, a denied prompt).
    struct Flaky {
        files: FileKeyStore,
        fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl KeyStore for Flaky {
        fn save(&self, hub: &EndpointId, key: &SecretKey) -> Result<(), KeyStoreError> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(KeyStoreError::Io(std::io::Error::other("refused")));
            }
            self.files.save(hub, key)
        }
        fn load(&self, hub: &EndpointId) -> Result<Option<SecretKey>, KeyStoreError> {
            self.files.load(hub)
        }
        fn remove(&self, hub: &EndpointId) -> Result<(), KeyStoreError> {
            self.files.remove(hub)
        }
    }

    #[test]
    fn the_key_is_kept_before_the_home_is_asked() {
        let dir = temp_dir();
        let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let homes = Homes::open(
            &dir,
            Flaky {
                files: FileKeyStore::new(dir.join("keys")),
                fail: fail.clone(),
            },
        )
        .unwrap();

        // A key the keystore refuses: refused before anything else happens.
        let first = joined("Home", PhoneRole::Member);
        fail.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(matches!(
            homes.keep_key_first(&first.home.hub, &first.key),
            Err(HomesError::Key(KeyStoreError::Io(_)))
        ));
        fail.store(false, std::sync::atomic::Ordering::SeqCst);

        // Kept, then the home accepted: the entry follows, the key stays.
        let hub = first.home.hub;
        let key = first.key.public();
        let kept = homes.keep_key_first(&hub, &first.key).unwrap();
        assert_eq!(homes.keys.load(&hub).unwrap().unwrap().public(), key);
        let entry = homes.add_kept(first, kept).unwrap();
        assert_eq!(entry.home.hub, hub);
        assert_eq!(homes.key(&hub).unwrap().public(), key);

        // Joining the same home again, and the home said no: the key that
        // works is back, and the home stays as it was.
        let again = crate::new_secret_key().unwrap();
        let kept = homes.keep_key_first(&hub, &again).unwrap();
        assert_eq!(
            homes.keys.load(&hub).unwrap().unwrap().public(),
            again.public()
        );
        homes.restore_key(kept).unwrap();
        assert_eq!(homes.key(&hub).unwrap().public(), key);

        // A home this phone never had, and the home said no: no key left.
        let other = joined("Other", PhoneRole::Guest);
        let kept = homes.keep_key_first(&other.home.hub, &other.key).unwrap();
        homes.restore_key(kept).unwrap();
        assert!(homes.keys.load(&other.home.hub).unwrap().is_none());

        // Accepted, but the list cannot be saved: the key goes back as it
        // was, so nothing is left half kept on this phone.
        let third = joined("Third", PhoneRole::Member);
        let third_hub = third.home.hub;
        let kept = homes.keep_key_first(&third_hub, &third.key).unwrap();
        std::fs::write(dir.join(HOMES_FILE), b"{ damaged").unwrap();
        assert!(matches!(
            homes.add_kept(third, kept),
            Err(HomesError::Damaged)
        ));
        assert!(homes.keys.load(&third_hub).unwrap().is_none());
        assert!(homes.get(&third_hub).is_none());
        // What is kept in memory never shows the key that was replaced.
        let kept = homes.keep_key_first(&hub, &again).unwrap();
        assert!(format!("{kept:?}").contains("<redacted>"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn joining_again_replaces_the_home() {
        let dir = temp_dir();
        let homes = open(&dir);
        let mut again = joined("Home", PhoneRole::Guest);
        let hub = again.home.hub;
        homes.add(again).unwrap();
        again = joined("Home, renamed", PhoneRole::Member);
        again.home.hub = hub;
        let new_key = again.key.public();
        homes.add(again).unwrap();
        assert_eq!(homes.list().len(), 1);
        assert_eq!(homes.get(&hub).unwrap().home.role, PhoneRole::Member);
        assert_eq!(homes.key(&hub).unwrap().public(), new_key);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A home's tie is kept with it across a restart, answered back when a
    /// new one replaces it, and gone when the phone joins the home again.
    #[test]
    fn a_tie_goes_with_its_home() {
        let dir = temp_dir();
        let homes = open(&dir);
        let mut first = joined("Home", PhoneRole::Member);
        let hub = first.home.hub;
        homes.add(first).unwrap();
        assert_eq!(homes.get(&hub).unwrap().tie, None);
        let tie = serde_json::json!({ "kind": "ios_state", "state_hash": "AAEC" });
        assert_eq!(homes.set_tie(&hub, tie.clone()).unwrap(), None);
        drop(homes);

        let homes = open(&dir);
        assert_eq!(homes.get(&hub).unwrap().tie, Some(tie.clone()));
        let next = serde_json::json!({ "kind": "ios_state", "state_hash": "AwQF" });
        assert_eq!(homes.set_tie(&hub, next).unwrap(), Some(tie));
        let elsewhere = crate::new_secret_key().unwrap().public();
        assert!(matches!(
            homes.set_tie(&elsewhere, serde_json::json!({})),
            Err(HomesError::NotFound)
        ));

        first = joined("Home", PhoneRole::Member);
        first.home.hub = hub;
        homes.add(first).unwrap();
        assert_eq!(
            homes.get(&hub).unwrap().tie,
            None,
            "joined again: not tied yet"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn two_programs_on_one_folder_keep_each_others_changes() {
        let dir = temp_dir();
        let a = open(&dir);
        let b = open(&dir);
        let one = a.add(joined("One", PhoneRole::Member)).unwrap();
        let two = b.add(joined("Two", PhoneRole::Member)).unwrap();
        let reopened = open(&dir);
        let hubs: Vec<EndpointId> = reopened.list().iter().map(|e| e.home.hub).collect();
        assert_eq!(hubs, [one.home.hub, two.home.hub]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn addresses_are_remembered_newest_first() {
        let dir = temp_dir();
        let homes = open(&dir);
        let home = homes.add(joined("Home", PhoneRole::Member)).unwrap();
        let hub = home.home.hub;
        let moved: SocketAddr = "192.168.1.21:4000".parse().unwrap();
        homes
            .remember_addrs(&hub, &[moved, "198.51.100.1:1".parse().unwrap()])
            .unwrap();
        assert_eq!(
            homes.get(&hub).unwrap().home.addrs,
            [moved, "192.168.1.20:4000".parse().unwrap()]
        );
        let many: Vec<SocketAddr> = (1..20)
            .map(|i| format!("10.0.0.{i}:4000").parse().unwrap())
            .collect();
        homes.remember_addrs(&hub, &many).unwrap();
        assert_eq!(homes.get(&hub).unwrap().home.addrs.len(), MAX_CACHED_ADDRS);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// What the home says it has now goes after where it last answered,
    /// never before it, and the cache stays as long as a code at most.
    #[test]
    fn told_addresses_never_push_out_the_one_that_works() {
        let dir = temp_dir();
        let homes = open(&dir);
        let home = homes.add(joined("Home", PhoneRole::Member)).unwrap();
        let hub = home.home.hub;
        let works: SocketAddr = "192.168.1.20:4000".parse().unwrap();
        let older: SocketAddr = "192.168.1.30:4000".parse().unwrap();
        homes.remember_addrs(&hub, &[works, older]).unwrap();
        let told: Vec<SocketAddr> = (1..20)
            .map(|i| format!("172.17.0.{i}:4000").parse().unwrap())
            .collect();
        homes.learn_home_addrs(&hub, &told).unwrap();
        let kept = homes.get(&hub).unwrap().home.addrs;
        assert_eq!(kept[0], works);
        assert_eq!(kept[1], told[0]);
        assert_eq!(kept.len(), MAX_CACHED_ADDRS);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_damaged_or_newer_file_is_never_replaced() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(HOMES_FILE), b"{ not json").unwrap();
        let err = Homes::open(&dir, FileKeyStore::new(dir.join("keys"))).unwrap_err();
        assert!(matches!(err, HomesError::Damaged));
        std::fs::write(
            dir.join(HOMES_FILE),
            br#"{"schema_version": 3, "homes": [], "something_new": true}"#,
        )
        .unwrap();
        let err = Homes::open(&dir, FileKeyStore::new(dir.join("keys"))).unwrap_err();
        assert!(matches!(err, HomesError::NewerSchema { found: 3 }));
        assert!(
            std::fs::read_to_string(dir.join(HOMES_FILE))
                .unwrap()
                .contains("something_new")
        );

        // A crash in the middle of a save leaves a temporary file behind.
        std::fs::remove_file(dir.join(HOMES_FILE)).unwrap();
        let leftover = dir.join(".homes.json.0011223344556677.tmp");
        std::fs::write(&leftover, b"half").unwrap();
        open(&dir);
        assert!(!leftover.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_home_s_name_is_learnt_and_a_name_given_here_still_wins() {
        let dir = temp_dir();
        let homes = open(&dir);
        let home = homes.add(joined("Home", PhoneRole::Member)).unwrap();
        let hub = home.home.hub;

        homes
            .learn_home_name(&hub, "  Casa de\u{200B} prueba ")
            .unwrap();
        assert_eq!(homes.get(&hub).unwrap().home.home_name, "Casa de prueba");
        assert_eq!(
            open(&dir).get(&hub).unwrap().display_name(),
            "Casa de prueba"
        );

        // Nothing to show: the phone keeps what it has.
        homes.learn_home_name(&hub, " \u{200B} ").unwrap();
        assert_eq!(homes.get(&hub).unwrap().home.home_name, "Casa de prueba");

        // The same name again writes nothing.
        let written = std::fs::metadata(dir.join(HOMES_FILE))
            .unwrap()
            .modified()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        homes.learn_home_name(&hub, "Casa de prueba").unwrap();
        let after = std::fs::metadata(dir.join(HOMES_FILE))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(written, after);

        homes.rename(&hub, "Mi casa").unwrap();
        homes.learn_home_name(&hub, "Casa de la playa").unwrap();
        let entry = homes.get(&hub).unwrap();
        assert_eq!(entry.home.home_name, "Casa de la playa");
        assert_eq!(entry.display_name(), "Mi casa");

        homes.remove(&hub).unwrap();
        assert!(matches!(
            homes.learn_home_name(&hub, "Casa"),
            Err(HomesError::NotFound)
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
