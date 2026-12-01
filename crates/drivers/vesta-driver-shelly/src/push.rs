//! The device's push channel: its WebSocket at `ws://<device>/rpc`, or at
//! `wss://<device>/rpc` to its pinned key once it asked for HTTPS
//! ([`crate::tls`]). An upgrade answered with a redirect is a device asking
//! for HTTPS ([`Failure::AsksForHttps`]); it is never followed.
//!
//! Source: "RPC Channels" and "Notifications" in Shelly's Gen2+ API
//! documentation
//! (<https://shelly-api-docs.shelly.cloud/gen2/General/RPCChannels>,
//! <https://shelly-api-docs.shelly.cloud/gen2/General/Notifications>):
//!
//! - "Clients must send at least one request frame with valid `src` to be
//!   able to receive notifications from the device." The first request is
//!   `Shelly.GetStatus`, so the channel starts with the full status.
//! - `NotifyStatus` carries what changed ("Some or all unchanged attributes
//!   … may not be visible"), to lay over the known status;
//!   `NotifyFullStatus` carries all of it; `NotifyEvent` carries events
//!   (inputs, settings, and the Bluetooth sensors a device finds while it
//!   looks for them, which pairing reads).
//! - A device with a password answers the first request with an error
//!   frame, code 401, and its challenge; the request goes again with an
//!   `auth` object ([`crate::digest`]).
//! - "The number of simultaneous non-persistent RPC channels that can be
//!   opened on a Shelly is limited to 6": VESTA keeps one.
//!
//! The device's driver sends only `Shelly.GetStatus` on this channel (to
//! start, and now and then to check the channel still works); commands go
//! over HTTP. Pairing a Bluetooth sensor sends `BTHome.StartDeviceDiscovery`
//! on a channel of its own, whose events only come this way.

use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{WebSocketStream, client_async_with_config};

use crate::config::{Password, Route};
use crate::digest::{Challenge, Session};
use crate::http::{MAX_RESPONSE_BYTES, redirected};
use crate::rpc::{Failure, Request, answer_of, auth_challenge, frame_id};
use crate::{model, tls};

/// The connection under the WebSocket: plain, or TLS to the pinned key.
enum Conn {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for Conn {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(tcp) => Pin::new(tcp).poll_read(cx, buf),
            Self::Tls(tls) => Pin::new(tls.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Conn {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(tcp) => Pin::new(tcp).poll_write(cx, buf),
            Self::Tls(tls) => Pin::new(tls.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(tcp) => Pin::new(tcp).poll_flush(cx),
            Self::Tls(tls) => Pin::new(tls.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(tcp) => Pin::new(tcp).poll_shutdown(cx),
            Self::Tls(tls) => Pin::new(tls.as_mut()).poll_shutdown(cx),
        }
    }
}

/// The connection for `route`, within `deadline`.
async fn connect(route: &Route, deadline: Instant) -> Result<Conn, Failure> {
    let host = route.address.host.as_str();
    match &route.https {
        None => {
            let tcp = timeout_at(deadline, TcpStream::connect((host, route.address.port)))
                .await
                .map_err(|_| Failure::Timeout)?
                .map_err(|_| Failure::Unreachable)?;
            let _ = tcp.set_nodelay(true);
            Ok(Conn::Plain(tcp))
        }
        Some(https) => {
            let limit = deadline.saturating_duration_since(Instant::now());
            let tls = tls::connect(host, https.port, https.public_key_sha256, limit).await?;
            Ok(Conn::Tls(Box::new(tls)))
        }
    }
}

/// What came in on the channel.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Incoming {
    /// The whole status: the answer to request `answers`, or a
    /// `NotifyFullStatus` (`answers: None`).
    Full {
        src: Option<String>,
        status: Map<String, Value>,
        answers: Option<u64>,
    },
    /// What changed (`NotifyStatus`).
    Changed {
        src: Option<String>,
        patch: Map<String, Value>,
    },
    /// Events (`NotifyEvent`): each one of `params.events`.
    Events {
        src: Option<String>,
        events: Vec<Value>,
    },
    /// The answer to request `id`, other than the full status.
    Answered { id: u64, result: Value },
    /// Anything else.
    Other,
}

/// A request sent and not answered yet, and whether its proof answered a
/// brand-new challenge (a refusal then means a wrong password).
#[derive(Debug, Clone, Copy)]
struct Pending {
    request: Request,
    fresh: bool,
}

pub(crate) struct Push {
    ws: WebSocketStream<Conn>,
    src: String,
    password: Option<Password>,
    session: Option<Session>,
    next_id: u64,
    pending: HashMap<u64, Pending>,
}

impl std::fmt::Debug for Push {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Push")
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

fn closed() -> Failure {
    Failure::Protocol("the push channel closed".to_owned())
}

impl Push {
    /// Opens the channel by `route` and reads the full status, within
    /// `limit`.
    pub(crate) async fn open(
        route: &Route,
        src: String,
        password: Option<Password>,
        limit: Duration,
    ) -> Result<(Self, Option<String>, Map<String, Value>), Failure> {
        let deadline = Instant::now() + limit;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_RESPONSE_BYTES))
            .max_frame_size(Some(MAX_RESPONSE_BYTES));
        let conn = connect(route, deadline).await?;
        let (ws, _) = timeout_at(
            deadline,
            client_async_with_config(route.url("/rpc", true), conn, Some(config)),
        )
        .await
        .map_err(|_| Failure::Timeout)?
        .map_err(|error| match error {
            tungstenite::Error::Http(response)
                if response.status().is_redirection() && route.https.is_none() =>
            {
                redirected(
                    response
                        .headers()
                        .get("location")
                        .and_then(|value| value.to_str().ok()),
                )
            }
            tungstenite::Error::Io(_) => Failure::Unreachable,
            other => Failure::Protocol(format!("no push channel: {other}")),
        })?;
        let mut push = Self {
            ws,
            src,
            password,
            session: None,
            next_id: 1,
            pending: HashMap::new(),
        };
        let id = push.send(Request::GetStatus, false).await?;
        loop {
            match timeout_at(deadline, push.next()).await {
                Err(_) => return Err(Failure::Timeout),
                Ok(Err(failure)) => return Err(failure),
                Ok(Ok(Incoming::Full {
                    src,
                    status,
                    answers: Some(answered),
                })) if answered >= id => return Ok((push, src, status)),
                Ok(Ok(_)) => {}
            }
        }
    }

    async fn send(&mut self, request: Request, fresh: bool) -> Result<u64, Failure> {
        let id = self.next_id;
        self.next_id += 1;
        let mut frame = request.frame(id, &self.src);
        if let Some(session) = self.session.as_mut() {
            frame.insert("auth".to_owned(), session.ws_auth());
        }
        self.ws
            .send(Message::text(Value::Object(frame).to_string()))
            .await
            .map_err(|_| closed())?;
        self.pending.insert(id, Pending { request, fresh });
        Ok(id)
    }

    /// Asks for the full status again; its answer comes through
    /// [`Push::next`] with this id.
    pub(crate) async fn ask_status(&mut self) -> Result<u64, Failure> {
        self.send(Request::GetStatus, false).await
    }

    /// Sends `request`; its answer comes through [`Push::next`] with this
    /// id ([`Incoming::Answered`]).
    pub(crate) async fn ask(&mut self, request: Request) -> Result<u64, Failure> {
        self.send(request, false).await
    }

    /// The next frame worth reading. Answers a password challenge by
    /// itself (once per request).
    pub(crate) async fn next(&mut self) -> Result<Incoming, Failure> {
        loop {
            let message = self
                .ws
                .next()
                .await
                .ok_or_else(closed)?
                .map_err(|_| closed())?;
            let text = match message {
                Message::Text(text) => text,
                Message::Close(_) => return Err(closed()),
                // Pings are answered by the library; nothing else is used.
                _ => continue,
            };
            let Ok(frame) = serde_json::from_str::<Value>(text.as_str()) else {
                tracing::debug!("the device sent something that is not JSON on its push channel");
                continue;
            };
            if let Some(incoming) = self.read(&frame).await? {
                return Ok(incoming);
            }
        }
    }

    async fn read(&mut self, frame: &Value) -> Result<Option<Incoming>, Failure> {
        let src = frame.get("src").and_then(Value::as_str).map(str::to_owned);
        if let Some(method) = frame.get("method").and_then(Value::as_str) {
            let params = frame.get("params").and_then(Value::as_object);
            return Ok(Some(match (method, params) {
                ("NotifyStatus", Some(patch)) => Incoming::Changed {
                    src,
                    patch: patch.clone(),
                },
                ("NotifyFullStatus", Some(status)) => Incoming::Full {
                    src,
                    status: model::full(status),
                    answers: None,
                },
                ("NotifyEvent", Some(params)) => Incoming::Events {
                    src,
                    events: params
                        .get("events")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default(),
                },
                _ => Incoming::Other,
            }));
        }
        let Some(id) = frame_id(frame) else {
            return Ok(Some(Incoming::Other));
        };
        let Some(pending) = self.pending.remove(&id) else {
            return Ok(Some(Incoming::Other));
        };
        if let Some(challenge) = auth_challenge(frame) {
            let password = self.password.as_ref().ok_or(Failure::NeedsPassword)?;
            if pending.fresh {
                return Err(Failure::WrongPassword);
            }
            let challenge = Challenge::from_ws_message(challenge)
                .map_err(|error| Failure::Protocol(error.to_string()))?;
            self.session = Some(Session::new(password, challenge));
            self.send(pending.request, true).await?;
            return Ok(None);
        }
        let answer = answer_of(frame)?;
        Ok(Some(match (pending.request, answer.result) {
            (Request::GetStatus, Value::Object(status)) => Incoming::Full {
                src: answer.src,
                status,
                answers: Some(id),
            },
            (Request::GetStatus, _) => Incoming::Other,
            (_, result) => Incoming::Answered { id, result },
        }))
    }

    /// Closes the channel politely (within a moment).
    pub(crate) async fn close(mut self) {
        let _ = timeout(Duration::from_millis(500), self.ws.close(None)).await;
    }
}
