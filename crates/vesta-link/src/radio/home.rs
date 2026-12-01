//! The home's half of `vesta/radio/1`: one lending served on its
//! connection, and the [`NearbyRadio`] the Hub hands to the flow.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use iroh::endpoint::{Connection, RecvStream, SendStream, VarInt};
use tokio::sync::{mpsc, oneshot};
use vesta_core::account::{Advert, GattLink, GattUuid, NearbyRadio, RadioError};
use vesta_core::pairing::LentRadio;

use super::{
    B64, MAX_ADVERT_ID, MAX_ADVERTS, MAX_FRAME, MAX_HELLO, MAX_MANUFACTURER_DATA, MAX_OP_BYTES,
    MAX_SCAN, MAX_SESSION_CHARS, Op, Reply, ToHome, ToPhone, WireFilter, WireUuid,
};
use crate::wire::{close, read_frame, write_frame};

/// How long a phone has to say which flow, once connected.
const HELLO_WAIT: Duration = Duration::from_secs(5);
/// How long the Hub has to take the radio or say no.
const DECISION_WAIT: Duration = Duration::from_secs(10);
/// How long the phone has to answer an operation (a scan: on top of its
/// listening).
const OP_WAIT: Duration = Duration::from_secs(15);
/// Connecting to a device can take a while over the air.
const CONNECT_WAIT: Duration = Duration::from_secs(30);
/// Notifications waiting for the flow, per subscription; more are dropped.
const NOTIFICATIONS_BUFFERED: usize = 64;

type Answer = oneshot::Sender<Result<Reply, RadioError>>;

/// One lending's stream, shared by every operation the flow asks.
struct Mux {
    send: tokio::sync::Mutex<SendStream>,
    pending: Mutex<HashMap<u32, Answer>>,
    subs: Mutex<HashMap<u32, mpsc::Sender<Vec<u8>>>>,
    next: AtomicU32,
    closed: AtomicBool,
}

impl Mux {
    fn new(send: SendStream) -> Self {
        Self {
            send: tokio::sync::Mutex::new(send),
            pending: Mutex::new(HashMap::new()),
            subs: Mutex::new(HashMap::new()),
            next: AtomicU32::new(1),
            closed: AtomicBool::new(false),
        }
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Answer>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn subs(&self) -> std::sync::MutexGuard<'_, HashMap<u32, mpsc::Sender<Vec<u8>>>> {
        self.subs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn next(&self) -> u32 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    /// Asks the phone `op` and waits for its answer, at most `wait`.
    async fn ask(&self, op: Op, wait: Duration) -> Result<Reply, RadioError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(RadioError::Gone);
        }
        let kind = op.kind();
        let id = self.next();
        let (answer, answered) = oneshot::channel();
        self.pending().insert(id, answer);
        let body = serde_json::to_vec(&ToPhone::Ask { id, op }).map_err(|_| RadioError::Refused);
        let sent = match body {
            Ok(body) => {
                let mut send = self.send.lock().await;
                write_frame_large(&mut send, &body).await
            }
            Err(error) => {
                self.pending().remove(&id);
                return Err(error);
            }
        };
        if sent.is_none() {
            self.pending().remove(&id);
            return Err(RadioError::Gone);
        }
        let outcome = match tokio::time::timeout(wait, answered).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => Err(RadioError::Gone),
            Err(_) => {
                self.pending().remove(&id);
                Err(RadioError::Timeout)
            }
        };
        tracing::debug!(
            op = kind,
            ok = outcome.is_ok(),
            "an operation on a lent radio"
        );
        outcome
    }

    /// Nothing more comes: every waiting operation hears the radio is gone,
    /// and every subscription ends.
    fn shut(&self) {
        self.closed.store(true, Ordering::Release);
        self.pending().clear();
        self.subs().clear();
    }
}

/// [`write_frame`] for frames up to [`MAX_FRAME`] (its length fits two
/// bytes).
async fn write_frame_large(send: &mut SendStream, body: &[u8]) -> Option<()> {
    if body.len() > MAX_FRAME {
        return None;
    }
    write_frame(send, body).await
}

/// Routes what the phone sends to the operations waiting for it, until the
/// stream ends or the phone sends something it should not.
async fn read_loop(mux: Arc<Mux>, mut recv: RecvStream) {
    while let Some(frame) = read_frame(&mut recv, MAX_FRAME).await {
        let Ok(message) = serde_json::from_slice::<ToHome>(&frame) else {
            break;
        };
        match message {
            ToHome::Done { id, reply } => {
                if let Some(answer) = mux.pending().remove(&id) {
                    let _ = answer.send(Ok(reply));
                }
            }
            ToHome::Failed { id, error } => {
                if let Some(answer) = mux.pending().remove(&id) {
                    let _ = answer.send(Err(error.into()));
                }
            }
            ToHome::Notify { sub, bytes } => {
                if bytes.0.len() > MAX_OP_BYTES {
                    continue;
                }
                let subs = mux.subs();
                if let Some(sender) = subs.get(&sub) {
                    // A flow that does not keep up loses notifications, not
                    // the lending.
                    let _ = sender.try_send(bytes.0);
                }
            }
            ToHome::Hello { .. } => break,
        }
    }
    mux.shut();
}

/// The phone's radio, as the flow uses it.
struct HomeRadio {
    mux: Arc<Mux>,
}

#[async_trait]
impl NearbyRadio for HomeRadio {
    async fn scan(&self, listen: Duration) -> Result<Vec<Advert>, RadioError> {
        let listen = listen.min(MAX_SCAN);
        let listen_ms = u32::try_from(listen.as_millis()).unwrap_or(u32::MAX);
        let reply = self
            .mux
            .ask(Op::Scan { listen_ms }, listen + OP_WAIT)
            .await?;
        let Reply::Adverts { adverts } = reply else {
            return Err(RadioError::Refused);
        };
        if adverts.len() > MAX_ADVERTS {
            return Err(RadioError::Refused);
        }
        let mut found = Vec::with_capacity(adverts.len());
        for advert in adverts {
            // What a phone says is checked like anything off the air.
            if advert.id.is_empty()
                || advert.id.len() > MAX_ADVERT_ID
                || advert
                    .manufacturer_data
                    .iter()
                    .any(|(_, data)| data.0.len() > MAX_MANUFACTURER_DATA)
            {
                return Err(RadioError::Refused);
            }
            found.push(Advert {
                id: advert.id,
                manufacturer_data: advert
                    .manufacturer_data
                    .into_iter()
                    .map(|(id, data)| (id, data.0))
                    .collect(),
                services: advert.services.into_iter().map(|uuid| uuid.0).collect(),
                rssi: advert.rssi,
            });
        }
        Ok(found)
    }

    async fn connect(&self, advert: &str) -> Result<Box<dyn GattLink>, RadioError> {
        if advert.is_empty() || advert.len() > MAX_ADVERT_ID {
            return Err(RadioError::Refused);
        }
        let reply = self
            .mux
            .ask(
                Op::Connect {
                    advert: advert.to_owned(),
                },
                CONNECT_WAIT,
            )
            .await?;
        let Reply::Connected { link, mtu } = reply else {
            return Err(RadioError::Refused);
        };
        Ok(Box::new(HomeLink {
            mux: Arc::clone(&self.mux),
            link,
            mtu: usize::from(mtu).min(MAX_OP_BYTES),
        }))
    }
}

/// One device connected through the phone.
struct HomeLink {
    mux: Arc<Mux>,
    link: u32,
    mtu: usize,
}

#[async_trait]
impl GattLink for HomeLink {
    fn mtu(&self) -> usize {
        self.mtu
    }

    async fn write(
        &mut self,
        service: GattUuid,
        characteristic: GattUuid,
        bytes: &[u8],
    ) -> Result<(), RadioError> {
        if bytes.len() > MAX_OP_BYTES {
            return Err(RadioError::Refused);
        }
        let op = Op::Write {
            link: self.link,
            service: WireUuid(service),
            characteristic: WireUuid(characteristic),
            bytes: B64(bytes.to_vec()),
        };
        match self.mux.ask(op, OP_WAIT).await? {
            Reply::Ok => Ok(()),
            _ => Err(RadioError::Refused),
        }
    }

    async fn read(
        &mut self,
        service: GattUuid,
        characteristic: GattUuid,
    ) -> Result<Vec<u8>, RadioError> {
        let op = Op::Read {
            link: self.link,
            service: WireUuid(service),
            characteristic: WireUuid(characteristic),
        };
        match self.mux.ask(op, OP_WAIT).await? {
            Reply::Bytes { bytes } if bytes.0.len() <= MAX_OP_BYTES => Ok(bytes.0),
            _ => Err(RadioError::Refused),
        }
    }

    async fn subscribe(
        &mut self,
        service: GattUuid,
        characteristic: GattUuid,
    ) -> Result<mpsc::Receiver<Vec<u8>>, RadioError> {
        let sub = self.mux.next();
        let (sender, receiver) = mpsc::channel(NOTIFICATIONS_BUFFERED);
        self.mux.subs().insert(sub, sender);
        let op = Op::Subscribe {
            link: self.link,
            sub,
            service: WireUuid(service),
            characteristic: WireUuid(characteristic),
        };
        match self.mux.ask(op, OP_WAIT).await {
            Ok(Reply::Ok) => Ok(receiver),
            Ok(_) => {
                self.mux.subs().remove(&sub);
                Err(RadioError::Refused)
            }
            Err(error) => {
                self.mux.subs().remove(&sub);
                Err(error)
            }
        }
    }

    async fn close(self: Box<Self>) {
        let _ = self.mux.ask(Op::Close { link: self.link }, OP_WAIT).await;
    }
}

/// Serves one lending on `conn`, a connection the gate let in (an admin's
/// phone, on the home network): reads which flow it is for, hands the
/// radio to the Hub through `radios`, and says yes with the Hub's filter.
/// Returns once the lending is over (the phone stopped, the Hub let it go,
/// or the connection ended), having closed the connection.
pub(crate) async fn serve(conn: &Connection, phone_id: String, radios: &mpsc::Sender<LentRadio>) {
    let hello = async {
        let (send, mut recv) = conn.accept_bi().await.ok()?;
        if recv.is_0rtt() {
            return None;
        }
        let frame = read_frame(&mut recv, MAX_HELLO).await?;
        let ToHome::Hello { session } = serde_json::from_slice(&frame).ok()? else {
            return None;
        };
        if session.is_empty() || session.chars().count() > MAX_SESSION_CHARS {
            return None;
        }
        Some((send, recv, session))
    };
    let Ok(Some((send, recv, session))) = tokio::time::timeout(HELLO_WAIT, hello).await else {
        conn.close(VarInt::from_u32(close::BAD_REQUEST), b"");
        return;
    };
    let mux = Arc::new(Mux::new(send));
    let radio = Arc::new(HomeRadio {
        mux: Arc::clone(&mux),
    });
    let (lent, mut lending) = LentRadio::new(phone_id, session, radio);
    // Held until the welcome is written: nothing the flow asks goes first.
    let mut send = mux.send.lock().await;
    if radios.try_send(lent).is_err() {
        drop(send);
        conn.close(VarInt::from_u32(close::BUSY), b"");
        return;
    }
    let decided = tokio::time::timeout(DECISION_WAIT, lending.accepted()).await;
    let Ok(Some((filter, released))) = decided else {
        drop(send);
        conn.close(VarInt::from_u32(close::NOT_LENT), b"");
        return;
    };
    let welcome = ToPhone::Welcome {
        filter: WireFilter::from(&filter),
    };
    let written = match serde_json::to_vec(&welcome) {
        Ok(body) => write_frame_large(&mut send, &body).await,
        Err(_) => None,
    };
    drop(send);
    if written.is_none() {
        mux.shut();
        conn.close(VarInt::from_u32(close::DONE), b"");
        return;
    }
    tracing::info!("a phone lends its radio to a flow");
    tokio::select! {
        () = read_loop(Arc::clone(&mux), recv) => {}
        // The Hub let it go (the flow ended).
        _ = released => {}
        _ = conn.closed() => {}
    }
    mux.shut();
    lending.end();
    conn.close(VarInt::from_u32(close::DONE), b"");
    tracing::info!("a phone stopped lending its radio");
}
