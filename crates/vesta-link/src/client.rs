//! A phone's side: joining a home from the link in the QR code, and
//! connecting to it afterwards.
//!
//! The phone makes a new key for every home, talks only to the home key
//! printed in the QR code, and never sends its private key anywhere.
//!
//! Where the key rests is behind [`KeyStore`]. The only implementation
//! here is [`FileKeyStore`] (a `0600` file per home): the fallback
//! `pairing.md` allows for headless Linux. Wrapping it with the OS keystore
//! (iOS Keychain, Android Keystore, macOS keychain, DPAPI, Secret Service)
//! is a platform task that is **not done yet**.

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use iroh::endpoint::{Connection, ConnectionError, RecvStream, SendStream, VarInt, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey, TransportAddr};
use jiff::Timestamp;
use vesta_core::pairing::PhoneRole;

use crate::RandomError;
use crate::lookup::LookupSecret;
use crate::payload::{PairingPayload, PayloadError, is_home_network};
use crate::wire::{ALPN_API, ALPN_PAIR, MAX_RESPONSE_BYTES, PairRequest, PairResponse, close};

/// Longest home name this phone shows; a longer one from the home is cut.
/// The home's own limit.
pub const MAX_HOME_NAME_CHARS: usize = vesta_core::MAX_HOME_NAME_CHARS;

/// How long the phone waits for the home at each step (see
/// [`connect_within`] for a different wait).
pub const STEP_TIMEOUT: Duration = Duration::from_secs(10);

/// What the app stores about a home after joining it. The phone's key is
/// not in here: it goes to the [`KeyStore`]. The one secret kept here is
/// the home's lookup secret (`pairing.md`, "Data at rest"), which opens
/// nothing: it only lets this phone recognise the home's name on the home
/// network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    /// The home's public key: its address, and the only key this phone
    /// ever connects to for this home.
    pub hub: EndpointId,
    /// Opaque name of the home, stable if its key ever changes.
    pub home_id: String,
    /// What to call it on screen.
    pub home_name: String,
    pub role: PhoneRole,
    /// Guests: when access ends.
    pub expires_at: Option<Timestamp>,
    /// Where the home answered last (from the QR code at first).
    pub addrs: Vec<SocketAddr>,
    /// What the home's name on the home network is derived from, to find
    /// it when its addresses stop working. `None` only for homes joined
    /// before homes carried one (`homes.json` version 1): those are never
    /// looked up.
    pub lookup: Option<LookupSecret>,
}

/// The result of [`pair`]: the home, and this phone's key for it.
pub struct Joined {
    pub home: Home,
    /// This phone's private key for this home only. Hand it to a
    /// [`KeyStore`] and drop it.
    pub key: SecretKey,
}

impl fmt::Debug for Joined {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Joined")
            .field("home", &self.home)
            .field("key", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PairError {
    #[error(transparent)]
    Link(#[from] PayloadError),
    /// "Someone else used this code".
    #[error("someone else used this code")]
    AlreadyUsed,
    /// Wrong or expired code: scan the one on the panel now.
    #[error("this code is not valid any more")]
    Refused,
    /// The "Add a phone" screen is not open on the panel.
    #[error("the home is not adding phones right now")]
    WindowClosed,
    /// Pairing only works on the home network.
    #[error("adding a phone only works at home")]
    NotDirect,
    #[error("the home is busy; try again in a moment")]
    Busy,
    /// The home did not answer (not on the home network?).
    #[error("could not reach the home")]
    Unreachable,
    #[error("the home answered something this version does not understand")]
    Protocol,
    #[error(transparent)]
    Random(#[from] RandomError),
}

/// How the phone's endpoint is made. The default is right for apps; tests
/// bind to loopback.
#[derive(Debug, Clone, Default)]
pub struct ClientOptions {
    /// Local address to bind. `None`: any interface, any port.
    pub bind: Option<SocketAddr>,
}

/// Joins the home in `link` (the text of the QR code) and returns what the
/// app must store. A new key is made for this home; if anything fails it
/// is simply dropped.
pub async fn pair(
    link: &str,
    suggested_name: &str,
    options: &ClientOptions,
) -> Result<Joined, PairError> {
    let mut payload = PairingPayload::from_link(link)?;
    // Only addresses of a home network are ever dialled or remembered: a
    // code that points somewhere on the internet is not a home.
    payload.addrs.retain(|addr| is_home_network(addr.ip()));
    if payload.addrs.is_empty() {
        return Err(PairError::NotDirect);
    }
    let key = crate::new_secret_key()?;
    let endpoint = endpoint(key.clone(), options)
        .await
        .map_err(|_| PairError::Unreachable)?;
    let result = pair_on(&endpoint, &payload, suggested_name, STEP_TIMEOUT).await;
    endpoint.close().await;
    let (home_id, home_name, role, expires_at, lookup) = result?;
    Ok(Joined {
        home: Home {
            hub: payload.hub,
            home_id,
            // Shown on this phone ("This phone was removed from (name)"):
            // whatever the other side sent, nothing invisible or endless.
            // Empty when nothing is left; the app shows its own word then.
            home_name: vesta_core::clean_name(&home_name, MAX_HOME_NAME_CHARS).unwrap_or_default(),
            role,
            expires_at,
            addrs: payload.addrs,
            lookup: Some(lookup),
        },
        key,
    })
}

/// What a home says when this phone joins it.
type Paired = (String, String, PhoneRole, Option<Timestamp>, LookupSecret);

async fn pair_on(
    endpoint: &Endpoint,
    payload: &PairingPayload,
    suggested_name: &str,
    timeout: Duration,
) -> Result<Paired, PairError> {
    // Only the key from the QR code: iroh's TLS refuses any other.
    let addr = hub_addr(payload.hub, &payload.addrs);
    let conn = step(timeout, endpoint.connect(addr, ALPN_PAIR))
        .await?
        .map_err(|_| PairError::Unreachable)?;

    let request = PairRequest {
        secret: payload.secret.clone(),
        suggested_name: suggested_name.to_owned(),
    }
    .encode();
    let exchange = async {
        let (mut send, mut recv) = conn.open_bi().await.ok()?;
        send.write_all(&request).await.ok()?;
        send.finish().ok()?;
        recv.read_to_end(MAX_RESPONSE_BYTES).await.ok()
    };
    let Some(bytes) = step(timeout, exchange).await? else {
        // The home hung up: its close code says why.
        let reason = step(timeout, conn.closed()).await?;
        return Err(match close_code(&reason) {
            Some(close::WINDOW_CLOSED) => PairError::WindowClosed,
            Some(close::NOT_DIRECT) => PairError::NotDirect,
            Some(close::BUSY) => PairError::Busy,
            Some(_) => PairError::Protocol,
            None => PairError::Unreachable,
        });
    };
    conn.close(VarInt::from_u32(close::DONE), b"");

    // A home of an older version sends no lookup secret: refused here as
    // something this version does not understand.
    match serde_json::from_slice(&bytes).map_err(|_| PairError::Protocol)? {
        PairResponse::Paired {
            home_id,
            home_name,
            role,
            expires_at,
            lookup,
        } => Ok((home_id, home_name, role, expires_at, lookup)),
        PairResponse::AlreadyUsed => Err(PairError::AlreadyUsed),
        PairResponse::Refused => Err(PairError::Refused),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectError {
    /// "This phone was removed from (home name)" (or its time as a guest
    /// ended).
    #[error("this phone is not part of the home any more")]
    NotPaired,
    #[error("the home is busy; try again in a moment")]
    Busy,
    #[error("could not reach the home")]
    Unreachable,
}

/// An open connection to a home, on `vesta/api/1`. Made per home and only
/// while needed.
#[derive(Debug)]
pub struct HomeConnection {
    endpoint: Endpoint,
    conn: Connection,
}

impl HomeConnection {
    /// Opens one stream: one proxied HTTP connection travels on it.
    pub async fn open_stream(&self) -> Result<(SendStream, RecvStream), ConnectError> {
        match self.conn.open_bi().await {
            Ok(streams) => Ok(streams),
            Err(err) => Err(connect_error(&err)),
        }
    }

    /// Resolves when the connection ends, with why.
    pub async fn closed(&self) -> ConnectError {
        connect_error(&self.conn.closed().await)
    }

    /// Where the home answers on this connection: worth remembering for
    /// the next one. The path in use first (the cache is tried in this
    /// order), home-network addresses only, as everywhere else.
    pub fn remote_addrs(&self) -> Vec<SocketAddr> {
        let mut addrs = Vec::new();
        let paths = self.conn.paths();
        let mut paths: Vec<_> = paths.iter().collect();
        paths.sort_by_key(|path| !path.is_selected());
        for path in paths {
            if let TransportAddr::Ip(addr) = path.remote_addr()
                && is_home_network(addr.ip())
                && !addrs.contains(addr)
            {
                addrs.push(*addr);
            }
        }
        addrs
    }

    pub async fn close(&self) {
        self.conn.close(VarInt::from_u32(close::DONE), b"");
        self.endpoint.close().await;
    }
}

/// Connects to a home this phone has joined, with its key for that home.
pub async fn connect(
    home: &Home,
    key: SecretKey,
    options: &ClientOptions,
) -> Result<HomeConnection, ConnectError> {
    connect_within(home, key, options, STEP_TIMEOUT).await
}

/// [`connect`], giving up on reaching the home after `timeout` instead of
/// [`STEP_TIMEOUT`] (a proxy retrying in the background may want less).
pub async fn connect_within(
    home: &Home,
    key: SecretKey,
    options: &ClientOptions,
    timeout: Duration,
) -> Result<HomeConnection, ConnectError> {
    let endpoint = endpoint(key, options)
        .await
        .map_err(|_| ConnectError::Unreachable)?;
    // v1: at home only, whatever was stored.
    let addrs: Vec<SocketAddr> = home
        .addrs
        .iter()
        .copied()
        .filter(|addr| is_home_network(addr.ip()))
        .collect();
    if addrs.is_empty() {
        endpoint.close().await;
        return Err(ConnectError::Unreachable);
    }
    let addr = hub_addr(home.hub, &addrs);
    let connecting = tokio::time::timeout(timeout, endpoint.connect(addr, ALPN_API)).await;
    let conn = match connecting {
        Ok(Ok(conn)) => conn,
        _ => {
            // Nobody answered, so nobody waits for a goodbye: iroh's close
            // would take seconds here (it waits for unanswered handshakes
            // to time out), and the caller wants to try again sooner.
            tokio::spawn(async move { endpoint.close().await });
            return Err(ConnectError::Unreachable);
        }
    };
    // The home decides right after the handshake; a refusal arrives as a
    // close. Give it a moment before calling the connection usable.
    if let Ok(reason) = tokio::time::timeout(Duration::from_millis(300), conn.closed()).await {
        endpoint.close().await;
        return Err(connect_error(&reason));
    }
    Ok(HomeConnection { endpoint, conn })
}

fn connect_error(reason: &ConnectionError) -> ConnectError {
    match close_code(reason) {
        Some(close::NOT_PAIRED | close::REMOVED) => ConnectError::NotPaired,
        Some(close::BUSY) => ConnectError::Busy,
        _ => ConnectError::Unreachable,
    }
}

fn close_code(reason: &ConnectionError) -> Option<u32> {
    match reason {
        ConnectionError::ApplicationClosed(frame) => {
            u32::try_from(frame.error_code.into_inner()).ok()
        }
        _ => None,
    }
}

fn hub_addr(hub: EndpointId, addrs: &[SocketAddr]) -> EndpointAddr {
    EndpointAddr::from_parts(hub, addrs.iter().copied().map(TransportAddr::Ip))
}

/// The phone's endpoint: no relays, no address lookup, nothing published.
async fn endpoint(key: SecretKey, options: &ClientOptions) -> Result<Endpoint, String> {
    let mut builder = Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .relay_mode(RelayMode::Disabled)
        .clear_address_lookup();
    if let Some(addr) = options.bind {
        builder = builder
            .clear_ip_transports()
            .bind_addr(addr)
            .map_err(|err| err.to_string())?;
    }
    builder.bind().await.map_err(|err| err.to_string())
}

async fn step<T>(timeout: Duration, future: impl Future<Output = T>) -> Result<T, PairError> {
    tokio::time::timeout(timeout, future)
        .await
        .map_err(|_| PairError::Unreachable)
}

#[derive(Debug, thiserror::Error)]
pub enum KeyStoreError {
    #[error("could not read or write this phone's key for the home")]
    Io(#[from] std::io::Error),
    /// The stored key is unusable: the app says "Add this phone again".
    #[error("this phone's key for the home is damaged")]
    Damaged,
}

/// Where this phone's per-home keys rest. One key per home, named by the
/// home's public key.
pub trait KeyStore: Send + Sync {
    fn save(&self, hub: &EndpointId, key: &SecretKey) -> Result<(), KeyStoreError>;
    /// `None`: this phone has no key for that home ("Add this phone again").
    fn load(&self, hub: &EndpointId) -> Result<Option<SecretKey>, KeyStoreError>;
    /// "Remove this home". Removing a key that is not there is fine.
    fn remove(&self, hub: &EndpointId) -> Result<(), KeyStoreError>;
}

/// Keys as `0600` files in a directory of the app's private data. **Not**
/// an OS keystore: see the module documentation.
#[derive(Debug, Clone)]
pub struct FileKeyStore {
    dir: PathBuf,
}

impl FileKeyStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self, hub: &EndpointId) -> PathBuf {
        self.dir.join(format!("{hub}.key"))
    }
}

impl KeyStore for FileKeyStore {
    fn save(&self, hub: &EndpointId, key: &SecretKey) -> Result<(), KeyStoreError> {
        crate::create_private_dir(&self.dir)?;
        let mut bytes = key.to_bytes();
        let result = crate::write_private(&self.path(hub), &bytes);
        bytes.fill(0);
        Ok(result?)
    }

    fn load(&self, hub: &EndpointId) -> Result<Option<SecretKey>, KeyStoreError> {
        match std::fs::read(self.path(hub)) {
            Ok(mut bytes) => {
                let key: Result<[u8; 32], _> = bytes.as_slice().try_into();
                bytes.fill(0);
                let key = key.map_err(|_| KeyStoreError::Damaged)?;
                Ok(Some(SecretKey::from_bytes(&key)))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn remove(&self, hub: &EndpointId) -> Result<(), KeyStoreError> {
        match std::fs::remove_file(self.path(hub)) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn file_key_store_keeps_one_private_key_per_home() {
        let mut suffix = [0u8; 8];
        crate::os_random(&mut suffix).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "vesta-link-keys-{}",
            suffix
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ));
        let store = FileKeyStore::new(&dir);
        let home_a = crate::new_secret_key().unwrap().public();
        let home_b = crate::new_secret_key().unwrap().public();
        let key_a = crate::new_secret_key().unwrap();
        let key_b = crate::new_secret_key().unwrap();

        assert!(store.load(&home_a).unwrap().is_none());
        store.save(&home_a, &key_a).unwrap();
        store.save(&home_b, &key_b).unwrap();
        assert_eq!(
            store.load(&home_a).unwrap().unwrap().public(),
            key_a.public()
        );
        assert_eq!(
            store.load(&home_b).unwrap().unwrap().public(),
            key_b.public()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(store.path(&home_a))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        store.remove(&home_a).unwrap();
        store.remove(&home_a).unwrap();
        assert!(store.load(&home_a).unwrap().is_none());
        assert!(store.load(&home_b).unwrap().is_some());

        std::fs::write(store.path(&home_a), b"short").unwrap();
        assert!(matches!(store.load(&home_a), Err(KeyStoreError::Damaged)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn debug_of_a_joined_home_hides_the_key() {
        let key = crate::new_secret_key().unwrap();
        let joined = Joined {
            home: Home {
                hub: key.public(),
                home_id: "home".to_owned(),
                home_name: "Home".to_owned(),
                role: PhoneRole::Member,
                expires_at: None,
                addrs: Vec::new(),
                lookup: Some(LookupSecret::from_bytes([7; 32])),
            },
            key,
        };
        let shown = format!("{joined:?}");
        assert!(shown.contains("key: \"<redacted>\""));
        assert!(shown.contains("LookupSecret(<redacted>)"));
    }
}
