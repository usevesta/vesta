//! The secure link between a home and its phones.
//!
//! "Add a phone" by scanning the QR code on the wall panel, and the
//! authenticated connection a phone uses afterwards. Protocol and threat
//! model: `docs/architecture/pairing.md`.
//!
//! - Always compiled: the pairing link ([`payload`]), the wire messages,
//!   and how a home is found again on the home network when its address
//!   changes ([`lookup`]: the per-home secret, the name derived from it, the
//!   seam for announcing and looking up, and an in-memory network).
//! - `mdns`: real multicast DNS for that (`lookup::Mdns`); desktops and
//!   Android, never iOS.
//! - `hub`: the home's identity, the list of phones (`clients.json`), the
//!   pairing window and the accepting endpoint ([`LinkHost`], which
//!   implements [`vesta_core::PhoneLink`]).
//! - `client`: joining a home from a pairing link ([`client::pair`]) and
//!   connecting to it afterwards; the homes this phone was added to
//!   ([`homes::Homes`]); and the local proxy the app's WebView talks to
//!   ([`proxy::PhoneProxy`]), which serves the bundled UI and forwards
//!   only `/api/*` to the active home over the link.
//!
//! A phone on a computer, for the developer loop:
//!
//! ```sh
//! # a home that answers HTTP on the link (a test double; prints the link)
//! cargo run -p vesta-link --all-features --example home_double
//! # join it (the link is read from standard input), then run the proxy
//! cargo run -p vesta-link --features client --example phone -- join /tmp/vesta-phone
//! cargo run -p vesta-link --features client --example phone -- run /tmp/vesta-phone --ui web/dist
//! ```
//!
//! `run` prints a one-time URL to open in a browser (or to hand to `curl`
//! with a cookie jar). Against `vesta-hubd --data-dir`, that is the home's
//! real panel through the encrypted connection.
//!
//! Transport and authentication are iroh's (QUIC + TLS 1.3 with raw public
//! keys). Nothing here invents cryptography: secrets come from the OS
//! CSPRNG and are compared in constant time.
//!
//! v1 runs on the home network only: relays are off, nothing is published
//! beyond the home network. Multicast DNS stays on it (link-local multicast,
//! never forwarded by a router).

pub mod away;
pub mod invite;
pub mod lookup;
#[cfg(any(feature = "hub", feature = "client"))]
pub mod measure;
pub mod payload;
mod wire;

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "client")]
pub mod homes;
#[cfg(feature = "hub")]
mod host;
#[cfg(feature = "client")]
pub mod proxy;
#[cfg(feature = "hub")]
pub mod store;
#[cfg(feature = "hub")]
pub mod window;

#[cfg(feature = "hub")]
pub use host::{
    CancelReason, Clock, GuestReach, Invitation, InvitationEvent, InvitationState, Invite,
    InviteError, LetInOutcome, LinkHost, LinkHostError, LinkOptions, MadeInvitation, SystemClock,
};
pub use iroh::{EndpointId, SecretKey};
pub use payload::{
    DEFAULT_PAIRING_DOMAIN, PairingPayload, PairingSecret, PayloadError, is_home_network,
};
#[cfg(feature = "hub")]
pub use store::Inviter;
pub use wire::{ALPN_API, ALPN_PAIR};

/// Fills `buf` from the operating system's CSPRNG.
pub(crate) fn os_random(buf: &mut [u8]) -> Result<(), RandomError> {
    getrandom::fill(buf).map_err(|_| RandomError)
}

/// The operating system could not provide random bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the operating system could not provide random bytes")]
pub struct RandomError;

/// A new key for a home or a phone, straight from the OS CSPRNG.
#[cfg(any(test, feature = "hub", feature = "client"))]
pub(crate) fn new_secret_key() -> Result<SecretKey, RandomError> {
    let mut bytes = [0u8; 32];
    os_random(&mut bytes)?;
    let key = SecretKey::from_bytes(&bytes);
    bytes.fill(0);
    Ok(key)
}

/// Creates `dir` (and its parents) if missing; on unix the folders it
/// creates are for the owner only (mode 0700). Existing folders are left
/// as they are.
#[cfg(feature = "client")]
pub(crate) fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Writes `bytes` to `path` so that a crash never leaves half a file and,
/// on unix, nobody but the owner can read it (mode 0600).
#[cfg(any(feature = "hub", feature = "client"))]
pub(crate) fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => std::path::Path::new("."),
    };
    let mut suffix = [0u8; 8];
    os_random(&mut suffix).map_err(std::io::Error::other)?;
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        suffix
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let tmp = dir.join(tmp_name);

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        // The rename itself must survive a power cut too, or an older
        // file (one that still names a removed phone) could come back.
        #[cfg(unix)]
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}
