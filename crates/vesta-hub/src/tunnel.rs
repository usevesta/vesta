//! The API for paired phones, served on the streams the link hands over
//! (`docs/architecture/pairing.md`, "Connecting after pairing").
//!
//! - Each stream is one HTTP/1.1 connection (keep-alive and WebSocket
//!   upgrades), served by hyper with the same routes as the loopback
//!   listener ([`crate::api::router`]) but none of its loopback parts: no
//!   session cookie, no `Host`/`Origin` guard, no login route and no UI (a
//!   phone's app serves its own). The link has already authenticated the
//!   connection, so nothing here relies on what the phone puts in its
//!   headers.
//! - Every request gets an [`Identity`] for the phone that opened the
//!   stream, with its role **looked up for that request**; a phone that is
//!   no longer part of the home gets `401 not_paired` and the stream is
//!   closed. What each role may do is decided in `access.rs`.
//! - What a phone can make the Hub hold is bounded: [`MAX_STREAMS_PER_PHONE`]
//!   streams per phone and [`MAX_STREAMS`] in all (beyond that a stream is
//!   answered `503` and closed), [`HEADER_TIMEOUT`] to send a request's
//!   headers (which also ends a keep-alive connection that sits idle),
//!   [`MAX_HEADER_BYTES`] of headers, [`MAX_BODY_BYTES`] of body unless a
//!   route allows less, and [`REQUEST_TIMEOUT`] for a whole request. A
//!   WebSocket keeps its stream's place for as long as it is open.
//! - Removing a phone, or the end of a guest's time, cuts every stream it
//!   has open, upgraded WebSockets included: on the link's next event, and
//!   at the latest within [`SWEEP_EVERY`]. The link closes the phone's
//!   connections as well; this side does not depend on it.

use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::StatusCode;
use axum::http::header::{CONNECTION, HeaderValue};
use axum::middleware::{self, Next};
use axum::response::Response;
use futures_util::task::AtomicWaker;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::{Service as _, service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{MissedTickBehavior, interval, timeout};
use vesta_core::{PhoneLink, PhoneStream};

use crate::access::{self, Roles};
use crate::auth::{Identity, IdentityKind};
use crate::dashboard::error;
use crate::http::security_headers;

/// Streams one phone may have served at once. A WebView keeps about six
/// HTTP connections to an origin, plus the WebSocket.
pub(crate) const MAX_STREAMS_PER_PHONE: usize = 16;
/// Streams from all phones together: room for a household's phones with
/// the app open at once (an app's proxy only forwards the API, so it
/// rarely holds more than a few).
pub(crate) const MAX_STREAMS: usize = 128;
/// To send a request's headers, counted from when the Hub starts waiting
/// for them: a keep-alive connection idle for this long is closed too.
pub(crate) const HEADER_TIMEOUT: Duration = Duration::from_secs(30);
/// A whole request, body included. Longer than any route's own limit (the
/// slowest, adding things from an app, allows 90 s).
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// Request line and headers.
pub(crate) const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_HEADERS: usize = 64;
/// What hyper buffers per connection.
const MAX_BUF_BYTES: usize = 64 * 1024;
/// Largest request body on a route that does not set its own (smaller or
/// larger) limit.
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;
/// How often open streams are checked against the list of phones when the
/// link says nothing (a guest's time ending).
pub(crate) const SWEEP_EVERY: Duration = Duration::from_secs(1);
/// How long a busy answer may take before the stream is just dropped.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The answer to a stream beyond the limits.
const BUSY: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\n\
    content-type: application/json\r\ncontent-length: 16\r\nretry-after: 1\r\n\
    connection: close\r\n\r\n{\"error\":\"busy\"}";

/// Which phone opened the stream a request came on. Set by the stream
/// server on every request, never taken from anything the phone sends.
#[derive(Debug, Clone)]
struct Opened {
    phone_id: Arc<str>,
    /// The phone's connection came in from away.
    away: bool,
}

/// The routes for phones: `api` is [`crate::api::router`].
pub(crate) fn app(api: Router, roles: Roles) -> Router {
    // The last route layer runs first: who is calling, then what they may do.
    api.route_layer(middleware::from_fn(access::authorize))
        .route_layer(middleware::from_fn_with_state(roles, identify))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::map_response(security_headers))
        .layer(middleware::from_fn(time_limit))
}

/// The identity layer for phones: the phone that opened the stream, with
/// its role as it is now.
async fn identify(State(roles): State<Roles>, mut request: Request, next: Next) -> Response {
    let opened = request.extensions().get::<Opened>().cloned();
    let away = opened.as_ref().is_some_and(|opened| opened.away);
    let phone_id = opened.map(|opened| opened.phone_id);
    let role = match &phone_id {
        Some(id) => roles.of_phone(id).await,
        None => None,
    };
    let (Some(id), Some(role)) = (phone_id, role) else {
        // Removed, or its time as a guest is over.
        let mut response = error(StatusCode::UNAUTHORIZED, "not_paired", None);
        response
            .headers_mut()
            .insert(CONNECTION, HeaderValue::from_static("close"));
        return response;
    };
    request.extensions_mut().insert(Identity {
        kind: IdentityKind::Phone {
            id: id.to_string(),
            away,
        },
        role,
    });
    next.run(request).await
}

async fn time_limit(request: Request, next: Next) -> Response {
    match timeout(REQUEST_TIMEOUT, next.run(request)).await {
        Ok(response) => response,
        Err(_) => {
            let mut response = error(StatusCode::REQUEST_TIMEOUT, "timeout", None);
            response
                .headers_mut()
                .insert(CONNECTION, HeaderValue::from_static("close"));
            response
        }
    }
}

/// Serves every stream from `streams` with `app` (from [`app`]) until the
/// link stops handing them out or the Hub shuts down.
pub(crate) async fn serve(
    mut streams: mpsc::Receiver<PhoneStream>,
    app: Router,
    link: Arc<dyn PhoneLink>,
    mut shutdown: watch::Receiver<bool>,
) {
    let roles = Roles::new(Some(Arc::clone(&link)));
    let open = Arc::new(Open::default());
    let mut events = Some(link.subscribe());
    let mut sweep = interval(SWEEP_EVERY);
    sweep.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            stream = streams.recv() => match stream {
                Some(stream) => admit(stream, &open, &app, &mut tasks),
                None => break,
            },
            event = next_event(&mut events), if events.is_some() => {
                if event {
                    cut_off_removed(&open, &roles).await;
                }
            }
            _ = sweep.tick() => cut_off_removed(&open, &roles).await,
            Some(_) = tasks.join_next() => {}
            _ = shutdown.changed() => break,
        }
    }
    open.cut_all();
}

/// `true` when the link said something (or too much to follow): check the
/// open streams. `false`, with `events` cleared, once the link is gone.
async fn next_event(events: &mut Option<broadcast::Receiver<vesta_core::LinkEvent>>) -> bool {
    let Some(receiver) = events.as_mut() else {
        return false;
    };
    match receiver.recv().await {
        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => true,
        Err(broadcast::error::RecvError::Closed) => {
            *events = None;
            false
        }
    }
}

fn admit(stream: PhoneStream, open: &Arc<Open>, app: &Router, tasks: &mut JoinSet<()>) {
    let phone_id: Arc<str> = Arc::from(stream.phone_id());
    let away = stream.is_from_away();
    match open.admit(&phone_id) {
        Some(slot) => {
            let io = Guarded { io: stream, slot };
            tasks.spawn(serve_stream(io, Opened { phone_id, away }, app.clone()));
        }
        None => {
            tracing::debug!("a phone opened more streams than the Hub serves at once");
            tasks.spawn(busy(stream));
        }
    }
}

async fn busy(mut stream: PhoneStream) {
    let answer = async {
        stream.write_all(BUSY).await?;
        stream.shutdown().await
    };
    let _ = timeout(BUSY_TIMEOUT, answer).await;
}

async fn serve_stream(io: Guarded, opened: Opened, app: Router) {
    let routes = TowerToHyperService::new(app);
    let service = service_fn(move |mut request: hyper::Request<Incoming>| {
        request.extensions_mut().insert(opened.clone());
        routes.call(request)
    });
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .max_header_size(MAX_HEADER_BYTES)
        .max_headers(MAX_HEADERS)
        .max_buf_size(MAX_BUF_BYTES)
        .keep_alive(true);
    let connection = http
        .serve_connection(TokioIo::new(io), service)
        .with_upgrades();
    if let Err(error) = connection.await {
        tracing::debug!(%error, "a phone's stream ended with an error");
    }
}

/// Checks every phone with open streams against the list of phones, and
/// cuts off the ones that are no longer part of the home.
async fn cut_off_removed(open: &Open, roles: &Roles) {
    for phone in open.phones() {
        if roles.of_phone(&phone).await.is_none() {
            tracing::info!("cut off a phone that is no longer part of this home");
            open.cut(&phone);
        }
    }
}

// ---------------------------------------------------------------------------
// Open streams: counted per phone, and cut off together
// ---------------------------------------------------------------------------

/// Ends one stream's I/O from outside, whichever task is using it (hyper,
/// or the WebSocket session it was upgraded to).
#[derive(Default)]
struct Cut {
    done: AtomicBool,
    reader: AtomicWaker,
    writer: AtomicWaker,
}

impl Cut {
    fn cut(&self) {
        self.done.store(true, Ordering::SeqCst);
        self.reader.wake();
        self.writer.wake();
    }

    fn is_cut(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct OpenState {
    next: u64,
    total: usize,
    phones: HashMap<Arc<str>, HashMap<u64, Arc<Cut>>>,
}

/// The streams being served, per phone.
#[derive(Default)]
struct Open(Mutex<OpenState>);

impl Open {
    fn lock(&self) -> MutexGuard<'_, OpenState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A place for one more stream of `phone`, if the limits allow it.
    fn admit(self: &Arc<Self>, phone: &Arc<str>) -> Option<Slot> {
        let mut state = self.lock();
        let of_phone = state.phones.get(phone).map_or(0, HashMap::len);
        if state.total >= MAX_STREAMS || of_phone >= MAX_STREAMS_PER_PHONE {
            return None;
        }
        let id = state.next;
        state.next += 1;
        state.total += 1;
        let cut = Arc::new(Cut::default());
        state
            .phones
            .entry(Arc::clone(phone))
            .or_default()
            .insert(id, Arc::clone(&cut));
        Some(Slot {
            open: Arc::clone(self),
            phone: Arc::clone(phone),
            id,
            cut,
        })
    }

    fn phones(&self) -> Vec<Arc<str>> {
        self.lock().phones.keys().cloned().collect()
    }

    fn cut(&self, phone: &str) {
        if let Some(streams) = self.lock().phones.get(phone) {
            for cut in streams.values() {
                cut.cut();
            }
        }
    }

    fn cut_all(&self) {
        for streams in self.lock().phones.values() {
            for cut in streams.values() {
                cut.cut();
            }
        }
    }
}

/// One stream's place; given back when its I/O is dropped (the HTTP
/// connection or the WebSocket ended).
struct Slot {
    open: Arc<Open>,
    phone: Arc<str>,
    id: u64,
    cut: Arc<Cut>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut state = self.open.lock();
        let Some(streams) = state.phones.get_mut(&self.phone) else {
            return;
        };
        let removed = streams.remove(&self.id).is_some();
        if streams.is_empty() {
            state.phones.remove(&self.phone);
        }
        if removed {
            state.total -= 1;
        }
    }
}

/// A phone's stream as hyper serves it: fails every read and write once
/// cut, and holds its [`Slot`] for as long as it exists.
struct Guarded {
    io: PhoneStream,
    slot: Slot,
}

fn cut_off() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "the phone is no longer part of this home",
    )
}

impl AsyncRead for Guarded {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        // Register first, then look: a cut in between still wakes us.
        this.slot.cut.reader.register(cx.waker());
        if this.slot.cut.is_cut() {
            return Poll::Ready(Err(cut_off()));
        }
        Pin::new(&mut this.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for Guarded {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.slot.cut.writer.register(cx.waker());
        if this.slot.cut.is_cut() {
            return Poll::Ready(Err(cut_off()));
        }
        Pin::new(&mut this.io).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.slot.cut.writer.register(cx.waker());
        if this.slot.cut.is_cut() {
            return Poll::Ready(Err(cut_off()));
        }
        Pin::new(&mut this.io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_are_counted_per_phone_and_in_all() {
        let open = Arc::new(Open::default());
        let busy: Arc<str> = Arc::from("phone-1");
        let held: Vec<Slot> = (0..MAX_STREAMS_PER_PHONE)
            .map(|_| open.admit(&busy).unwrap())
            .collect();
        assert!(open.admit(&busy).is_none(), "the busy phone waits");
        let other: Arc<str> = Arc::from("phone-2");
        let more = open.admit(&other).unwrap();
        assert_eq!(open.phones().len(), 2);

        // A finished stream gives its place back.
        drop(held);
        assert!(open.admit(&busy).is_some());
        drop(more);
        assert!(open.lock().phones.is_empty());
        assert_eq!(open.lock().total, 0);

        // And all phones together have a limit too.
        let many: Vec<Slot> = (0..MAX_STREAMS)
            .map(|n| open.admit(&Arc::from(format!("phone-{n}"))).unwrap())
            .collect();
        assert!(open.admit(&Arc::from("one more")).is_none());
        drop(many);
        assert_eq!(open.lock().total, 0);
    }

    #[test]
    fn cutting_a_phone_cuts_only_its_streams() {
        let open = Arc::new(Open::default());
        let gone: Arc<str> = Arc::from("gone");
        let stays: Arc<str> = Arc::from("stays");
        let a = open.admit(&gone).unwrap();
        let b = open.admit(&gone).unwrap();
        let c = open.admit(&stays).unwrap();
        open.cut("gone");
        assert!(a.cut.is_cut() && b.cut.is_cut());
        assert!(!c.cut.is_cut());
        open.cut_all();
        assert!(c.cut.is_cut());
    }

    #[test]
    fn limits_stay_consistent_with_the_link() {
        // The link lets one phone open 16 streams on each of its (up to 4)
        // connections; the Hub serves 16 per phone, which is enough for one
        // app and keeps one phone (or four) from taking every place.
        const { assert!(MAX_STREAMS_PER_PHONE * 4 < MAX_STREAMS) };
        const { assert!(MAX_HEADER_BYTES <= MAX_BUF_BYTES) };
        const { assert!(MAX_BUF_BYTES >= 8192, "hyper's minimum") };
    }
}
