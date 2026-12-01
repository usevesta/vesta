//! The phone's half of `vesta/radio/1`: [`lend`] connects to the home and
//! serves what the home's flow asks through the app's [`Radio`], within the
//! phone's own rules (see the [module docs](super)).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use iroh::endpoint::{Connection, RecvStream, SendStream, VarInt};
use iroh::{Endpoint, SecretKey, TransportAddr};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use vesta_core::account::{GattUuid, RadioError, RadioFilter};

use super::{
    B64, LendLimits, MAX_ADVERTS, MAX_FRAME, MAX_MANUFACTURER_DATA, MAX_OP_BYTES, MAX_SCAN, Op,
    Reply, ToHome, ToPhone, WireAdvert, WireError, WireUuid, profile_beyond_generic,
};
use crate::client::{ClientOptions, Home, STEP_TIMEOUT, client_endpoint, close_code, hub_addr};
use crate::payload::is_home_network;
use crate::wire::{ALPN_RADIO, close, read_frame, write_frame};

/// How long the home has to take the radio once asked.
const WELCOME_WAIT: Duration = Duration::from_secs(15);
/// How long a refusal right after connecting takes to arrive at home.
const REFUSAL_WAIT: Duration = Duration::from_millis(300);
/// Devices remembered from scans, per lending.
const MAX_SEEN: usize = 256;
/// Frames waiting to be written to the home.
const OUTBOX: usize = 64;
/// How long the phone waits for its last frames to reach the home and the
/// home to hang up, so its last word arrives (closing at once drops it).
const LINGER: Duration = Duration::from_millis(500);
/// How long the platform's Bluetooth, and the endpoint, get to let go.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// One advertisement the phone's Bluetooth heard.
#[derive(Clone, PartialEq, Eq)]
pub struct Heard {
    /// The platform's own handle for the device (an address, a system
    /// identifier). Stays on the phone: the home gets an id of the
    /// lending's own instead.
    pub device: String,
    /// Manufacturer data by manufacturer id, advertisement and scan response.
    pub manufacturer_data: Vec<(u16, Vec<u8>)>,
    /// The services it advertises.
    pub services: Vec<GattUuid>,
    /// Received signal strength, in dBm.
    pub rssi: i16,
}

impl std::fmt::Debug for Heard {
    /// Never the device's handle or its data.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Heard")
            .field("services", &self.services.len())
            .field("rssi", &self.rssi)
            .finish_non_exhaustive()
    }
}

/// A service a connected device offers, with its characteristics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundService {
    pub uuid: GattUuid,
    pub characteristics: Vec<GattUuid>,
}

/// The phone's Bluetooth Low Energy, as the app gives it to the link
/// (Android's `BluetoothLeScanner` and `BluetoothGatt`; CoreBluetooth).
/// The link narrows everything the home asks to the phone's rules before
/// it reaches this. An implementation must still never pair or bond: an
/// operation the device protects that way fails with
/// [`RadioError::Refused`], and no system prompt appears. It must not log
/// what it carries.
#[async_trait]
pub trait Radio: Send + Sync + 'static {
    /// Listens for `listen` for advertisements carrying one of `filter`'s
    /// manufacturer ids or services (an active scan, so scan responses
    /// too).
    async fn scan(&self, filter: &RadioFilter, listen: Duration) -> Result<Vec<Heard>, RadioError>;

    /// Connects to the device of [`Heard::device`] and discovers its
    /// services.
    async fn connect(&self, device: &str) -> Result<Box<dyn RadioLink>, RadioError>;
}

/// One device connected through the phone's Bluetooth.
#[async_trait]
pub trait RadioLink: Send {
    /// Every service the device offers, as discovered on connecting.
    fn services(&self) -> &[FoundService];

    /// The largest write and read negotiated.
    fn mtu(&self) -> usize;

    async fn write(
        &mut self,
        service: GattUuid,
        characteristic: GattUuid,
        bytes: &[u8],
    ) -> Result<(), RadioError>;

    async fn read(
        &mut self,
        service: GattUuid,
        characteristic: GattUuid,
    ) -> Result<Vec<u8>, RadioError>;

    /// Notifications or indications of a characteristic, until the link
    /// closes.
    async fn subscribe(
        &mut self,
        service: GattUuid,
        characteristic: GattUuid,
    ) -> Result<mpsc::Receiver<Vec<u8>>, RadioError>;

    async fn close(self: Box<Self>);
}

/// Why the radio could not be lent. Plain words for the app to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LendError {
    #[error("this phone is not part of the home any more")]
    NotPaired,
    #[error("only a phone that manages the home can do this")]
    NotAdmin,
    #[error("this only works at home, on the home's Wi-Fi")]
    NotAtHome,
    /// The flow it names is not this phone's, or ended.
    #[error("the home is not adding anything with this phone right now")]
    NotLent,
    /// The home asked for more than the phone ever lends.
    #[error("the home asked for something this phone does not allow")]
    OutsideRules,
    #[error("the home is busy; try again in a moment")]
    Busy,
    #[error("could not reach the home")]
    Unreachable,
}

/// How a lending ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LendEnd {
    /// The app stopped it ([`Lending::stop`], or the [`Lending`] dropped):
    /// the person left the flow, locked the phone or switched apps.
    Stopped,
    /// The home ended it (the flow is over), or the connection went.
    HomeEnded,
    /// It lasted [`LendLimits::lasts`].
    TimeUp,
    /// The home asked more than [`LendLimits::ops`] operations.
    TooMany,
}

/// A radio lent to a flow of a home. Dropping it stops the lending.
pub struct Lending {
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<LendEnd>>,
}

impl std::fmt::Debug for Lending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Lending")
    }
}

impl Lending {
    /// Waits for the lending to end by itself.
    pub async fn ended(&mut self) -> LendEnd {
        match self.task.as_mut() {
            Some(task) => {
                let end = task.await.unwrap_or(LendEnd::HomeEnded);
                self.task = None;
                end
            }
            None => LendEnd::HomeEnded,
        }
    }

    /// Stops lending: the device is let go, the home hears the radio is gone.
    pub async fn stop(mut self) -> LendEnd {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.ended().await
    }
}

impl Drop for Lending {
    fn drop(&mut self) {
        // The task sees the sender go and stops; it closes what it holds.
        self.stop.take();
    }
}

/// Lends this phone's `radio` to the flow of `session` of `home`, with the
/// phone's key for that home. Only on the home network, on a direct path,
/// only to a home that says the flow is this phone's, and only for what the
/// phone's rules allow, within `limits` (which can only narrow the crate's:
/// [`LendLimits::default`]).
pub async fn lend(
    home: &Home,
    key: SecretKey,
    options: &ClientOptions,
    session: &str,
    radio: Arc<dyn Radio>,
    limits: LendLimits,
) -> Result<Lending, LendError> {
    let most = LendLimits::default();
    let limits = LendLimits {
        ops: limits.ops.min(most.ops),
        lasts: limits.lasts.min(most.lasts),
        scan: limits.scan.min(MAX_SCAN),
    };
    let addrs: Vec<SocketAddr> = home
        .addrs
        .iter()
        .copied()
        .filter(|addr| is_home_network(addr.ip()))
        .collect();
    if addrs.is_empty() {
        return Err(LendError::NotAtHome);
    }
    let endpoint = client_endpoint(key, options)
        .await
        .map_err(|_| LendError::Unreachable)?;
    let connected = tokio::time::timeout(
        STEP_TIMEOUT + WELCOME_WAIT,
        connect(&endpoint, home, &addrs, session),
    )
    .await
    .unwrap_or(Err(LendError::Unreachable));
    match connected {
        Ok((conn, send, recv, filter)) => {
            let (stop, stopped) = oneshot::channel();
            let lent = Lent::new(radio, filter, limits);
            let task = tokio::spawn(serve(endpoint, conn, send, recv, lent, stopped));
            Ok(Lending {
                stop: Some(stop),
                task: Some(task),
            })
        }
        Err(error) => {
            tokio::spawn(async move { endpoint.close().await });
            Err(error)
        }
    }
}

/// Connects, says hello and reads the home's welcome.
async fn connect(
    endpoint: &Endpoint,
    home: &Home,
    addrs: &[SocketAddr],
    session: &str,
) -> Result<(Connection, SendStream, RecvStream, RadioFilter), LendError> {
    let connecting = tokio::time::timeout(
        STEP_TIMEOUT,
        endpoint.connect(hub_addr(home.hub, addrs), ALPN_RADIO),
    )
    .await;
    let Ok(Ok(conn)) = connecting else {
        return Err(LendError::Unreachable);
    };
    if let Ok(reason) = tokio::time::timeout(REFUSAL_WAIT, conn.closed()).await {
        return Err(refusal(close_code(&reason)));
    }
    // Direct, on the home network, as the phone itself sees it.
    let paths = conn.paths();
    let direct = !paths.is_empty()
        && paths.iter().all(|path| match path.remote_addr() {
            TransportAddr::Ip(addr) => is_home_network(addr.ip()),
            _ => false,
        });
    if !direct {
        conn.close(VarInt::from_u32(close::DONE), b"");
        return Err(LendError::NotAtHome);
    }
    let opened = async {
        let (mut send, recv) = conn.open_bi().await.ok()?;
        let hello = serde_json::to_vec(&ToHome::Hello {
            session: session.to_owned(),
        })
        .ok()?;
        write_frame(&mut send, &hello).await?;
        Some((send, recv))
    };
    let Some((send, mut recv)) = opened.await else {
        conn.close(VarInt::from_u32(close::DONE), b"");
        return Err(LendError::Unreachable);
    };
    let welcome = tokio::time::timeout(WELCOME_WAIT, read_frame(&mut recv, MAX_FRAME)).await;
    let Ok(Some(frame)) = welcome else {
        let code = conn.close_reason().and_then(|reason| close_code(&reason));
        conn.close(VarInt::from_u32(close::DONE), b"");
        return Err(match code {
            Some(_) => refusal(code),
            None => LendError::Unreachable,
        });
    };
    let filter = match serde_json::from_slice(&frame) {
        Ok(ToPhone::Welcome { filter }) => filter.lendable(),
        _ => None,
    };
    let Some(filter) = filter else {
        conn.close(VarInt::from_u32(close::OUTSIDE_RULES), b"");
        return Err(LendError::OutsideRules);
    };
    Ok((conn, send, recv, filter))
}

fn refusal(code: Option<u32>) -> LendError {
    match code {
        Some(close::NOT_PAIRED | close::REMOVED) => LendError::NotPaired,
        Some(close::NOT_ADMIN) => LendError::NotAdmin,
        Some(close::HOME_ONLY) => LendError::NotAtHome,
        Some(close::NOT_LENT) => LendError::NotLent,
        Some(close::BUSY) => LendError::Busy,
        _ => LendError::Unreachable,
    }
}

/// A device heard in this lending.
struct SeenDevice {
    /// The platform's own handle: never leaves the phone.
    handle: String,
    /// The id the home knows it by.
    id: String,
    /// It advertised a standard profile beyond the generic ones (a
    /// keyboard, say): never connected to.
    profile: bool,
}

/// What one lending holds on the phone.
struct Lent {
    radio: Arc<dyn Radio>,
    filter: RadioFilter,
    limits: LendLimits,
    seen: Vec<SeenDevice>,
    next_advert: u32,
    link: Option<Open>,
    next_link: u32,
    ops: u32,
}

/// The one device connected.
struct Open {
    id: u32,
    link: Box<dyn RadioLink>,
    /// The characteristics subscribed to, once each.
    subscribed: Vec<(GattUuid, GattUuid)>,
    forwarding: Vec<JoinHandle<()>>,
}

impl Lent {
    fn new(radio: Arc<dyn Radio>, filter: RadioFilter, limits: LendLimits) -> Self {
        Self {
            radio,
            filter,
            limits,
            seen: Vec::new(),
            next_advert: 1,
            link: None,
            next_link: 1,
            ops: 0,
        }
    }

    /// The id the home knows `device` by, made the first time it is heard.
    fn advert_id(&mut self, device: &str, profile: bool) -> String {
        if let Some(seen) = self.seen.iter_mut().find(|seen| seen.handle == device) {
            seen.profile |= profile;
            return seen.id.clone();
        }
        let id = self.next_advert.to_string();
        self.next_advert += 1;
        if self.seen.len() >= MAX_SEEN {
            self.seen.remove(0);
        }
        self.seen.push(SeenDevice {
            handle: device.to_owned(),
            id: id.clone(),
            profile,
        });
        id
    }

    /// Runs one operation, within the rules.
    async fn run(&mut self, op: Op, outbox: &mpsc::Sender<Vec<u8>>) -> Result<Reply, RadioError> {
        match op {
            Op::Scan { listen_ms } => {
                let listen = Duration::from_millis(u64::from(listen_ms)).min(self.limits.scan);
                let mut heard = self.radio.scan(&self.filter, listen).await?;
                // The strongest first, and only as many as are answered:
                // ids are given to those alone, so a flood of made-up
                // devices cannot push out the ids just answered.
                heard.sort_by_key(|heard| std::cmp::Reverse(heard.rssi));
                let mut adverts = Vec::new();
                for heard in heard {
                    if adverts.len() == MAX_ADVERTS {
                        break;
                    }
                    let profile = heard.services.iter().copied().any(profile_beyond_generic);
                    // Only what the filter names, whatever the radio passed.
                    let manufacturer_data: Vec<(u16, B64)> = heard
                        .manufacturer_data
                        .into_iter()
                        .filter(|(id, data)| {
                            self.filter.manufacturer_ids.contains(id)
                                && data.len() <= MAX_MANUFACTURER_DATA
                        })
                        .map(|(id, data)| (id, B64(data)))
                        .collect();
                    let services: Vec<WireUuid> = heard
                        .services
                        .into_iter()
                        .filter(|uuid| self.filter.services.contains(uuid))
                        .map(WireUuid)
                        .collect();
                    if manufacturer_data.is_empty() && services.is_empty() {
                        continue;
                    }
                    adverts.push(WireAdvert {
                        id: self.advert_id(&heard.device, profile),
                        manufacturer_data,
                        services,
                        rssi: heard.rssi,
                    });
                }
                Ok(Reply::Adverts { adverts })
            }
            Op::Connect { advert } => {
                if self.link.is_some() {
                    // One device at a time.
                    return Err(RadioError::Refused);
                }
                let seen = self
                    .seen
                    .iter()
                    .find(|seen| seen.id == advert)
                    .ok_or(RadioError::Refused)?;
                if seen.profile {
                    // It said what it is before any connection: refused
                    // without one.
                    return Err(RadioError::Refused);
                }
                let device = seen.handle.clone();
                let link = self.radio.connect(&device).await?;
                // Never a device that offers something standard beyond
                // the generic services (a keyboard, a headset).
                if link
                    .services()
                    .iter()
                    .any(|service| profile_beyond_generic(service.uuid))
                {
                    let _ = tokio::time::timeout(CLOSE_WAIT, link.close()).await;
                    return Err(RadioError::Refused);
                }
                let mtu = u16::try_from(link.mtu().min(MAX_OP_BYTES)).unwrap_or(0);
                let id = self.next_link;
                self.next_link += 1;
                self.link = Some(Open {
                    id,
                    link,
                    subscribed: Vec::new(),
                    forwarding: Vec::new(),
                });
                Ok(Reply::Connected { link: id, mtu })
            }
            Op::Write {
                link,
                service,
                characteristic,
                bytes,
            } => {
                if bytes.0.len() > MAX_OP_BYTES {
                    return Err(RadioError::Refused);
                }
                let open = self.open(link, service.0, characteristic.0)?;
                open.link
                    .write(service.0, characteristic.0, &bytes.0)
                    .await?;
                Ok(Reply::Ok)
            }
            Op::Read {
                link,
                service,
                characteristic,
            } => {
                let open = self.open(link, service.0, characteristic.0)?;
                let bytes = open.link.read(service.0, characteristic.0).await?;
                if bytes.len() > MAX_OP_BYTES {
                    return Err(RadioError::Refused);
                }
                Ok(Reply::Bytes { bytes: B64(bytes) })
            }
            Op::Subscribe {
                link,
                sub,
                service,
                characteristic,
            } => {
                let open = self.open(link, service.0, characteristic.0)?;
                let key = (service.0, characteristic.0);
                if open.subscribed.contains(&key) {
                    return Err(RadioError::Refused);
                }
                let mut notified = open.link.subscribe(service.0, characteristic.0).await?;
                open.subscribed.push(key);
                let outbox = outbox.clone();
                open.forwarding.push(tokio::spawn(async move {
                    while let Some(bytes) = notified.recv().await {
                        if bytes.len() > MAX_OP_BYTES {
                            continue;
                        }
                        let notify = ToHome::Notify {
                            sub,
                            bytes: B64(bytes),
                        };
                        let Ok(body) = serde_json::to_vec(&notify) else {
                            continue;
                        };
                        // A home that does not keep up loses notifications;
                        // nothing waits on it.
                        if let Err(mpsc::error::TrySendError::Closed(_)) = outbox.try_send(body) {
                            return;
                        }
                    }
                }));
                Ok(Reply::Ok)
            }
            Op::Close { link } => {
                if self.link.as_ref().is_some_and(|open| open.id == link) {
                    self.close_link().await;
                }
                Ok(Reply::Ok)
            }
        }
    }

    /// The connected device `link`, if it is the one open, and only for a
    /// characteristic it offers within one of the filter's services.
    fn open(
        &mut self,
        link: u32,
        service: GattUuid,
        characteristic: GattUuid,
    ) -> Result<&mut Open, RadioError> {
        if !self.filter.services.contains(&service) {
            return Err(RadioError::Refused);
        }
        let open = self
            .link
            .as_mut()
            .filter(|open| open.id == link)
            .ok_or(RadioError::Refused)?;
        let offered =
            open.link.services().iter().any(|found| {
                found.uuid == service && found.characteristics.contains(&characteristic)
            });
        if !offered {
            return Err(RadioError::Refused);
        }
        Ok(open)
    }

    /// Lets the connected device go, whatever the platform does.
    async fn close_link(&mut self) {
        if let Some(open) = self.link.take() {
            for forwarding in open.forwarding {
                forwarding.abort();
            }
            let _ = tokio::time::timeout(CLOSE_WAIT, open.link.close()).await;
        }
    }
}

/// Serves the home's operations until the lending ends: the app stops it,
/// its time is up, the home ends it or asks too much. Whatever the home
/// does, stopping and the time limit end it: they are watched around
/// everything, writing included.
async fn serve(
    endpoint: Endpoint,
    conn: Connection,
    send: SendStream,
    recv: RecvStream,
    mut lent: Lent,
    mut stopped: oneshot::Receiver<()>,
) -> LendEnd {
    let (outbox, queued) = mpsc::channel(OUTBOX);
    let writer = tokio::spawn(write_out(send, queued));
    let deadline = Instant::now() + lent.limits.lasts;
    tracing::info!("this phone lends its radio to its home");
    let end = {
        let work = work(&mut lent, recv, &outbox);
        tokio::select! {
            biased;
            _ = &mut stopped => LendEnd::Stopped,
            () = tokio::time::sleep_until(deadline) => LendEnd::TimeUp,
            end = work => end,
        }
    };
    // Nothing more is asked of the radio from here.
    lent.close_link().await;
    drop(outbox);
    // The last answers reach the home before the connection goes: the
    // writer ends the stream once they are written, and the home hangs up.
    let _ = tokio::time::timeout(LINGER, async {
        let _ = writer.await;
        conn.closed().await
    })
    .await;
    let code = match end {
        LendEnd::TooMany => close::OUTSIDE_RULES,
        _ => close::DONE,
    };
    conn.close(VarInt::from_u32(code), b"");
    let _ = tokio::time::timeout(CLOSE_WAIT, endpoint.close()).await;
    tracing::info!(?end, "this phone stopped lending its radio");
    end
}

/// The home's operations, one at a time, answered in order.
async fn work(lent: &mut Lent, mut recv: RecvStream, outbox: &mpsc::Sender<Vec<u8>>) -> LendEnd {
    loop {
        let Some(frame) = read_frame(&mut recv, MAX_FRAME).await else {
            return LendEnd::HomeEnded;
        };
        let Ok(ToPhone::Ask { id, op }) = serde_json::from_slice(&frame) else {
            return LendEnd::HomeEnded;
        };
        lent.ops = lent.ops.saturating_add(1);
        if lent.ops > lent.limits.ops {
            if let Some(body) = answer(id, Err(RadioError::Refused)) {
                let _ = outbox.send(body).await;
            }
            return LendEnd::TooMany;
        }
        let kind = op.kind();
        let outcome = lent.run(op, outbox).await;
        tracing::debug!(
            op = kind,
            ok = outcome.is_ok(),
            "an operation of the lent radio"
        );
        let Some(body) = answer(id, outcome) else {
            return LendEnd::HomeEnded;
        };
        if outbox.send(body).await.is_err() {
            return LendEnd::HomeEnded;
        }
    }
}

/// Writes whole frames, in order, so nothing cancelled elsewhere ever cuts
/// one in half; ends the stream when nothing more comes.
async fn write_out(mut send: SendStream, mut queued: mpsc::Receiver<Vec<u8>>) {
    while let Some(body) = queued.recv().await {
        if write_frame(&mut send, &body).await.is_none() {
            return;
        }
    }
    let _ = send.finish();
}

/// An operation's answer, as a frame's body.
fn answer(id: u32, outcome: Result<Reply, RadioError>) -> Option<Vec<u8>> {
    let message = match outcome {
        Ok(reply) => ToHome::Done { id, reply },
        Err(error) => ToHome::Failed {
            id,
            error: WireError::from(error),
        },
    };
    serde_json::to_vec(&message)
        .ok()
        .filter(|body| body.len() <= MAX_FRAME)
}
