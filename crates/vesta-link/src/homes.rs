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
//! - The phone's private key for each home goes to a [`KeyStore`], never to
//!   this file: the OS keystore where the app has one (see
//!   [`SealedFileKeyStore`](crate::client::SealedFileKeyStore) and the
//!   app's own stores), a `0600` file per home
//!   ([`FileKeyStore`](crate::client::FileKeyStore)) where it has none.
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
}

impl HomesError {
    /// The only way forward is to add this phone to that home again.
    pub fn needs_adding_again(&self) -> bool {
        matches!(self, Self::KeyMissing | Self::Key(KeyStoreError::Damaged))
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
            },
            name: self.name.clone(),
            added_at: self.added_at,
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
        let now = Timestamp::now();
        let stored = StoredHome {
            hub: home.hub,
            home_id: home.home_id,
            home_name: vesta_core::clean_name(&home.home_name, MAX_HOME_NAME_CHARS)
                .unwrap_or_default(),
            name: None,
            role: home.role,
            expires_at: home.expires_at,
            addrs: home_addrs(home.addrs.iter().copied()),
            added_at: now,
            lookup: home.lookup,
        };
        let entry = stored.entry();
        let saved = self.change(|file| {
            if let Some(old) = file.homes.iter_mut().find(|h| h.hub == stored.hub) {
                *old = stored;
            } else {
                file.homes.push(stored);
            }
            if file.active.is_none() {
                file.active = Some(entry.home.hub);
            }
            Ok(())
        });
        if let Err(err) = saved {
            // Not kept: no key without an entry.
            let _ = self.keys.remove(&entry.home.hub);
            return Err(err);
        }
        Ok(entry)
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
