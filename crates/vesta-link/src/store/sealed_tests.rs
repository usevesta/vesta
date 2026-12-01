//! The home's key sealed by the keystore (`load_or_create_sealed_identity`):
//! a new home, the move of a plain key left by an earlier version at every
//! point the process can be killed, and every key that cannot be opened.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::*;

/// Stands in for the Android Keystore's key: "seals" with a pad and a
/// check byte, so a changed file or another keystore's opens nothing. Each
/// failure the real one can give is a switch.
struct FakeKeystore {
    pad: u8,
    state: Mutex<Faults>,
}

#[derive(Default, Clone, Copy)]
struct Faults {
    /// The key that sealed is gone: nothing opens (`Damaged`).
    gone: bool,
    /// The keystore does not answer right now (`Io`), when opening.
    busy_open: bool,
    /// The keystore refuses to seal right now (`Io`).
    busy_seal: bool,
    /// Seals into something that opens to another key.
    wrong_seal: bool,
}

impl FakeKeystore {
    fn new(pad: u8) -> Self {
        Self {
            pad,
            state: Mutex::new(Faults::default()),
        }
    }

    fn set(&self, faults: Faults) {
        *self.state.lock().unwrap() = faults;
    }

    fn faults(&self) -> Faults {
        *self.state.lock().unwrap()
    }
}

impl KeySealer for FakeKeystore {
    fn seal(&self, key: &[u8; 32]) -> Result<Vec<u8>, KeyStoreError> {
        let faults = self.faults();
        if faults.busy_seal {
            return Err(KeyStoreError::Io(std::io::Error::other("busy")));
        }
        let mut sealed: Vec<u8> = key.iter().map(|b| b ^ self.pad).collect();
        if faults.wrong_seal {
            sealed[0] ^= 1;
        }
        sealed.push(self.pad);
        Ok(sealed)
    }

    fn open(&self, sealed: &[u8]) -> Result<[u8; 32], KeyStoreError> {
        let faults = self.faults();
        if faults.busy_open {
            return Err(KeyStoreError::Io(std::io::Error::other("busy")));
        }
        if faults.gone {
            return Err(KeyStoreError::Damaged);
        }
        match sealed.split_last() {
            Some((check, body)) if *check == self.pad && body.len() == 32 => {
                let mut key = [0u8; 32];
                for (out, b) in key.iter_mut().zip(body) {
                    *out = b ^ self.pad;
                }
                Ok(key)
            }
            _ => Err(KeyStoreError::Damaged),
        }
    }
}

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

/// A home folder as an earlier version left it: the key in the clear.
fn old_layout(dir: &Path) -> SecretKey {
    load_or_create_identity(dir).unwrap()
}

fn sealed(dir: &Path) -> PathBuf {
    dir.join(IDENTITY_SEALED_FILE)
}

fn plain(dir: &Path) -> PathBuf {
    dir.join(IDENTITY_FILE)
}

/// Every file in the folder with its bytes: what "nothing changed" means.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(e.path()).unwrap(),
            )
        })
        .collect()
}

/// The key a start would get now, if any: the sealed copy if it opens,
/// else the plain one. The invariant of every step of the move is that
/// this is always the home's key.
fn readable_key(dir: &Path, keystore: &FakeKeystore) -> Option<EndpointId> {
    let from_sealed = std::fs::read(sealed(dir))
        .ok()
        .and_then(|bytes| keystore.open(&bytes).ok())
        .map(|bytes| SecretKey::from_bytes(&bytes).public());
    from_sealed.or_else(|| {
        std::fs::read(plain(dir)).ok().and_then(|bytes| {
            let bytes: [u8; 32] = bytes.as_slice().try_into().ok()?;
            Some(SecretKey::from_bytes(&bytes).public())
        })
    })
}

#[test]
fn a_new_home_gets_a_sealed_key_and_never_a_plain_one() {
    let dir = temp_dir("sealed-new");
    let keystore = FakeKeystore::new(0x5a);
    let key = load_or_create_sealed_identity(&dir, &keystore).unwrap();

    assert!(!plain(&dir).exists());
    let on_disk = std::fs::read(sealed(&dir)).unwrap();
    assert!(!on_disk.windows(32).any(|w| w == key.to_bytes()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(sealed(&dir))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // The next start opens the same key.
    let again = load_or_create_sealed_identity(&dir, &keystore).unwrap();
    assert_eq!(again.public(), key.public());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_home_from_an_earlier_version_keeps_its_key_and_loses_the_plain_copy() {
    let dir = temp_dir("sealed-move");
    let old = old_layout(&dir);
    let keystore = FakeKeystore::new(0x5a);

    let key = load_or_create_sealed_identity(&dir, &keystore).unwrap();
    assert_eq!(key.public(), old.public());
    assert!(!plain(&dir).exists(), "the plain copy is gone once sealed");
    assert!(sealed(&dir).exists());
    // And again, from the sealed copy alone.
    let again = load_or_create_sealed_identity(&dir, &keystore).unwrap();
    assert_eq!(again.public(), old.public());
    std::fs::remove_dir_all(dir).unwrap();
}

/// Killed after the sealed copy was written, before it was proved or the
/// plain one removed: both are there. The next start proves the sealed one
/// and removes the plain one.
#[test]
fn killed_after_writing_the_sealed_copy() {
    let dir = temp_dir("sealed-kill-written");
    let old = old_layout(&dir);
    let keystore = FakeKeystore::new(0x5a);
    let mut bytes = old.to_bytes();
    crate::write_private(&sealed(&dir), &keystore.seal(&bytes).unwrap()).unwrap();
    bytes.fill(0);
    assert_eq!(readable_key(&dir, &keystore), Some(old.public()));

    let key = load_or_create_sealed_identity(&dir, &keystore).unwrap();
    assert_eq!(key.public(), old.public());
    assert!(!plain(&dir).exists());
    std::fs::remove_dir_all(dir).unwrap();
}

/// Killed while the sealed copy was being written: only its temporary
/// file is there, never a half file under its name. The plain key is
/// untouched, the next start moves it again, and the leftover is swept.
#[test]
fn killed_while_writing_the_sealed_copy() {
    let dir = temp_dir("sealed-kill-writing");
    let old = old_layout(&dir);
    let keystore = FakeKeystore::new(0x5a);
    let leftover = dir.join(format!(".{IDENTITY_SEALED_FILE}.0011223344556677.tmp"));
    std::fs::write(&leftover, b"half").unwrap();
    assert_eq!(readable_key(&dir, &keystore), Some(old.public()));

    let key = load_or_create_sealed_identity(&dir, &keystore).unwrap();
    assert_eq!(key.public(), old.public());
    assert!(!plain(&dir).exists());
    // The list of phones, opened next by the link, sweeps it.
    drop(PhoneStore::open(&dir).unwrap());
    assert!(!leftover.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

/// Killed after the plain copy was removed: the sealed one is all there
/// is, and it opens.
#[test]
fn killed_after_removing_the_plain_copy() {
    let dir = temp_dir("sealed-kill-done");
    let old = old_layout(&dir);
    let keystore = FakeKeystore::new(0x5a);
    load_or_create_sealed_identity(&dir, &keystore).unwrap();
    assert!(!plain(&dir).exists());
    let key = load_or_create_sealed_identity(&dir, &keystore).unwrap();
    assert_eq!(key.public(), old.public());
    std::fs::remove_dir_all(dir).unwrap();
}

/// Each step of the move, interrupted where the keystore can fail, leaves
/// the home's key readable; a later start with a working keystore ends
/// the move.
#[test]
fn every_interrupted_move_leaves_the_key_readable_and_ends_later() {
    let cases = [
        // Refused to seal: nothing written.
        Faults {
            busy_seal: true,
            ..Faults::default()
        },
        // Sealed and written, then could not open it to prove it.
        Faults {
            busy_open: true,
            ..Faults::default()
        },
        // Sealed into something that opens to another key: removed.
        Faults {
            wrong_seal: true,
            ..Faults::default()
        },
    ];
    for faults in cases {
        let dir = temp_dir("sealed-interrupted");
        let old = old_layout(&dir);
        let keystore = FakeKeystore::new(0x5a);
        keystore.set(faults);

        // This run uses the plain key and keeps it.
        let key = load_or_create_sealed_identity(&dir, &keystore).unwrap();
        assert_eq!(key.public(), old.public());
        assert!(plain(&dir).exists(), "the plain key stays until sealed");
        keystore.set(Faults::default());
        assert_eq!(readable_key(&dir, &keystore), Some(old.public()));

        let key = load_or_create_sealed_identity(&dir, &keystore).unwrap();
        assert_eq!(key.public(), old.public());
        assert!(!plain(&dir).exists());
        assert!(sealed(&dir).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// A sealed copy that does not open while the plain key is still there
/// (written by a run that was killed, then the keystore's key changed) is
/// made again from the plain key.
#[test]
fn a_sealed_copy_that_does_not_open_is_made_again_from_the_plain_key() {
    let dir = temp_dir("sealed-reseal");
    let old = old_layout(&dir);
    let other = FakeKeystore::new(0x33);
    let mut bytes = old.to_bytes();
    crate::write_private(&sealed(&dir), &other.seal(&bytes).unwrap()).unwrap();
    bytes.fill(0);

    // Written before the sealed copy whenever one is made.
    crate::write_private(&dir.join(IDENTITY_PUBLIC_FILE), old.public().as_bytes()).unwrap();

    let keystore = FakeKeystore::new(0x5a);
    let key = load_or_create_sealed_identity(&dir, &keystore).unwrap();
    assert_eq!(key.public(), old.public());
    assert!(!plain(&dir).exists());
    assert_eq!(readable_key(&dir, &keystore), Some(old.public()));
    std::fs::remove_dir_all(dir).unwrap();
}

/// A sealed key that does not open, beside a plain key that is *not* the
/// home's (an older version made a new one): the plain key is neither used
/// nor sealed, and nothing is overwritten. Without the public half kept
/// beside the sealed key nothing can tell, so the answer is the same.
#[test]
fn a_plain_key_that_is_not_the_homes_never_replaces_the_sealed_one() {
    for keep_public in [true, false] {
        let dir = temp_dir("sealed-not-the-homes");
        let keystore = FakeKeystore::new(0x5a);
        let home = load_or_create_sealed_identity(&dir, &keystore).unwrap();
        if !keep_public {
            std::fs::remove_file(dir.join(IDENTITY_PUBLIC_FILE)).unwrap();
        }
        let stranger = crate::new_secret_key().unwrap();
        crate::write_private(&plain(&dir), &stranger.to_bytes()).unwrap();
        let before = snapshot(&dir);

        keystore.set(Faults {
            gone: true,
            ..Faults::default()
        });
        assert!(matches!(
            load_or_create_sealed_identity(&dir, &keystore),
            Err(StoreError::SealedKeyGone)
        ));
        keystore.set(Faults {
            busy_open: true,
            ..Faults::default()
        });
        assert!(matches!(
            load_or_create_sealed_identity(&dir, &keystore),
            Err(StoreError::Io { .. })
        ));
        assert_eq!(snapshot(&dir), before);
        // Once the keystore answers again, it is the same home.
        keystore.set(Faults::default());
        assert_eq!(
            load_or_create_sealed_identity(&dir, &keystore)
                .unwrap()
                .public(),
            home.public()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// The keystore does not answer, and the plain key still there is the
/// home's own: this run uses it, and nothing is lost.
#[test]
fn a_keystore_that_does_not_answer_leaves_the_homes_own_plain_key_in_use() {
    let dir = temp_dir("sealed-busy-plain");
    let old = old_layout(&dir);
    let keystore = FakeKeystore::new(0x5a);
    keystore.set(Faults {
        busy_open: true,
        ..Faults::default()
    });
    // The move ran (public half and sealed copy written), could not prove it.
    assert_eq!(
        load_or_create_sealed_identity(&dir, &keystore)
            .unwrap()
            .public(),
        old.public()
    );
    assert!(plain(&dir).exists());
    // Again, still not answering: the plain key is provably the home's.
    assert_eq!(
        load_or_create_sealed_identity(&dir, &keystore)
            .unwrap()
            .public(),
        old.public()
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// The path without a keystore (`vesta-hubd`, an older app) never makes a
/// new key over a sealed home, nor over one that lists phones.
#[test]
fn the_plain_path_never_makes_a_new_key_over_an_old_home() {
    let dir = temp_dir("plain-over-sealed");
    load_or_create_sealed_identity(&dir, &FakeKeystore::new(0x5a)).unwrap();
    let before = snapshot(&dir);
    assert!(matches!(
        load_or_create_identity(&dir),
        Err(StoreError::SealedKeyGone)
    ));
    assert_eq!(snapshot(&dir), before);

    let phones = temp_dir("plain-over-phones");
    std::fs::write(
        phones.join(CLIENTS_FILE),
        br#"{"schema_version":1,"home_id":"home","phones":[]}"#,
    )
    .unwrap();
    assert!(matches!(
        load_or_create_identity(&phones),
        Err(StoreError::IdentityMissing)
    ));
    assert!(!plain(&phones).exists());
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(phones).unwrap();
}

/// The keystore's key is gone (data restored without it, a reset keystore)
/// and there is no plain key: never a new home over the old one. The
/// folder is left exactly as it was.
#[test]
fn a_sealed_key_that_will_never_open_is_reported_and_nothing_replaced() {
    let dir = temp_dir("sealed-gone");
    let keystore = FakeKeystore::new(0x5a);
    load_or_create_sealed_identity(&dir, &keystore).unwrap();
    drop(PhoneStore::open(&dir).unwrap());
    let before = snapshot(&dir);

    keystore.set(Faults {
        gone: true,
        ..Faults::default()
    });
    assert!(matches!(
        load_or_create_sealed_identity(&dir, &keystore),
        Err(StoreError::SealedKeyGone)
    ));
    // Another keystore altogether (the folder copied elsewhere) too.
    let elsewhere = FakeKeystore::new(0x33);
    assert!(matches!(
        load_or_create_sealed_identity(&dir, &elsewhere),
        Err(StoreError::SealedKeyGone)
    ));
    // A changed file, or one far too large, too.
    std::fs::write(sealed(&dir), b"changed").unwrap();
    assert!(matches!(
        load_or_create_sealed_identity(&dir, &FakeKeystore::new(0x5a)),
        Err(StoreError::SealedKeyGone)
    ));
    std::fs::write(sealed(&dir), vec![0u8; 8192]).unwrap();
    assert!(matches!(
        load_or_create_sealed_identity(&dir, &FakeKeystore::new(0x5a)),
        Err(StoreError::SealedKeyGone)
    ));
    std::fs::write(sealed(&dir), &before[IDENTITY_SEALED_FILE]).unwrap();
    assert_eq!(snapshot(&dir), before);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The keystore does not answer right now: an error that may pass, not a
/// lost key, and nothing changes.
#[test]
fn a_keystore_that_does_not_answer_is_not_a_lost_key() {
    let dir = temp_dir("sealed-busy");
    let keystore = FakeKeystore::new(0x5a);
    let key = load_or_create_sealed_identity(&dir, &keystore).unwrap();
    let before = snapshot(&dir);
    keystore.set(Faults {
        busy_open: true,
        ..Faults::default()
    });
    assert!(matches!(
        load_or_create_sealed_identity(&dir, &keystore),
        Err(StoreError::Io { .. })
    ));
    assert_eq!(snapshot(&dir), before);
    keystore.set(Faults::default());
    assert_eq!(
        load_or_create_sealed_identity(&dir, &keystore)
            .unwrap()
            .public(),
        key.public()
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// No key at all, sealed or plain, in a folder that lists phones: the
/// home's key was lost. Nothing is made in its place.
#[test]
fn no_key_in_a_folder_that_lists_phones_is_not_a_new_home() {
    let dir = temp_dir("sealed-missing");
    // A list of phones is written once the home has had one.
    std::fs::write(
        dir.join(CLIENTS_FILE),
        br#"{"schema_version":1,"home_id":"home","phones":[]}"#,
    )
    .unwrap();
    let before = snapshot(&dir);
    assert!(matches!(
        load_or_create_sealed_identity(&dir, &FakeKeystore::new(0x5a)),
        Err(StoreError::IdentityMissing)
    ));
    assert_eq!(snapshot(&dir), before);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A new home whose keystore refuses to seal gets no key in the clear: the
/// link does not start this time and tries again at the next start.
#[test]
fn a_new_home_is_never_given_a_plain_key() {
    let dir = temp_dir("sealed-refused");
    let keystore = FakeKeystore::new(0x5a);
    keystore.set(Faults {
        busy_seal: true,
        ..Faults::default()
    });
    assert!(load_or_create_sealed_identity(&dir, &keystore).is_err());
    assert!(!plain(&dir).exists());
    assert!(!sealed(&dir).exists());
    std::fs::remove_dir_all(dir).unwrap();
}

/// A damaged plain file (not 32 bytes): beside a good sealed key it is
/// removed; alone it is an error, as before.
#[test]
fn a_damaged_plain_file_is_removed_beside_a_sealed_key_and_an_error_alone() {
    let dir = temp_dir("sealed-damaged-plain");
    let keystore = FakeKeystore::new(0x5a);
    let key = load_or_create_sealed_identity(&dir, &keystore).unwrap();
    std::fs::write(plain(&dir), b"short").unwrap();
    assert_eq!(
        load_or_create_sealed_identity(&dir, &keystore)
            .unwrap()
            .public(),
        key.public()
    );
    assert!(!plain(&dir).exists());

    let alone = temp_dir("sealed-damaged-alone");
    std::fs::write(plain(&alone), b"short").unwrap();
    assert!(matches!(
        load_or_create_sealed_identity(&alone, &keystore),
        Err(StoreError::Damaged {
            file: IDENTITY_FILE
        })
    ));
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(alone).unwrap();
}

/// A plain file holding a different key from the sealed one was put there
/// by someone else: the sealed key is the home's, the other is not used and
/// not deleted.
#[test]
fn a_different_plain_key_is_neither_used_nor_deleted() {
    let dir = temp_dir("sealed-different");
    let keystore = FakeKeystore::new(0x5a);
    let key = load_or_create_sealed_identity(&dir, &keystore).unwrap();
    let stranger = crate::new_secret_key().unwrap();
    crate::write_private(&plain(&dir), &stranger.to_bytes()).unwrap();
    assert_eq!(
        load_or_create_sealed_identity(&dir, &keystore)
            .unwrap()
            .public(),
        key.public()
    );
    assert!(plain(&dir).exists());
    std::fs::remove_dir_all(dir).unwrap();
}
