//! The home's fabric (`matter.md`, sections 2 and 6): made once, the first
//! time it is needed, and kept in the home's folder under `matter/`.
//!
//! - `fabric.json` holds what is not secret: the fabric's and the Hub's ids,
//!   the root and intermediate certificates, the Hub's operational
//!   certificate, and the next node id to give a device. It is written last
//!   when the fabric is made, so a fabric exists once that file does.
//! - `icac.<ext>`, `node.<ext>`, `ipk.<ext>`: the intermediate's signing key
//!   (which signs every device's certificate), the Hub's operational key and
//!   the fabric's identity protection key, each sealed by the
//!   [`SecretSealer`] (`sealed` on the Android wall tablet, `key` files
//!   elsewhere).
//!
//! The root's own signing key is dropped as soon as the intermediate is
//! signed: nothing needs it afterwards.
//!
//! A fabric whose secrets cannot be opened is never replaced by a new one:
//! the devices added to it would all have to be added again, which only the
//! household decides.
//!
//! The Hub's certificate carries the CASE Authenticated Tag of the home's
//! panels ([`PANELS_CAT`]), so that a panel moved to new hardware with the
//! same fabric is the same administrator (`matter.md`, "Backup, and moving
//! to a new wall panel").

use std::fmt;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rs_matter::cert::MAX_CERT_TLV_AND_ASN1_LEN;
use rs_matter::cert::r#gen::VALID_FOREVER;
use rs_matter::crypto::{
    CanonAeadKey, CanonPkcSecretKey, Crypto, Rng as _, SecretKey as _, SigningSecretKey as _,
};
use rs_matter::onboard::cac::{IcacGenerator, RcacGenerator};
use rs_matter::onboard::noc::NocGenerator;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::seal::{SealError, SecretSealer};

/// The folder in the home's folder.
pub const FOLDER: &str = "matter";
/// What is not secret about the fabric.
pub const FABRIC_FILE: &str = "fabric.json";
const SCHEMA_VERSION: u32 = 1;

/// The CASE Authenticated Tag every panel of the home carries: identifier
/// `0x5645` ("VE"), version 1.
pub const PANELS_CAT: u32 = 0x5645_0001;

/// The CSA's test vendor id, until the project has one of its own
/// (`matter.md`, decision D7). Other apps may show the Hub as an unknown app.
pub const VENDOR_ID: u16 = 0xFFF1;

/// The first node id given to a device; the Hub's own is random.
const FIRST_DEVICE_NODE_ID: u64 = 0x10;

/// Why the fabric cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum FabricError {
    #[error(transparent)]
    Seal(#[from] SealError),
    /// `fabric.json` names keys that are not there: lost, never a new fabric.
    #[error("a key of the home's fabric is missing ({0})")]
    KeyMissing(&'static str),
    #[error("{FABRIC_FILE} is damaged")]
    Damaged,
    #[error("{FABRIC_FILE} was written by a newer version (schema {0})")]
    Newer(u32),
    #[error("could not read or write the home's fabric: {0}")]
    Io(#[from] std::io::Error),
    #[error("the Matter stack refused the fabric: {0}")]
    Matter(String),
}

impl From<rs_matter::error::Error> for FabricError {
    fn from(error: rs_matter::error::Error) -> Self {
        Self::Matter(format!("{error:?}"))
    }
}

/// A 32-byte secret, wiped when dropped, never printed.
pub struct Secret([u8; 32]);

impl Secret {
    fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

#[derive(Serialize, Deserialize)]
struct FabricFile {
    schema_version: u32,
    fabric_id: u64,
    controller_node_id: u64,
    vendor_id: u16,
    admin_cat: u32,
    rcac: String,
    icac: String,
    noc: String,
    next_node_id: u64,
}

/// The home's fabric, in memory while the controller runs.
pub struct Fabric {
    pub fabric_id: u64,
    pub controller_node_id: u64,
    pub vendor_id: u16,
    pub admin_cat: u32,
    pub rcac: Vec<u8>,
    pub icac: Vec<u8>,
    pub noc: Vec<u8>,
    /// Signs every device's operational certificate.
    pub icac_key: Secret,
    /// The Hub's operational key.
    pub node_key: Secret,
    /// The identity protection key: its first 16 bytes.
    pub ipk: Secret,
    next_node_id: u64,
}

impl fmt::Debug for Fabric {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fabric")
            .field("fabric_id", &format_args!("{:#x}", self.fabric_id))
            .field(
                "controller_node_id",
                &format_args!("{:#x}", self.controller_node_id),
            )
            .finish_non_exhaustive()
    }
}

impl Fabric {
    pub fn ipk_bytes(&self) -> Zeroizing<[u8; 16]> {
        let mut ipk = Zeroizing::new([0u8; 16]);
        ipk.copy_from_slice(&self.ipk.bytes()[..16]);
        ipk
    }
}

/// The fabric's files in the home's folder.
pub struct FabricStore {
    dir: PathBuf,
    sealer: std::sync::Arc<dyn SecretSealer>,
}

impl FabricStore {
    /// `home` is the home's folder; the fabric lives in its `matter/`.
    pub fn new(home: &Path, sealer: std::sync::Arc<dyn SecretSealer>) -> Self {
        Self {
            dir: home.join(FOLDER),
            sealer,
        }
    }

    #[cfg(test)]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn secret_path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.{}", self.sealer.extension()))
    }

    /// The fabric, if it was made.
    pub fn load(&self) -> Result<Option<Fabric>, FabricError> {
        let bytes = match std::fs::read(self.dir.join(FABRIC_FILE)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        #[derive(Deserialize)]
        struct Version {
            schema_version: u32,
        }
        let version: Version = serde_json::from_slice(&bytes).map_err(|_| FabricError::Damaged)?;
        if version.schema_version > SCHEMA_VERSION {
            return Err(FabricError::Newer(version.schema_version));
        }
        let file: FabricFile = serde_json::from_slice(&bytes).map_err(|_| FabricError::Damaged)?;
        let decode = |text: &str| STANDARD.decode(text).map_err(|_| FabricError::Damaged);
        Ok(Some(Fabric {
            fabric_id: file.fabric_id,
            controller_node_id: file.controller_node_id,
            vendor_id: file.vendor_id,
            admin_cat: file.admin_cat,
            rcac: decode(&file.rcac)?,
            icac: decode(&file.icac)?,
            noc: decode(&file.noc)?,
            icac_key: self.open_secret("icac")?,
            node_key: self.open_secret("node")?,
            ipk: self.open_secret("ipk")?,
            next_node_id: file.next_node_id,
        }))
    }

    fn open_secret(&self, name: &'static str) -> Result<Secret, FabricError> {
        let sealed = match std::fs::read(self.secret_path(name)).map(Zeroizing::new) {
            Ok(sealed) => sealed,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(FabricError::KeyMissing(name));
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Secret::new(self.sealer.open(&sealed)?))
    }

    fn save_secret(&self, name: &str, secret: &[u8; 32]) -> Result<(), FabricError> {
        let sealed = Zeroizing::new(self.sealer.seal(secret)?);
        write_private(&self.secret_path(name), &sealed)?;
        Ok(())
    }

    fn save_public(&self, fabric: &Fabric) -> Result<(), FabricError> {
        let file = FabricFile {
            schema_version: SCHEMA_VERSION,
            fabric_id: fabric.fabric_id,
            controller_node_id: fabric.controller_node_id,
            vendor_id: fabric.vendor_id,
            admin_cat: fabric.admin_cat,
            rcac: STANDARD.encode(&fabric.rcac),
            icac: STANDARD.encode(&fabric.icac),
            noc: STANDARD.encode(&fabric.noc),
            next_node_id: fabric.next_node_id,
        };
        let bytes = serde_json::to_vec_pretty(&file).map_err(|_| FabricError::Damaged)?;
        write_private(&self.dir.join(FABRIC_FILE), &bytes)?;
        Ok(())
    }

    /// The fabric, made now if it was never made. Its secrets are saved
    /// before `fabric.json`, so a fabric never exists without them; secrets
    /// left by a start killed before that are simply replaced.
    pub fn load_or_create<C: Crypto>(&self, crypto: &C) -> Result<Fabric, FabricError> {
        if let Some(fabric) = self.load()? {
            return Ok(fabric);
        }
        create_private_dir(&self.dir)?;
        self.set_aside_orphans()?;
        let fabric = generate(crypto)?;
        self.save_secret("icac", fabric.icac_key.bytes())?;
        self.save_secret("node", fabric.node_key.bytes())?;
        self.save_secret("ipk", fabric.ipk.bytes())?;
        self.save_public(&fabric)?;
        tracing::info!(?fabric, "made the home's fabric");
        Ok(fabric)
    }

    /// Keys without a `fabric.json` (a start killed while making the
    /// fabric, or a `fabric.json` lost): moved aside, never overwritten, so
    /// nothing that may be a fabric's only copy is destroyed.
    fn set_aside_orphans(&self) -> Result<(), FabricError> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        for name in ["icac", "node", "ipk"] {
            let path = self.secret_path(name);
            if path.exists() {
                let aside =
                    path.with_extension(format!("{}.orphan-{stamp}", self.sealer.extension()));
                tracing::warn!(
                    file = name,
                    "a key of a Matter fabric was found without its fabric.json: kept aside"
                );
                std::fs::rename(&path, aside)?;
            }
        }
        Ok(())
    }

    /// A node id for a new device, never given before (saved first).
    // Used to add a device: only `test-support` until attestation (step 2).
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn next_node_id(&self, fabric: &mut Fabric) -> Result<u64, FabricError> {
        let id = fabric.next_node_id;
        fabric.next_node_id = id.checked_add(1).ok_or(FabricError::Damaged)?;
        self.save_public(fabric)?;
        Ok(id)
    }
}

/// A new fabric: a root and an intermediate certificate, the Hub's own
/// operational certificate (with the panels' tag), and an IPK.
fn generate<C: Crypto>(crypto: &C) -> Result<Fabric, FabricError> {
    let mut rand = crypto.rand()?;
    let fabric_id = loop {
        let mut bytes = [0u8; 8];
        rand.fill_bytes(&mut bytes);
        let id = u64::from_le_bytes(bytes);
        if id != 0 {
            break id;
        }
    };
    // An operational node id (Matter Core: 0x1 to 0xFFFF_FFEF_FFFF_FFFF).
    let controller_node_id = loop {
        let mut bytes = [0u8; 8];
        rand.fill_bytes(&mut bytes);
        let id = u64::from_le_bytes(bytes) & 0x0FFF_FFFF_FFFF_FFFF;
        if id >= FIRST_DEVICE_NODE_ID << 32 {
            break id;
        }
    };

    let mut rcac_buf = [0u8; MAX_CERT_TLV_AND_ASN1_LEN];
    let mut rcac_gen = RcacGenerator::new(&mut rcac_buf);
    let (rcac_key, rcac) = rcac_gen.generate(crypto, fabric_id, VALID_FOREVER)?;
    let rcac = rcac.to_vec();

    let mut icac_buf = [0u8; MAX_CERT_TLV_AND_ASN1_LEN];
    let mut icac_gen = IcacGenerator::new(&mut icac_buf);
    let (icac_key, icac) = icac_gen.generate(crypto, rcac_key.reference(), &rcac, VALID_FOREVER)?;
    let icac = icac.to_vec();
    // Nothing needs the root's key any more.
    drop(rcac_key);

    let node_key = crypto.generate_secret_key()?;
    let mut csr_buf = [0u8; 256];
    let csr = node_key.csr(&mut csr_buf)?;
    let mut node_key_canon = CanonPkcSecretKey::new();
    node_key.write_canon(&mut node_key_canon)?;

    let mut noc_buf = [0u8; MAX_CERT_TLV_AND_ASN1_LEN];
    let mut nocs = NocGenerator::create(icac_key.reference(), &rcac, &icac, &mut noc_buf)?;
    let noc = nocs
        .generate(
            crypto,
            csr,
            controller_node_id,
            &[PANELS_CAT],
            VALID_FOREVER,
        )?
        .to_vec();

    let mut ipk = CanonAeadKey::new();
    rand.fill_bytes(ipk.access_mut());
    let mut ipk32 = Zeroizing::new([0u8; 32]);
    ipk32[..16].copy_from_slice(ipk.access());

    Ok(Fabric {
        fabric_id,
        controller_node_id,
        vendor_id: VENDOR_ID,
        admin_cat: PANELS_CAT,
        rcac,
        icac,
        noc,
        icac_key: Secret::new(*icac_key.access()),
        node_key: Secret::new(*node_key_canon.access()),
        ipk: Secret::new(*ipk32),
        next_node_id: FIRST_DEVICE_NODE_ID,
    })
}

/// Creates `dir` (and its parents) for the owner only (0700 on unix).
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Writes `bytes` to `path` so that a crash never leaves half a file and, on
/// unix, only the owner can read it (0600).
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let dir = path.parent().unwrap_or(Path::new("."));
    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix).map_err(|error| std::io::Error::other(error.to_string()))?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = dir.join(format!(
        ".{name}.{}.tmp",
        suffix
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = (|| {
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        #[cfg(unix)]
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::Arc;

    use super::*;
    use crate::seal::Unsealed;

    fn temp_dir(name: &str) -> PathBuf {
        let mut suffix = [0u8; 8];
        getrandom::fill(&mut suffix).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "vesta-matter-{name}-{}",
            suffix
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn crypto() -> impl Crypto {
        crate::controller::new_crypto().unwrap()
    }

    /// "Seals" with a pad; another pad (another keystore) opens nothing.
    struct PadSealer(u8);

    impl SecretSealer for PadSealer {
        fn extension(&self) -> &'static str {
            "sealed"
        }
        fn seal(&self, secret: &[u8; 32]) -> Result<Vec<u8>, SealError> {
            let mut sealed: Vec<u8> = secret.iter().map(|b| b ^ self.0).collect();
            sealed.push(self.0);
            Ok(sealed)
        }
        fn open(&self, sealed: &[u8]) -> Result<[u8; 32], SealError> {
            match sealed.split_last() {
                Some((pad, body)) if *pad == self.0 && body.len() == 32 => {
                    let mut out = [0u8; 32];
                    for (o, b) in out.iter_mut().zip(body) {
                        *o = b ^ self.0;
                    }
                    Ok(out)
                }
                _ => Err(SealError::Gone),
            }
        }
    }

    #[test]
    fn the_fabric_is_made_once_and_kept() {
        let home = temp_dir("fabric");
        let store = FabricStore::new(&home, Arc::new(Unsealed));
        assert!(store.load().unwrap().is_none());
        let mut made = store.load_or_create(&crypto()).unwrap();
        let first = store.next_node_id(&mut made).unwrap();
        let again = store.load_or_create(&crypto()).unwrap();
        assert_eq!(again.fabric_id, made.fabric_id);
        assert_eq!(again.controller_node_id, made.controller_node_id);
        assert_eq!(again.noc, made.noc);
        assert_eq!(again.node_key.bytes(), made.node_key.bytes());
        assert_eq!(again.ipk_bytes(), made.ipk_bytes());
        // A node id is never given twice, across restarts.
        let mut again = again;
        assert_eq!(store.next_node_id(&mut again).unwrap(), first + 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for entry in std::fs::read_dir(store.dir()).unwrap().flatten() {
                let mode = entry.metadata().unwrap().permissions().mode();
                assert_eq!(mode & 0o077, 0, "{:?} is private", entry.file_name());
            }
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn sealed_keys_are_never_in_the_clear_and_never_replaced() {
        let home = temp_dir("fabric-sealed");
        let store = FabricStore::new(&home, Arc::new(PadSealer(0x5a)));
        let made = store.load_or_create(&crypto()).unwrap();
        for entry in std::fs::read_dir(store.dir()).unwrap().flatten() {
            let bytes = std::fs::read(entry.path()).unwrap();
            for secret in [made.icac_key.bytes(), made.node_key.bytes()] {
                assert!(!bytes.windows(32).any(|w| w == secret));
            }
            assert!(!bytes.windows(16).any(|w| w == &made.ipk_bytes()[..]));
        }
        let before: Vec<_> = std::fs::read_dir(store.dir())
            .unwrap()
            .flatten()
            .map(|e| (e.file_name(), std::fs::read(e.path()).unwrap()))
            .collect();

        // Another keystore (its key gone): an error, never a new fabric.
        let elsewhere = FabricStore::new(&home, Arc::new(PadSealer(0x33)));
        assert!(matches!(
            elsewhere.load_or_create(&crypto()),
            Err(FabricError::Seal(SealError::Gone))
        ));
        // A key file lost: the same.
        std::fs::remove_file(store.secret_path("node")).unwrap();
        assert!(matches!(
            store.load_or_create(&crypto()),
            Err(FabricError::KeyMissing("node"))
        ));
        let after: Vec<_> = std::fs::read_dir(store.dir())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(after.len(), before.len() - 1);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn keys_without_their_fabric_are_set_aside_never_overwritten() {
        let home = temp_dir("fabric-orphans");
        let store = FabricStore::new(&home, Arc::new(Unsealed));
        let first = store.load_or_create(&crypto()).unwrap();
        std::fs::remove_file(store.dir().join(FABRIC_FILE)).unwrap();
        let second = store.load_or_create(&crypto()).unwrap();
        assert_ne!(second.fabric_id, first.fabric_id);
        let kept: Vec<Vec<u8>> = std::fs::read_dir(store.dir())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".orphan-"))
            .map(|e| std::fs::read(e.path()).unwrap())
            .collect();
        assert_eq!(kept.len(), 3);
        assert!(kept.iter().any(|k| k.as_slice() == first.node_key.bytes()));
        std::fs::remove_dir_all(home).unwrap();
    }
}
