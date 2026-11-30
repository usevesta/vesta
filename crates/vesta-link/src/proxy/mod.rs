//! The local endpoint on a phone: what the app's WebView talks to
//! (`AGENTS.md` rule 2; `pairing.md`, "Connecting after pairing").
//!
//! A small reverse proxy on `127.0.0.1`, not a byte pipe:
//!
//! - It **serves the bundled UI itself**, from the [`UiSource`] the app
//!   supplies, with the hub's UI headers (CSP, `nosniff`, `no-referrer`).
//!   The frontend is byte-for-byte the same on every device; no HTML or
//!   JavaScript from a home ever reaches the WebView.
//! - It forwards **only `/api/*`** to the active home, each proxied TCP
//!   connection over its own QUIC stream of the encrypted link, WebSocket
//!   upgrades included. A home's answers are filtered: a short list of
//!   headers passes (no `Set-Cookie`, no `Location`), anything that is not
//!   JSON, text, an image or plain bytes is sent as
//!   `application/octet-stream`, and every answer carries a sandboxing
//!   `Content-Security-Policy`, so even a hostile home cannot run code on
//!   the app's origin.
//! - Every request, upgrades included, must name exactly this origin in
//!   `Host` and (when present) `Origin`, port included: otherwise `403`.
//!   Every `/api/*` request needs the session cookie: otherwise `401`. The
//!   cookie is stripped before anything is forwarded. An `/api/*` request
//!   the browser says another site started (`Sec-Fetch-Site: same-site` or
//!   `cross-site`, e.g. a page on another local port navigating here, which
//!   sends the cookie and no `Origin`) is refused as well (`403`).
//! - Sign-in is `local-session.md`'s: the app asks for a one-time code
//!   ([`PhoneProxy::login_url`]) and opens the WebView at
//!   `/api/v1/session?code=…`, which the proxy answers itself (it is never
//!   forwarded) with an `HttpOnly; SameSite=Strict` cookie and `303 → /`.
//! - One active home at a time. Switching homes ends every session and
//!   every open connection, WebSockets included: cookies ignore ports, so
//!   homes are kept apart by session, not by port.
//! - Bounded: concurrent connections, header sizes and counts, body sizes,
//!   and timeouts ([`Limits`]). Refusals close the connection. Nothing
//!   secret is logged (no cookies, codes, keys or paths).
//!
//! When the home cannot be used, `/api/*` answers carry no body, only a
//! status: `503` (no home is active, or it does not answer right now; with
//! `Retry-After`), `410` (this phone was removed, a guest's time is over,
//! or the key is lost), `502`/`504` (the home's answer was broken or late),
//! `413` (request body too large). The app learns *why* from
//! [`PhoneProxy::status`], typed ([`LinkState`]).

mod home_name;
mod relays;
mod session;
mod ui;
mod upstream;

#[cfg(all(test, feature = "hub"))]
mod away_tests;

use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::client::conn::http1::SendRequest;
use hyper::header::{
    ACCEPT_RANGES, ALLOW, CACHE_CONTROL, CONNECTION, CONTENT_LANGUAGE, CONTENT_LENGTH,
    CONTENT_RANGE, CONTENT_SECURITY_POLICY, CONTENT_TYPE, COOKIE, ETAG, EXPIRES, HOST,
    LAST_MODIFIED, LOCATION, ORIGIN, PRAGMA, REFERRER_POLICY, RETRY_AFTER, SEC_WEBSOCKET_ACCEPT,
    SEC_WEBSOCKET_EXTENSIONS, SEC_WEBSOCKET_PROTOCOL, SET_COOKIE, TE, TRAILER, TRANSFER_ENCODING,
    UPGRADE, VARY, X_CONTENT_TYPE_OPTIONS,
};
use hyper::http::{HeaderName, HeaderValue, Method, StatusCode, Uri, Version};
use hyper::service::service_fn;
use hyper::{HeaderMap, Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use iroh::EndpointId;
use jiff::Timestamp;
use percent_encoding::percent_decode_str;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinHandle;

use vesta_core::{CONFIRMED_BY_HEADER, CommandRequest, CommandResult, Confirmation};

use crate::RandomError;
use crate::SecretKey;
use crate::client::{ClientOptions, STEP_TIMEOUT};
use crate::homes::{HomeEntry, Homes, HomesError};
use crate::lookup::Finder;

pub use session::{LOGIN_CODE_TTL, LOGIN_PATH, SESSION_COOKIE};
pub use ui::{UiFile, UiFiles, UiSource, mime_for};
pub use upstream::{LinkState, LinkStatus, NetworkKind, Now, Retry};

use session::Sessions;
use upstream::{Settings, Tunnel, Unavailable, Upstream};

/// What every answer the proxy forwards from a home carries: a document
/// made of it can run nothing, load nothing and be framed by nobody.
const API_CSP: &str = "default-src 'none'; frame-ancestors 'none'; sandbox";

type BoxError = Box<dyn std::error::Error + Send + Sync>;
/// Bodies in both directions.
type Body = BoxBody<Bytes, BoxError>;

/// The proxy's bounds. The defaults suit a phone's WebView.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Open connections from the WebView at once (a WebView uses a handful,
    /// plus one WebSocket). Beyond this a new connection is closed at once.
    pub max_connections: usize,
    /// Streams open to the home at once: one per WebView connection that
    /// made an `/api/*` request, kept while that connection lives (the hub
    /// closes a stream idle for 30 s). Well under what the hub allows a
    /// phone's connection (16), which also leaves room for the one the
    /// proxy opens itself after each connection, briefly, to ask the
    /// home's name. Beyond this a request waits up to `wait_for_home` for
    /// one to free up, then gets `503`.
    pub max_streams: usize,
    /// Largest request head (and the home's response head), in bytes.
    pub max_header_bytes: usize,
    /// Most header lines in a request (and in the home's response head).
    pub max_headers: usize,
    /// Largest request body forwarded to the home.
    pub max_request_body: usize,
    /// Largest response body taken from the home.
    pub max_response_body: usize,
    /// How long the WebView has to send a complete request head. hyper
    /// also counts the wait for the next request on a kept-alive
    /// connection, so an idle connection closes after this long too (and
    /// gives its stream back); browsers then open a new one.
    pub header_read_timeout: Duration,
    /// How long a request waits for a home that is not connected right now
    /// before `503`.
    pub wait_for_home: Duration,
    /// How long the home has to start its answer before `504`. Longer than
    /// the hub's own limit for a request (120 s), so its answer comes
    /// through rather than this one.
    pub response_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_connections: 32,
            max_streams: 12,
            max_header_bytes: 16 * 1024,
            max_headers: 64,
            max_request_body: 1024 * 1024,
            max_response_body: 16 * 1024 * 1024,
            header_read_timeout: Duration::from_secs(10),
            wait_for_home: Duration::from_secs(10),
            response_timeout: Duration::from_secs(130),
        }
    }
}

/// How to start the proxy.
#[derive(Clone)]
pub struct ProxyOptions {
    /// Port on `127.0.0.1`; `0`: any free port. An app keeps the same port
    /// across launches when it can, so the origin (and what the UI keeps
    /// per origin) stays the same.
    pub port: u16,
    /// The bundled UI.
    pub ui: Arc<dyn UiSource>,
    /// Exact origins besides the proxy's own that may use a session, e.g.
    /// a Vite dev server proxying `/api` here. Local origins only.
    pub extra_origins: Vec<String>,
    /// How the phone's endpoint for the home is made.
    pub client: ClientOptions,
    /// How long one attempt to reach the home may take.
    pub connect_timeout: Duration,
    pub limits: Limits,
    pub retry: Retry,
    /// The phone's clock (tells a guest's end from a removal).
    pub now: Now,
    /// Looks the active home up on the home network when nobody answers at
    /// its cached addresses (its address or port changed): `lookup::Mdns`
    /// on desktops and Android, the app's own [`Finder`] on iOS (Bonjour).
    /// `None`: never looked up; the home is only tried where it was.
    pub finder: Option<Arc<dyn Finder>>,
    /// How long one lookup may take.
    pub lookup_timeout: Duration,
    /// How often to look up again while lookups find nothing that answers:
    /// the first at once, then from `first` doubling to `max`; a request
    /// waiting for the home brings the next one forward, but never closer
    /// than `min_gap`. A phone away from home asks for its home's name
    /// this often (see `pairing.md`).
    pub lookup_retry: Retry,
    /// On Wi-Fi or Ethernet, how long the home network has to answer before
    /// plan B (the home's relays) is tried as well (`away-from-home.md`).
    /// On mobile data plan B starts at once.
    pub head_start: Duration,
    /// After plan B has found nothing that answers for this long...
    pub relay_patience: Duration,
    /// ...it is tried at most this often, so a phone whose home was
    /// switched off, or is gone, stops knocking at a relay every minute.
    pub relay_slow_retry: Duration,
    /// The kind of network the phone is on when the proxy starts; later
    /// changes through [`PhoneProxy::set_network`].
    pub network: NetworkKind,
    /// The measurement log of the owner's real test ([`crate::measure`]):
    /// a line about the path in use every 10 s, and one for each attempt to
    /// reach the home. Off unless asked, never in a release build
    /// ([`crate::measure::wanted`]).
    pub measure: bool,
}

impl ProxyOptions {
    pub fn new(ui: Arc<dyn UiSource>) -> Self {
        Self {
            port: 0,
            ui,
            extra_origins: Vec::new(),
            client: ClientOptions::default(),
            connect_timeout: STEP_TIMEOUT,
            limits: Limits::default(),
            retry: Retry::default(),
            now: Arc::new(Timestamp::now),
            finder: None,
            lookup_timeout: Duration::from_secs(3),
            lookup_retry: Retry {
                first: Duration::from_secs(5),
                max: Duration::from_secs(60),
                min_gap: Duration::from_secs(5),
            },
            head_start: Duration::from_secs(1),
            relay_patience: Duration::from_secs(60 * 60),
            relay_slow_retry: Duration::from_secs(10 * 60),
            network: NetworkKind::Unknown,
            measure: false,
        }
    }
}

impl std::fmt::Debug for ProxyOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyOptions")
            .field("port", &self.port)
            .field("extra_origins", &self.extra_origins)
            .field("limits", &self.limits)
            .field("finder", &self.finder.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("could not listen on this device")]
    Bind(#[source] std::io::Error),
    #[error(
        "allowed origin `{0}` must look like `http://localhost:5173`: \
         a scheme and a host on this machine, without a path"
    )]
    Origin(String),
    #[error(transparent)]
    Homes(#[from] HomesError),
    #[error(transparent)]
    Random(#[from] RandomError),
}

/// Headers only the app's own code sends to the home (the confirmation
/// header among them): dropped from whatever the page sends.
const RESERVED_PREFIX: &str = "vesta-";

/// Why a command the app sends itself did not reach the home, or was not
/// answered ([`PhoneProxy::send_confirmed_command`]). All but
/// [`CommandSendError::NoAnswer`] mean the home ran nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CommandSendError {
    /// Nothing that says the phone's prompt confirmed it: never sent.
    #[error("the command was not confirmed by this phone")]
    NotConfirmed,
    /// No home on screen, or another one came on screen since the person
    /// asked: never sent.
    #[error("no home is on screen")]
    NoHome,
    /// The home does not answer right now: never sent.
    #[error("the home could not be reached")]
    Unreachable,
    /// This phone is no longer part of the home.
    #[error("this phone is not part of the home any more")]
    NotPaired,
    /// The home is busy with this phone's other requests: never sent.
    #[error("the home is busy")]
    Busy,
    /// The home refused the request before running anything.
    #[error("the home did not take the command")]
    Refused,
    /// The home does not know this request yet (it needs an update).
    #[error("the home needs an update for this")]
    TooOld,
    /// Sent, but no usable answer came back: the command may have run.
    #[error("the home did not answer")]
    NoAnswer,
}

/// Why the home did not let this phone tie its check
/// ([`PhoneProxy::ask_phone_check`]).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PhoneCheckError {
    /// The home could not be asked (no home on screen, unreachable, busy).
    #[error("the home could not be asked")]
    NotSent,
    /// The home refused: `error` is its reason (`at_home_only`,
    /// `not_allowed`, or a PIN refusal such as `pin_wrong`), with the
    /// seconds until a locked PIN may be tried again.
    #[error("the home refused: {error}")]
    Refused {
        error: String,
        retry_after: Option<u64>,
    },
    /// The home does not know this request yet (it needs an update).
    #[error("the home needs an update for this")]
    TooOld,
    /// Sent, but no usable answer came back.
    #[error("the home did not answer")]
    NoAnswer,
}

/// `POST /api/v1/phone-check`'s body.
#[derive(serde::Serialize)]
struct PhoneCheck<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pin: Option<&'a str>,
}

/// A refusal's body, as the home writes it.
#[derive(serde::Deserialize)]
struct Refusal {
    #[serde(default)]
    error: String,
}

/// The home on screen when the person asked for a command
/// ([`PhoneProxy::home_on_screen`]): a confirmed command goes to it or
/// nowhere, never to a home that came on screen while the phone was
/// asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HomeOnScreen(u64);

impl From<Unavailable> for CommandSendError {
    fn from(why: Unavailable) -> Self {
        match why {
            Unavailable::NoHome => Self::NoHome,
            Unavailable::Unreachable => Self::Unreachable,
            Unavailable::NotPaired => Self::NotPaired,
        }
    }
}

/// A one-time sign-in URL for the WebView. `Debug` never prints it.
pub struct LoginUrl(String);

impl LoginUrl {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for LoginUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LoginUrl(<redacted>)")
    }
}

/// The phone's local endpoint; see the module docs. Dropping it stops it.
pub struct PhoneProxy {
    inner: Arc<Inner>,
    accept: JoinHandle<()>,
}

impl std::fmt::Debug for PhoneProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PhoneProxy")
            .field("addr", &self.inner.addr)
            .finish_non_exhaustive()
    }
}

struct Target {
    epoch: u64,
    upstream: Option<Arc<Upstream>>,
    task: Option<JoinHandle<()>>,
    /// Dropped (replaced) to end every connection of this epoch.
    alive: watch::Sender<()>,
}

struct Inner {
    addr: SocketAddr,
    /// Exact `Origin` values that may use a session.
    origins: Vec<String>,
    /// Exact `Host` values.
    hosts: Vec<String>,
    ui: Arc<dyn UiSource>,
    ui_csp: HeaderValue,
    sessions: Sessions,
    homes: Arc<Homes>,
    client: ClientOptions,
    connect_timeout: Duration,
    limits: Limits,
    retry: Retry,
    now: Now,
    finder: Option<Arc<dyn Finder>>,
    lookup_timeout: Duration,
    lookup_retry: Retry,
    head_start: Duration,
    relay_patience: Duration,
    relay_slow_retry: Duration,
    measure: bool,
    /// What the phone's system last said about the network.
    network: watch::Sender<upstream::NetworkReport>,
    status: Arc<watch::Sender<LinkStatus>>,
    target: Mutex<Target>,
    connections: Arc<Semaphore>,
    streams: Arc<Semaphore>,
}

impl PhoneProxy {
    /// Listens on `127.0.0.1` and targets the active home of `homes`, if
    /// there is one.
    pub async fn start(options: ProxyOptions, homes: Arc<Homes>) -> Result<Self, ProxyError> {
        let ProxyOptions {
            port,
            ui,
            extra_origins,
            client,
            connect_timeout,
            limits,
            retry,
            now,
            finder,
            lookup_timeout,
            lookup_retry,
            head_start,
            relay_patience,
            relay_slow_retry,
            network,
            measure,
        } = options;
        let extra_origins = extra_origins
            .iter()
            .map(|origin| {
                normalize_origin(origin).ok_or_else(|| ProxyError::Origin(origin.clone()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let ui_csp = HeaderValue::from_str(&ui::content_security_policy(ui.extra_connect_src()))
            .map_err(|_| ProxyError::Origin("connect-src".to_owned()))?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(ProxyError::Bind)?;
        let addr = listener.local_addr().map_err(ProxyError::Bind)?;

        let own = [
            format!("127.0.0.1:{}", addr.port()),
            format!("localhost:{}", addr.port()),
        ];
        let mut origins: Vec<String> = own.iter().map(|host| format!("http://{host}")).collect();
        let mut hosts: Vec<String> = own.to_vec();
        for origin in &extra_origins {
            origins.push(origin.clone());
            // A dev server proxying the API may pass its own `Host` on.
            if let Some((_, host)) = origin.split_once("://") {
                hosts.push(host.to_owned());
            }
        }

        let (status, _) = watch::channel(LinkStatus {
            hub: None,
            state: LinkState::NoHome,
            long_way: false,
            epoch: 0,
        });
        let inner = Arc::new(Inner {
            addr,
            origins,
            hosts,
            ui,
            ui_csp,
            sessions: Sessions::default(),
            homes,
            client,
            connect_timeout,
            connections: Arc::new(Semaphore::new(limits.max_connections)),
            streams: Arc::new(Semaphore::new(limits.max_streams)),
            limits,
            retry,
            now,
            finder,
            lookup_timeout,
            lookup_retry,
            head_start,
            relay_patience,
            relay_slow_retry,
            measure,
            network: watch::channel(upstream::NetworkReport {
                kind: network,
                seq: 0,
            })
            .0,
            status: Arc::new(status),
            target: Mutex::new(Target {
                epoch: 0,
                upstream: None,
                task: None,
                alive: watch::channel(()).0,
            }),
        });

        let homes = inner.homes.clone();
        let active = blocking(move || match homes.active() {
            Some(entry) => {
                let key = homes.key(&entry.home.hub);
                Ok(Some((entry, key)))
            }
            None => Ok(None),
        })
        .await?;
        inner
            .retarget(active.map(|(entry, key)| (entry, key.ok())))
            .await;

        let accept = tokio::spawn(accept_loop(listener, inner.clone()));
        Ok(Self { inner, accept })
    }

    /// What the phone's system says about the network, each time the
    /// network the phone uses changes (Android's `ConnectivityManager`,
    /// iOS's `NWPathMonitor`), even when the kind is the same: a report is
    /// cheap, and iroh looks at its paths again on each.
    ///
    /// On mobile data the phone tries its home through its relays at once,
    /// sends nothing to a home-network address and asks nothing by
    /// multicast DNS (an attempt under way stops); a connection made on the
    /// home network is dropped at once for a fresh attempt rather than left
    /// to time out. A report of the home's kind of network never drops a
    /// connection.
    pub fn set_network(&self, kind: NetworkKind) {
        self.inner.network.send_modify(|report| {
            report.kind = kind;
            report.seq = report.seq.wrapping_add(1);
        });
    }

    /// The home on screen now, for a command the person is asking for.
    pub fn home_on_screen(&self) -> HomeOnScreen {
        HomeOnScreen(self.inner.target().epoch)
    }

    /// Sends one command to `home` (still on screen) from the app's own
    /// code, confirmed by the phone's own prompt as `confirmation` says,
    /// and returns the home's result (`POST /api/v1/commands` with
    /// [`CONFIRMED_BY_HEADER`]). Nothing the page sends can carry that
    /// header (`forwardable_request_headers`), so on a phone only this
    /// says the prompt was passed. The state change arrives on the page's
    /// WebSocket, as for any command.
    pub async fn send_confirmed_command(
        &self,
        request: &CommandRequest,
        confirmation: Confirmation,
        home: HomeOnScreen,
    ) -> Result<CommandResult, CommandSendError> {
        let value = confirmation
            .header_value()
            .ok_or(CommandSendError::NotConfirmed)?;
        let body = serde_json::to_vec(request).map_err(|_| CommandSendError::NotConfirmed)?;
        let (status, _, bytes) = self
            .app_request(
                home,
                "/api/v1/commands",
                Some(HeaderValue::from_static(value)),
                body,
            )
            .await?;
        match status {
            StatusCode::OK => {}
            // An older home: no such route (or not for this phone's role
            // table yet). It ran nothing.
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => {
                return Err(CommandSendError::TooOld);
            }
            status if status.is_client_error() => return Err(CommandSendError::Refused),
            _ => return Err(CommandSendError::NoAnswer),
        }
        let result: CommandResult =
            serde_json::from_slice(&bytes).map_err(|_| CommandSendError::NoAnswer)?;
        if result.request_id != request.request_id {
            return Err(CommandSendError::NoAnswer);
        }
        Ok(result)
    }

    /// Asks `home` (still on screen) whether this phone may tie its check
    /// before a sensitive command to the faces and fingers set up now:
    /// only at home, a member's or an admin's phone, and with the settings
    /// PIN when `pin` is given (`POST /api/v1/phone-check`; the app's own
    /// code, like [`PhoneProxy::send_confirmed_command`]).
    pub async fn ask_phone_check(
        &self,
        pin: Option<&str>,
        home: HomeOnScreen,
    ) -> Result<(), PhoneCheckError> {
        let body = serde_json::to_vec(&PhoneCheck { pin }).map_err(|_| PhoneCheckError::NotSent)?;
        let (status, retry_after, bytes) = self
            .app_request(home, "/api/v1/phone-check", None, body)
            .await
            .map_err(|error| match error {
                CommandSendError::NoAnswer => PhoneCheckError::NoAnswer,
                _ => PhoneCheckError::NotSent,
            })?;
        match status {
            StatusCode::OK => Ok(()),
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => Err(PhoneCheckError::TooOld),
            status if status.is_client_error() => {
                let refused: Refusal = serde_json::from_slice(&bytes).unwrap_or(Refusal {
                    error: String::new(),
                });
                Err(PhoneCheckError::Refused {
                    error: refused.error,
                    retry_after,
                })
            }
            _ => Err(PhoneCheckError::NoAnswer),
        }
    }

    /// One request from the app's own code to `home` (still on screen),
    /// `POST uri` with a JSON body and, if any, the header that says the
    /// phone's prompt confirmed it. The home's status, its `Retry-After`
    /// in seconds if any, and its body; or why it went nowhere
    /// ([`CommandSendError::NoAnswer`] once it may have arrived).
    async fn app_request(
        &self,
        home: HomeOnScreen,
        uri: &'static str,
        confirmed_by: Option<HeaderValue>,
        body: Vec<u8>,
    ) -> Result<(StatusCode, Option<u64>, Bytes), CommandSendError> {
        let inner = &self.inner;
        // Another home on screen since: `NoHome`.
        let upstream = inner.upstream(home.0).map_err(CommandSendError::from)?;
        let limits = &inner.limits;
        let place = inner.streams.clone().acquire_owned();
        let place = match tokio::time::timeout(limits.wait_for_home, place).await {
            Ok(Ok(place)) => place,
            _ => return Err(CommandSendError::Busy),
        };
        let tunnel: Tunnel = upstream
            .open(limits.wait_for_home)
            .await
            .map_err(CommandSendError::from)?;
        let mut builder = hyper::client::conn::http1::Builder::new();
        builder
            .max_headers(limits.max_headers)
            .max_header_size(limits.max_header_bytes)
            .max_buf_size(limits.max_header_bytes.max(MIN_BUF));
        let (mut sender, connection) = builder
            .handshake(TokioIo::new(tunnel))
            .await
            .map_err(|_| CommandSendError::Unreachable)?;
        tokio::spawn(async move {
            let _place = place;
            let _ = connection.await;
        });
        let mut out = Request::new(full(Bytes::from(body)));
        *out.method_mut() = Method::POST;
        *out.uri_mut() = Uri::from_static(uri);
        let headers = out.headers_mut();
        if let Ok(host) = HeaderValue::from_str(&inner.addr.to_string()) {
            headers.insert(HOST, host);
        }
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(value) = confirmed_by {
            headers.insert(CONFIRMED_BY_HEADER, value);
        }
        // From here on the request may have reached the home: whatever goes
        // wrong is "no answer", never "nothing was sent".
        let response = tokio::time::timeout(limits.response_timeout, sender.send_request(out))
            .await
            .map_err(|_| CommandSendError::NoAnswer)?
            .map_err(|_| CommandSendError::NoAnswer)?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok());
        let bytes = Limited::new(response.into_body(), limits.max_response_body)
            .collect()
            .await
            .map_err(|_| CommandSendError::NoAnswer)?
            .to_bytes();
        Ok((status, retry_after, bytes))
    }

    /// Where the proxy listens (`127.0.0.1:<port>`).
    pub fn addr(&self) -> SocketAddr {
        self.inner.addr
    }

    /// The proxy's own origin, `http://127.0.0.1:<port>`.
    pub fn origin(&self) -> String {
        format!("http://{}", self.inner.addr)
    }

    /// A fresh one-time sign-in URL (single use, valid for
    /// [`LOGIN_CODE_TTL`]): open the WebView there.
    pub fn login_url(&self) -> Result<LoginUrl, ProxyError> {
        let code = self.inner.sessions.issue_code(Instant::now())?;
        Ok(LoginUrl(format!("{}{}", self.origin(), code.login_path())))
    }

    /// The active home and how it is going, as it changes.
    pub fn status(&self) -> watch::Receiver<LinkStatus> {
        self.inner.status.subscribe()
    }

    /// The homes this proxy works with.
    pub fn homes(&self) -> &Arc<Homes> {
        &self.inner.homes
    }

    /// Makes `hub` the active home (or none), re-targets the proxy and
    /// ends every session and open connection: the WebView signs in again
    /// with a new [`PhoneProxy::login_url`].
    pub async fn switch_home(&self, hub: Option<EndpointId>) -> Result<(), ProxyError> {
        let homes = self.inner.homes.clone();
        let next = blocking(move || {
            homes.set_active(hub.as_ref())?;
            let Some(hub) = hub else {
                return Ok(None);
            };
            let entry = homes.get(&hub).ok_or(HomesError::NotFound)?;
            let key = homes.key(&hub).ok();
            Ok(Some((entry, key)))
        })
        .await?;
        self.inner.retarget(next).await;
        Ok(())
    }

    /// "Remove this home": stops using it if it is active, then deletes
    /// this phone's key for it and its entry.
    pub async fn remove_home(&self, hub: EndpointId) -> Result<(), ProxyError> {
        let active = self.inner.status.borrow().hub == Some(hub);
        if active {
            self.inner.retarget(None).await;
        }
        let homes = self.inner.homes.clone();
        blocking(move || homes.remove(&hub)).await?;
        Ok(())
    }

    /// Stops listening, ends every connection and hangs up on the home.
    pub async fn shutdown(&self) {
        self.accept.abort();
        self.inner.retarget(None).await;
    }
}

impl Drop for PhoneProxy {
    fn drop(&mut self) {
        self.accept.abort();
        let mut target = self.inner.target();
        if let Some(task) = target.task.take() {
            task.abort();
        }
        target.upstream = None;
        target.alive = watch::channel(()).0;
    }
}

/// Runs a store operation off the async threads.
async fn blocking<T: Send + 'static>(
    op: impl FnOnce() -> Result<T, HomesError> + Send + 'static,
) -> Result<T, ProxyError> {
    match tokio::task::spawn_blocking(op).await {
        Ok(result) => Ok(result?),
        Err(err) => Err(ProxyError::Homes(HomesError::Io(std::io::Error::other(
            err,
        )))),
    }
}

impl Inner {
    fn target(&self) -> MutexGuard<'_, Target> {
        self.target.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Points the proxy at another home (or none). `key: None`: the key is
    /// lost ("Add this phone again").
    async fn retarget(&self, next: Option<(HomeEntry, Option<SecretKey>)>) {
        let (old_upstream, old_task) = {
            let mut target = self.target();
            // Everyone signs in again, and nothing of the previous home
            // stays open: its connections watch `alive`.
            self.sessions.end_all();
            target.epoch += 1;
            target.alive = watch::channel(()).0;
            let epoch = target.epoch;
            let old = (target.upstream.take(), target.task.take());
            let (hub, state) = match &next {
                None => (None, LinkState::NoHome),
                Some((entry, None)) => (Some(entry.home.hub), LinkState::AddAgain),
                Some((entry, Some(_))) => (Some(entry.home.hub), LinkState::Connecting),
            };
            self.status.send_replace(LinkStatus {
                hub,
                state,
                long_way: false,
                epoch,
            });
            if let Some((entry, Some(key))) = next {
                let (upstream, task) = Upstream::start(
                    entry.home,
                    key,
                    epoch,
                    self.status.clone(),
                    self.homes.clone(),
                    Settings {
                        client: self.client.clone(),
                        connect_timeout: self.connect_timeout,
                        retry: self.retry,
                        now: self.now.clone(),
                        finder: self.finder.clone(),
                        lookup_timeout: self.lookup_timeout,
                        lookup_retry: self.lookup_retry,
                        head_start: self.head_start,
                        relay_patience: self.relay_patience,
                        relay_slow_retry: self.relay_slow_retry,
                        network: self.network.subscribe(),
                        measure: self.measure,
                    },
                );
                target.upstream = Some(upstream);
                target.task = Some(task);
            }
            old
        };
        if let Some(task) = old_task {
            task.abort();
        }
        if let Some(upstream) = old_upstream {
            upstream.stop().await;
        }
    }

    fn epoch(&self) -> (u64, watch::Receiver<()>) {
        let target = self.target();
        (target.epoch, target.alive.subscribe())
    }

    /// The active home's link, for a connection accepted in `epoch`.
    fn upstream(&self, epoch: u64) -> Result<Arc<Upstream>, Unavailable> {
        let target = self.target();
        if target.epoch != epoch {
            return Err(Unavailable::NoHome);
        }
        match &target.upstream {
            Some(upstream) => Ok(upstream.clone()),
            None if self.status.borrow().state == LinkState::AddAgain => {
                Err(Unavailable::NotPaired)
            }
            None => Err(Unavailable::NoHome),
        }
    }

    fn host_ok(&self, headers: &HeaderMap) -> bool {
        header_in(headers, &HOST, &self.hosts)
    }

    /// Browsers send `Origin` on every cross-origin request and every
    /// WebSocket handshake; same-origin GETs may omit it.
    fn origin_ok(&self, headers: &HeaderMap) -> bool {
        !headers.contains_key(ORIGIN) || header_in(headers, &ORIGIN, &self.origins)
    }
}

/// A request another site started, as the browser reports it. A page on
/// another local port is "same-site" (sites ignore ports): its top-level
/// navigations carry the `SameSite=Strict` cookie and no `Origin`, so this
/// is what tells them apart from the app's own requests ("same-origin")
/// and the app opening the sign-in URL ("none"). Older engines that send
/// no `Sec-Fetch-Site` still meet the other checks.
fn from_another_site(headers: &HeaderMap) -> bool {
    headers
        .get_all(HeaderName::from_static("sec-fetch-site"))
        .iter()
        .any(|value| {
            value
                .to_str()
                .map_or(true, |value| !matches!(value, "same-origin" | "none"))
        })
}

fn header_in(headers: &HeaderMap, name: &HeaderName, allowed: &[String]) -> bool {
    let mut values = headers.get_all(name).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        // Missing, or sent twice: not ours.
        return false;
    };
    value
        .to_str()
        .is_ok_and(|value| allowed.iter().any(|ok| ok.eq_ignore_ascii_case(value)))
}

/// `scheme://host[:port]`, lowercased, local hosts only.
fn normalize_origin(origin: &str) -> Option<String> {
    let normalized = origin.trim().trim_end_matches('/').to_ascii_lowercase();
    let (scheme, authority) = normalized.split_once("://")?;
    let host = match authority.strip_prefix('[') {
        Some(rest) => rest.split_once(']').map_or("", |(host, _)| host),
        None => match authority.rsplit_once(':') {
            Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
            _ => authority,
        },
    };
    let local = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    let ok =
        matches!(scheme, "http" | "https") && !authority.contains(['/', '?', '#', '@']) && local;
    ok.then_some(normalized)
}

async fn accept_loop(listener: TcpListener, inner: Arc<Inner>) {
    loop {
        let tcp = match listener.accept().await {
            Ok((tcp, _)) => tcp,
            Err(err) => {
                // Out of file descriptors and the like: do not spin.
                tracing::debug!("could not accept a connection: {err}");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Ok(permit) = inner.connections.clone().try_acquire_owned() else {
            tracing::debug!("too many connections; closing a new one");
            continue;
        };
        let _ = tcp.set_nodelay(true);
        let (epoch, alive) = inner.epoch();
        tokio::spawn(serve(inner.clone(), tcp, permit, epoch, alive));
    }
}

/// One TCP connection from the WebView.
struct Conn {
    inner: Arc<Inner>,
    epoch: u64,
    alive: watch::Receiver<()>,
    permit: Arc<OwnedSemaphorePermit>,
    /// This connection's stream to the home, opened on its first `/api/*`
    /// request and used for the next ones.
    home: tokio::sync::Mutex<Option<SendRequest<Body>>>,
}

async fn serve(
    inner: Arc<Inner>,
    tcp: TcpStream,
    permit: OwnedSemaphorePermit,
    epoch: u64,
    alive: watch::Receiver<()>,
) {
    let limits = inner.limits.clone();
    let conn = Arc::new(Conn {
        inner,
        epoch,
        alive: alive.clone(),
        permit: Arc::new(permit),
        home: tokio::sync::Mutex::new(None),
    });
    let service = service_fn(move |request| {
        let conn = conn.clone();
        async move { Ok::<_, Infallible>(conn.handle(request).await) }
    });
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(limits.header_read_timeout)
        .max_headers(limits.max_headers)
        .max_header_size(limits.max_header_bytes)
        .max_buf_size(limits.max_header_bytes.max(MIN_BUF));
    let served = builder
        .serve_connection(TokioIo::new(tcp), service)
        .with_upgrades();
    ended_or(alive, served).await;
}

/// hyper's smallest buffer.
const MIN_BUF: usize = 8192;

/// Runs `work` until it finishes or the epoch it belongs to ends.
async fn ended_or<T>(mut alive: watch::Receiver<()>, work: impl Future<Output = T>) {
    tokio::select! {
        _ = work => {}
        // Only ever an error: the sender is dropped, never used.
        _ = alive.changed() => {}
    }
}

impl Conn {
    async fn handle(&self, request: Request<Incoming>) -> Response<Body> {
        let mut response = self.route(request).await;
        let headers = response.headers_mut();
        headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
        response
    }

    async fn route(&self, request: Request<Incoming>) -> Response<Body> {
        let inner = &self.inner;
        if request.method() == Method::CONNECT || request.method() == Method::TRACE {
            return refuse(StatusCode::METHOD_NOT_ALLOWED);
        }
        if !inner.host_ok(request.headers()) || !inner.origin_ok(request.headers()) {
            tracing::debug!("refused a request: not this origin");
            return refuse(StatusCode::FORBIDDEN);
        }
        let path = request.uri().path();
        let api = is_api(path);
        if api && from_another_site(request.headers()) {
            tracing::debug!("refused a request started by another site");
            return refuse(StatusCode::FORBIDDEN);
        }
        if path == LOGIN_PATH {
            return self.login(&request);
        }
        if api {
            if !inner.sessions.check(request.headers()) {
                tracing::debug!("refused a request without a session");
                return refuse(StatusCode::UNAUTHORIZED);
            }
            return self.forward(request).await;
        }
        self.ui(request.method(), request.uri())
    }

    /// `GET /api/v1/session?code=…`: never forwarded.
    fn login(&self, request: &Request<Incoming>) -> Response<Body> {
        if request.method() != Method::GET {
            return refuse(StatusCode::METHOD_NOT_ALLOWED);
        }
        let session = request
            .uri()
            .query()
            .and_then(session::code_param)
            .and_then(|code| self.inner.sessions.redeem(code, Instant::now()));
        let Some(session) = session else {
            return refuse(StatusCode::UNAUTHORIZED);
        };
        let Ok(cookie) = HeaderValue::from_str(&session::session_cookie(&session)) else {
            return refuse(StatusCode::INTERNAL_SERVER_ERROR);
        };
        let mut response = empty(StatusCode::SEE_OTHER);
        let headers = response.headers_mut();
        headers.insert(SET_COOKIE, cookie);
        headers.insert(LOCATION, HeaderValue::from_static("/"));
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }

    fn ui(&self, method: &Method, uri: &Uri) -> Response<Body> {
        if method != Method::GET && method != Method::HEAD {
            let mut response = empty(StatusCode::METHOD_NOT_ALLOWED);
            response
                .headers_mut()
                .insert(ALLOW, HeaderValue::from_static("GET, HEAD"));
            return response;
        }
        let Some(path) = ui::checked_path(uri.path()) else {
            return empty(StatusCode::NOT_FOUND);
        };
        let source = &self.inner.ui;
        let found = match source.get(&path) {
            Some(file) => Some((path, file)),
            // A client-side route, not a missing file.
            None if !ui::names_a_file(&path) => source
                .get(ui::INDEX)
                .map(|file| (ui::INDEX.to_owned(), file)),
            None => None,
        };
        let Some((path, file)) = found else {
            return empty(StatusCode::NOT_FOUND);
        };
        let Ok(content_type) = HeaderValue::from_str(&file.mime) else {
            return empty(StatusCode::INTERNAL_SERVER_ERROR);
        };
        // Vite fingerprints everything under `assets/`.
        let cache = if path.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        let mut response = Response::new(full(file.bytes));
        let headers = response.headers_mut();
        headers.insert(CONTENT_TYPE, content_type);
        headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache));
        headers.insert(CONTENT_SECURITY_POLICY, self.inner.ui_csp.clone());
        response
    }

    /// `/api/*`, session already checked.
    async fn forward(&self, mut request: Request<Incoming>) -> Response<Body> {
        let Some(target) = api_target(request.uri()) else {
            return empty(StatusCode::NOT_FOUND);
        };
        let limits = &self.inner.limits;
        if declared_length(request.headers()).is_some_and(|len| len > limits.max_request_body) {
            return refuse(StatusCode::PAYLOAD_TOO_LARGE);
        }
        let upstream = match self.inner.upstream(self.epoch) {
            Ok(upstream) => upstream,
            Err(why) => return unavailable(why),
        };
        let websocket = wants_websocket(request.headers());
        let client_upgrade = websocket.then(|| hyper::upgrade::on(&mut request));
        let (parts, body) = request.into_parts();
        let mut headers = forwardable_request_headers(&parts.headers);
        let body: Body = if websocket {
            headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
            headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
            empty_body()
        } else {
            Limited::new(body, limits.max_request_body).boxed()
        };
        let mut out = Request::new(body);
        *out.method_mut() = parts.method;
        *out.uri_mut() = target;
        *out.version_mut() = Version::HTTP_11;
        *out.headers_mut() = headers;

        let sent = match client_upgrade {
            Some(_) => self
                .send_on_new_stream(&upstream, out)
                .await
                .map(|(response, stream)| (response, Some(stream))),
            None => self.send(&upstream, out).await.map(|r| (r, None)),
        };
        let (mut response, stream) = match sent {
            Ok(sent) => sent,
            Err(failure) => return failure.response(),
        };
        if let Some(client_upgrade) = client_upgrade {
            if response.status() != StatusCode::SWITCHING_PROTOCOLS {
                return self.answer(response);
            }
            if !wants_websocket_response(response.headers()) {
                return refuse(StatusCode::BAD_GATEWAY);
            }
            let home_upgrade = hyper::upgrade::on(&mut response);
            let reply = switching_protocols(response.headers());
            let permit = self.permit.clone();
            let alive = self.alive.clone();
            tokio::spawn(async move {
                // The connection's place and the stream's, for as long as
                // the socket stays open.
                let _held = (permit, stream);
                let pipe = async {
                    let (webview, home) = tokio::try_join!(client_upgrade, home_upgrade)?;
                    let mut webview = TokioIo::new(webview);
                    let mut home = TokioIo::new(home);
                    let _ = tokio::io::copy_bidirectional(&mut webview, &mut home).await;
                    Ok::<_, hyper::Error>(())
                };
                ended_or(alive, pipe).await;
            });
            return reply;
        }
        if response.status() == StatusCode::SWITCHING_PROTOCOLS {
            // Nobody asked for it.
            return refuse(StatusCode::BAD_GATEWAY);
        }
        self.answer(response)
    }

    /// Sends on this connection's stream to the home, opening it first if
    /// there is none (or it ended). A request the stream never took is
    /// sent once more on a fresh one.
    async fn send(
        &self,
        upstream: &Upstream,
        request: Request<Body>,
    ) -> Result<Response<Incoming>, Failure> {
        let mut slot = self.home.lock().await;
        let mut request = request;
        for _ in 0..2 {
            let reusable = slot.as_ref().is_some_and(|sender| !sender.is_closed());
            if !reusable {
                *slot = Some(self.open(upstream, false).await?.0);
            }
            let Some(sender) = slot.as_mut() else {
                return Err(Failure::BadGateway);
            };
            if sender.ready().await.is_err() {
                *slot = None;
                continue;
            }
            let pending = sender.try_send_request(request);
            match tokio::time::timeout(self.inner.limits.response_timeout, pending).await {
                Ok(Ok(response)) => return Ok(response),
                Ok(Err(mut err)) => {
                    *slot = None;
                    match err.take_message() {
                        Some(unsent) => request = unsent,
                        None => return Err(Failure::from_hyper(err.error())),
                    }
                }
                Err(_) => {
                    *slot = None;
                    return Err(Failure::Timeout);
                }
            }
        }
        Err(Failure::BadGateway)
    }

    /// A WebSocket handshake: on a stream of its own, which it keeps.
    async fn send_on_new_stream(
        &self,
        upstream: &Upstream,
        request: Request<Body>,
    ) -> Result<(Response<Incoming>, OwnedSemaphorePermit), Failure> {
        let (mut sender, stream) = self.open(upstream, true).await?;
        let Some(stream) = stream else {
            return Err(Failure::BadGateway);
        };
        match tokio::time::timeout(
            self.inner.limits.response_timeout,
            sender.send_request(request),
        )
        .await
        {
            Ok(Ok(response)) => Ok((response, stream)),
            Ok(Err(err)) => Err(Failure::from_hyper(&err)),
            Err(_) => Err(Failure::Timeout),
        }
    }

    /// A new stream to the home, with HTTP/1.1 on it. Its place among
    /// [`Limits::max_streams`] is held by the task driving it, or, for an
    /// upgrade, handed back to keep with the socket.
    async fn open(
        &self,
        upstream: &Upstream,
        upgrades: bool,
    ) -> Result<(SendRequest<Body>, Option<OwnedSemaphorePermit>), Failure> {
        let limits = &self.inner.limits;
        let place = self.inner.streams.clone().acquire_owned();
        let place = match tokio::time::timeout(limits.wait_for_home, place).await {
            Ok(Ok(place)) => place,
            _ => return Err(Failure::Busy),
        };
        let tunnel: Tunnel = upstream
            .open(limits.wait_for_home)
            .await
            .map_err(Failure::Unavailable)?;
        let mut builder = hyper::client::conn::http1::Builder::new();
        builder
            .max_headers(limits.max_headers)
            .max_header_size(limits.max_header_bytes)
            .max_buf_size(limits.max_header_bytes.max(MIN_BUF));
        let (sender, connection) = builder
            .handshake(TokioIo::new(tunnel))
            .await
            .map_err(|_| Failure::BadGateway)?;
        let alive = self.alive.clone();
        if upgrades {
            tokio::spawn(ended_or(alive, connection.with_upgrades()));
            Ok((sender, Some(place)))
        } else {
            tokio::spawn(async move {
                let _place = place;
                ended_or(alive, connection).await;
            });
            Ok((sender, None))
        }
    }

    /// The home's answer, filtered for the WebView.
    fn answer(&self, response: Response<Incoming>) -> Response<Body> {
        let (parts, body) = response.into_parts();
        let limit = self.inner.limits.max_response_body;
        if declared_length(&parts.headers).is_some_and(|len| len > limit) {
            return refuse(StatusCode::BAD_GATEWAY);
        }
        let mut out = Response::new(Limited::new(body, limit).boxed());
        *out.status_mut() = parts.status;
        let headers = out.headers_mut();
        for name in FROM_HOME {
            for value in parts.headers.get_all(&name) {
                headers.append(name.clone(), value.clone());
            }
        }
        match parts.headers.get(CONTENT_TYPE) {
            Some(value) => {
                headers.insert(CONTENT_TYPE, safe_content_type(value));
            }
            None if !parts.headers.contains_key(CONTENT_LENGTH)
                || declared_length(&parts.headers).is_some_and(|len| len > 0) =>
            {
                headers.insert(
                    CONTENT_TYPE,
                    HeaderValue::from_static("application/octet-stream"),
                );
            }
            None => {}
        }
        headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(API_CSP));
        out
    }
}

/// Headers a home's answer may carry to the WebView (besides
/// `Content-Type`, which is checked). Nothing that sets state on the app's
/// origin or sends it elsewhere: no `Set-Cookie`, `Location`, `Refresh`,
/// `Link`, CORS or policy headers.
const FROM_HOME: [HeaderName; 12] = [
    ACCEPT_RANGES,
    ALLOW,
    CACHE_CONTROL,
    CONTENT_LANGUAGE,
    CONTENT_LENGTH,
    CONTENT_RANGE,
    ETAG,
    EXPIRES,
    LAST_MODIFIED,
    PRAGMA,
    RETRY_AFTER,
    VARY,
];

/// Content types the WebView may get from a home as they are; anything
/// else (HTML, scripts, SVG, XML, …) becomes plain bytes.
fn safe_content_type(value: &HeaderValue) -> HeaderValue {
    let essence = value
        .to_str()
        .ok()
        .and_then(|value| value.split(';').next())
        .map(|essence| essence.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let safe = matches!(
        essence.as_str(),
        "application/json"
            | "text/plain"
            | "text/event-stream"
            | "application/octet-stream"
            | "image/jpeg"
            | "image/png"
            | "image/webp"
            | "image/gif"
    ) || (essence.starts_with("application/") && essence.ends_with("+json"));
    if safe {
        value.clone()
    } else {
        HeaderValue::from_static("application/octet-stream")
    }
}

/// What the WebView's request may carry to the home: everything but the
/// cookie, hop-by-hop headers, whatever `Connection` names, and every
/// `vesta-` header: those are the app's own to send
/// ([`PhoneProxy::send_confirmed_command`]), never the page's.
fn forwardable_request_headers(headers: &HeaderMap) -> HeaderMap {
    let named: Vec<String> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .collect();
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        let hop_by_hop = matches!(
            name.as_str(),
            "connection"
                | "keep-alive"
                | "proxy-connection"
                | "proxy-authorization"
                | "proxy-authenticate"
                | "upgrade"
        ) || *name == TE
            || *name == TRAILER
            || *name == TRANSFER_ENCODING;
        let reserved = name.as_str().starts_with(RESERVED_PREFIX);
        if *name == COOKIE
            || hop_by_hop
            || reserved
            || named.iter().any(|token| token == name.as_str())
        {
            continue;
        }
        out.append(name.clone(), value.clone());
    }
    out
}

fn has_token(headers: &HeaderMap, name: &HeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|item| item.trim().eq_ignore_ascii_case(token))
}

fn wants_websocket(headers: &HeaderMap) -> bool {
    has_token(headers, &CONNECTION, "upgrade") && has_token(headers, &UPGRADE, "websocket")
}

fn wants_websocket_response(headers: &HeaderMap) -> bool {
    wants_websocket(headers) && headers.contains_key(SEC_WEBSOCKET_ACCEPT)
}

/// The `101` for the WebView, with the home's handshake headers only.
fn switching_protocols(from_home: &HeaderMap) -> Response<Body> {
    let mut response = empty(StatusCode::SWITCHING_PROTOCOLS);
    let headers = response.headers_mut();
    headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
    headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
    for name in [
        SEC_WEBSOCKET_ACCEPT,
        SEC_WEBSOCKET_PROTOCOL,
        SEC_WEBSOCKET_EXTENSIONS,
    ] {
        if let Some(value) = from_home.get(&name) {
            headers.insert(name, value.clone());
        }
    }
    response
}

fn is_api(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
}

/// The URI to send to the home: origin-form, path checked like the UI's
/// (no `.`/`..`/empty segments, backslashes or control characters, also
/// when percent-encoded), so a path cannot climb out of `/api`.
fn api_target(uri: &Uri) -> Option<Uri> {
    let path = uri.path();
    let decoded = percent_decode_str(path).decode_utf8().ok()?;
    let rest = decoded.strip_prefix("/api")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if !rest.is_empty() {
        let segments = rest.strip_prefix('/')?;
        let valid = segments.split('/').all(|segment| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && !segment.contains('\\')
                && !segment.chars().any(char::is_control)
        });
        if !valid {
            return None;
        }
    }
    let target = match uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    };
    target.parse().ok()
}

fn declared_length(headers: &HeaderMap) -> Option<usize> {
    headers
        .get(CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Why a request got no answer from the home.
enum Failure {
    Unavailable(Unavailable),
    /// Every stream to the home is in use.
    Busy,
    BadGateway,
    Timeout,
    TooLarge,
}

impl Failure {
    fn from_hyper(err: &hyper::Error) -> Self {
        let mut source: Option<&(dyn std::error::Error + 'static)> = Some(err);
        while let Some(cause) = source {
            if cause.is::<LengthLimitError>() {
                return Self::TooLarge;
            }
            source = cause.source();
        }
        Self::BadGateway
    }

    fn response(self) -> Response<Body> {
        match self {
            Self::Unavailable(why) => unavailable(why),
            Self::Busy => {
                let mut response = refuse(StatusCode::SERVICE_UNAVAILABLE);
                response
                    .headers_mut()
                    .insert(RETRY_AFTER, HeaderValue::from_static("1"));
                response
            }
            Self::BadGateway => refuse(StatusCode::BAD_GATEWAY),
            Self::Timeout => refuse(StatusCode::GATEWAY_TIMEOUT),
            Self::TooLarge => refuse(StatusCode::PAYLOAD_TOO_LARGE),
        }
    }
}

fn unavailable(why: Unavailable) -> Response<Body> {
    match why {
        Unavailable::NoHome => empty(StatusCode::SERVICE_UNAVAILABLE),
        Unavailable::Unreachable => {
            let mut response = empty(StatusCode::SERVICE_UNAVAILABLE);
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from_static("5"));
            response
        }
        Unavailable::NotPaired => empty(StatusCode::GONE),
    }
}

fn empty_body() -> Body {
    Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed()
}

fn full(bytes: Bytes) -> Body {
    Full::new(bytes).map_err(|never| match never {}).boxed()
}

/// A bodiless answer the proxy makes itself.
fn empty(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(empty_body());
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A refusal: bodiless, and the connection is closed after it.
fn refuse(status: StatusCode) -> Response<Body> {
    let mut response = empty(status);
    response
        .headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("close"));
    response
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn api_paths_cannot_climb_out() {
        let target = |uri: &str| api_target(&uri.parse().unwrap()).map(|u| u.to_string());
        assert_eq!(
            target("/api/v1/devices").as_deref(),
            Some("/api/v1/devices")
        );
        assert_eq!(target("/api/v1/ws?x=1").as_deref(), Some("/api/v1/ws?x=1"));
        assert_eq!(
            target("http://example.com/api/v1/x").as_deref(),
            Some("/api/v1/x"),
            "absolute-form becomes origin-form"
        );
        for bad in [
            "/api/../index.html",
            "/api/v1/%2e%2e/%2e%2e/index.html",
            "/api/v1/..%2f..%2fx",
            "/api//v1",
            "/api/./v1",
            "/api/v1\\..\\x",
            "/api/%00",
            "/apix",
        ] {
            assert_eq!(target(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_harmless_content_types_pass() {
        let check = |value: &'static str| {
            safe_content_type(&HeaderValue::from_static(value))
                .to_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(check("application/json"), "application/json");
        assert_eq!(
            check("text/plain; charset=utf-8"),
            "text/plain; charset=utf-8"
        );
        assert_eq!(
            check("application/problem+json"),
            "application/problem+json"
        );
        assert_eq!(check("image/jpeg"), "image/jpeg");
        for bad in [
            "text/html",
            "TEXT/HTML; charset=utf-8",
            "application/javascript",
            "text/javascript",
            "image/svg+xml",
            "application/xhtml+xml",
            "text/xml",
            "multipart/x-mixed-replace",
        ] {
            assert_eq!(check(bad), "application/octet-stream", "{bad}");
        }
    }

    #[test]
    fn the_cookie_and_hop_by_hop_headers_stay_behind() {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("127.0.0.1:1"));
        headers.append(COOKIE, HeaderValue::from_static("vesta_session=secret"));
        headers.append(COOKIE, HeaderValue::from_static("other=1"));
        headers.insert(
            CONNECTION,
            HeaderValue::from_static("keep-alive, x-private"),
        );
        headers.insert("x-private", HeaderValue::from_static("1"));
        headers.insert("keep-alive", HeaderValue::from_static("timeout=5"));
        headers.insert(TE, HeaderValue::from_static("trailers"));
        headers.insert(UPGRADE, HeaderValue::from_static("h2c"));
        headers.insert("if-match", HeaderValue::from_static("\"3\""));
        let out = forwardable_request_headers(&headers);
        assert!(out.get(COOKIE).is_none());
        for gone in ["connection", "x-private", "keep-alive", "te", "upgrade"] {
            assert!(out.get(gone).is_none(), "{gone}");
        }
        assert!(out.get(HOST).is_some());
        assert!(out.get("if-match").is_some());
    }

    #[test]
    fn extra_origins_must_be_local() {
        assert_eq!(
            normalize_origin("http://LOCALHOST:1420/").as_deref(),
            Some("http://localhost:1420")
        );
        assert!(normalize_origin("http://[::1]:5173").is_some());
        for bad in [
            "localhost:1420",
            "ftp://localhost:1420",
            "http://example.com",
            "http://192.0.2.10:5173",
            "http://localhost:1420/app",
            "http://user@localhost:1420",
            "http://evil.localhost:1420",
        ] {
            assert_eq!(normalize_origin(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_header_sent_twice_is_not_trusted() {
        let allowed = ["127.0.0.1:8000".to_owned()];
        let mut headers = HeaderMap::new();
        headers.append(HOST, HeaderValue::from_static("127.0.0.1:8000"));
        assert!(header_in(&headers, &HOST, &allowed));
        headers.append(HOST, HeaderValue::from_static("127.0.0.1:8000"));
        assert!(!header_in(&headers, &HOST, &allowed));
        assert!(!header_in(&HeaderMap::new(), &HOST, &allowed));
    }
}
