//! Shelly's RPC over Bluetooth, through a radio a phone lends (Shelly's
//! knowledge base, "Communicating with Shelly Devices via Bluetooth Low
//! Energy (BLE) Using RPC"): the request's length (4 bytes, big endian)
//! written to TX control, the request to the data characteristic in chunks
//! no larger than the link allows, then the answer's length read from RX
//! control (0 while there is none) and the answer read from data in chunks
//! until that length. The frames are the JSON-RPC of the device's HTTP API.
//!
//! **Not verified on a device** (`new-devices.md`, "Unverified"):
//! - Shelly's own pages disagree on which of two UUIDs is TX control: the
//!   knowledge base names the one whose bytes spell `_tx_ctl_`, the BLU
//!   TRV's API page the one spelling `_rx_ctl_`. The knowledge base's is
//!   tried first; if the device refuses the length there, the other once,
//!   and whichever worked is kept for the link.
//! - Whether a pause is needed between the length and the request (the
//!   knowledge base's example waits about a second): none is made.
//!
//! What crosses may be the home's Wi-Fi password: frames live in buffers
//! that are wiped when dropped, and nothing here is ever logged.

use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tokio::time::Instant;
use vesta_core::account::{GattLink, GattUuid, RadioError};
use zeroize::Zeroizing;

use super::setup::Setup;

/// The RPC service (`_mOS_RPC_SVC_ID_`).
pub const RPC_SERVICE: GattUuid = GattUuid(0x5f6d_4f53_5f52_5043_5f53_5643_5f49_445f);
/// Requests and answers (`_mOS_RPC_data___`).
pub const DATA: GattUuid = GattUuid(0x5f6d_4f53_5f52_5043_5f64_6174_615f_5f5f);
/// The request's length, as the knowledge base names it (`_mOS_RPC_tx_ctl_`).
pub const TX_CTL: GattUuid = GattUuid(0x5f6d_4f53_5f52_5043_5f74_785f_6374_6c5f);
/// The answer's length, as the knowledge base names it (`_mOS_RPC_rx_ctl_`).
pub const RX_CTL: GattUuid = GattUuid(0x5f6d_4f53_5f52_5043_5f72_785f_6374_6c5f);

/// The longest answer read: anything longer is refused unread.
pub const MAX_ANSWER: usize = 64 * 1024;
/// The smallest chunk: Bluetooth's default ATT payload.
const MIN_CHUNK: usize = 20;
/// How long a device has to have its answer ready.
const ANSWER_WAIT: Duration = Duration::from_secs(10);
/// How long one request may take in all, its answer read: a device that
/// trickles a long answer a byte at a time is cut off.
const CALL_LIMIT: Duration = Duration::from_secs(20);
/// Room for a frame, made before it is written so it never moves (a moved
/// buffer would leave an unwiped copy of the Wi-Fi password behind).
const FRAME_ROOM: usize = 4096;
/// How often its length is asked while there is none.
const POLL: Duration = Duration::from_millis(100);
/// Who asks, in the frame's `src`.
const SRC: &str = "vesta";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BleError {
    #[error("the radio: {0}")]
    Radio(#[from] RadioError),
    #[error("the device's answer is longer than allowed")]
    TooLong,
    #[error("the device's answer could not be read")]
    Garbled,
    #[error("the device did not answer in time")]
    NoAnswer,
    /// The device answered with an error frame; its code.
    #[error("the device refused it ({0})")]
    Device(i64),
}

#[derive(Serialize)]
struct Frame<'a, P: Serialize> {
    id: u64,
    src: &'a str,
    method: &'a str,
    params: &'a P,
}

/// RPC with one Shelly over a link through a lent radio. Only the set-up
/// list's requests can be sent ([`BleRpc::call`] takes a [`Setup`]).
pub struct BleRpc {
    /// `None` once let go.
    link: Option<Box<dyn GattLink>>,
    /// Which characteristic takes the request's length: `Some(false)` the
    /// knowledge base's, `Some(true)` the other; `None` until one worked.
    swapped: Option<bool>,
    next: u64,
}

impl BleRpc {
    pub fn new(link: Box<dyn GattLink>) -> Self {
        Self {
            link: Some(link),
            swapped: None,
            next: 1,
        }
    }

    /// Sends one request of the set-up list that may go over Bluetooth
    /// ([`Setup::over_bluetooth`]); the answer's `result`.
    pub async fn call(&mut self, setup: &Setup<'_>) -> Result<Value, BleError> {
        if !setup.over_bluetooth() {
            return Err(BleError::Radio(RadioError::Refused));
        }
        self.request(setup.method(), &setup.params()).await
    }

    /// Any method, within [`CALL_LIMIT`]. Not public: the set-up list is
    /// the only way in from outside this module.
    async fn request<P: Serialize>(&mut self, method: &str, params: &P) -> Result<Value, BleError> {
        tokio::time::timeout(CALL_LIMIT, self.exchange(method, params))
            .await
            .unwrap_or(Err(BleError::NoAnswer))
    }

    fn link(&mut self) -> Result<&mut Box<dyn GattLink>, BleError> {
        self.link.as_mut().ok_or(BleError::Radio(RadioError::Gone))
    }

    async fn exchange<P: Serialize>(
        &mut self,
        method: &str,
        params: &P,
    ) -> Result<Value, BleError> {
        let id = self.next;
        self.next += 1;
        let mut frame = Zeroizing::new(Vec::with_capacity(FRAME_ROOM));
        serde_json::to_writer(
            &mut *frame,
            &Frame {
                id,
                src: SRC,
                method,
                params,
            },
        )
        .map_err(|_| BleError::Garbled)?;
        let len = u32::try_from(frame.len())
            .map_err(|_| BleError::TooLong)?
            .to_be_bytes();
        let (_, rx) = self.announce(&len).await?;
        let link = self.link()?;
        let chunk = link.mtu().max(MIN_CHUNK);
        for part in frame.chunks(chunk) {
            link.write(RPC_SERVICE, DATA, part).await?;
        }
        drop(frame);

        let deadline = Instant::now() + ANSWER_WAIT;
        let len = loop {
            let bytes = self.link()?.read(RPC_SERVICE, rx).await?;
            let len = <[u8; 4]>::try_from(bytes.as_slice()).map_err(|_| BleError::Garbled)?;
            let len = u32::from_be_bytes(len);
            if len > 0 {
                break usize::try_from(len).map_err(|_| BleError::TooLong)?;
            }
            if Instant::now() >= deadline {
                return Err(BleError::NoAnswer);
            }
            tokio::time::sleep(POLL).await;
        };
        if len > MAX_ANSWER {
            return Err(BleError::TooLong);
        }
        let mut answer = Zeroizing::new(Vec::with_capacity(len));
        while answer.len() < len {
            let part = self.link()?.read(RPC_SERVICE, DATA).await?;
            if part.is_empty() || answer.len() + part.len() > len {
                return Err(BleError::Garbled);
            }
            answer.extend_from_slice(&part);
        }
        let answer: Value = serde_json::from_slice(&answer).map_err(|_| BleError::Garbled)?;
        if answer.get("id").and_then(Value::as_u64) != Some(id) {
            return Err(BleError::Garbled);
        }
        if let Some(error) = answer.get("error") {
            return Err(BleError::Device(
                error.get("code").and_then(Value::as_i64).unwrap_or(0),
            ));
        }
        answer.get("result").cloned().ok_or(BleError::Garbled)
    }

    /// Writes the request's length where the device takes it; the
    /// characteristic its answer's length is read from.
    async fn announce(&mut self, len: &[u8; 4]) -> Result<(GattUuid, GattUuid), BleError> {
        let pair = |swapped: bool| {
            if swapped {
                (RX_CTL, TX_CTL)
            } else {
                (TX_CTL, RX_CTL)
            }
        };
        if let Some(swapped) = self.swapped {
            let (tx, rx) = pair(swapped);
            self.link()?.write(RPC_SERVICE, tx, len).await?;
            return Ok((tx, rx));
        }
        for swapped in [false, true] {
            let (tx, rx) = pair(swapped);
            match self.link()?.write(RPC_SERVICE, tx, len).await {
                Ok(()) => {
                    self.swapped = Some(swapped);
                    return Ok((tx, rx));
                }
                Err(RadioError::Refused) if !swapped => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(BleError::Radio(RadioError::Refused))
    }

    /// Which characteristic took the request's length: `Some(false)` the
    /// knowledge base's TX control, `Some(true)` the other (the API page's
    /// reading); `None` before the first request.
    pub fn length_swapped(&self) -> Option<bool> {
        self.swapped
    }

    /// Lets the device go. Nothing more can be sent through it.
    pub async fn shut(&mut self) {
        if let Some(link) = self.link.take() {
            link.close().await;
        }
    }

    /// Lets the device go.
    pub async fn close(mut self) {
        self.shut().await;
    }
}

impl std::fmt::Debug for BleRpc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BleRpc")
    }
}

/// The device's side of the same framing, for pretend devices (the mock's
/// radio and tests): answers each request with `handler`.
#[cfg(any(test, feature = "mock"))]
pub mod device {
    use std::sync::{Arc, Mutex, PoisonError};

    use serde_json::{Value, json};
    use tokio::sync::mpsc;
    use vesta_core::account::{GattLink, GattUuid, RadioError};
    use vesta_core::async_trait;

    use super::{DATA, RPC_SERVICE, RX_CTL, TX_CTL};

    /// Answers one request: `Ok(result)` or `Err((code, message))`.
    pub type Handler = Arc<dyn Fn(&str, &Value) -> Result<Value, (i64, String)> + Send + Sync>;

    /// How the pretend device behaves on the wire.
    #[derive(Debug, Clone, Copy, Default)]
    pub struct Wire {
        /// Takes the request's length on the other characteristic (the API
        /// page's reading of the UUIDs).
        pub swapped: bool,
        /// Answers with this many bytes of junk after a valid length.
        pub announce_more: Option<u32>,
    }

    #[derive(Default)]
    struct State {
        expected: Option<usize>,
        request: Vec<u8>,
        answer: Vec<u8>,
        read: usize,
    }

    /// One connection to a pretend Shelly, speaking its framing.
    pub struct GattDevice {
        handler: Handler,
        wire: Wire,
        mtu: usize,
        state: Arc<Mutex<State>>,
    }

    impl GattDevice {
        pub fn new(handler: Handler, wire: Wire, mtu: usize) -> Self {
            Self {
                handler,
                wire,
                mtu,
                state: Arc::default(),
            }
        }

        fn controls(&self) -> (GattUuid, GattUuid) {
            if self.wire.swapped {
                (RX_CTL, TX_CTL)
            } else {
                (TX_CTL, RX_CTL)
            }
        }

        fn answer(&self, request: &[u8]) -> Vec<u8> {
            let request: Value = serde_json::from_slice(request).unwrap_or(Value::Null);
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            let method = request.get("method").and_then(Value::as_str).unwrap_or("");
            let params = request.get("params").cloned().unwrap_or(Value::Null);
            let frame = match (self.handler)(method, &params) {
                Ok(result) => {
                    json!({ "id": id, "src": "shelly", "dst": "vesta", "result": result })
                }
                Err((code, message)) => json!({
                    "id": id, "src": "shelly", "dst": "vesta",
                    "error": { "code": code, "message": message },
                }),
            };
            serde_json::to_vec(&frame).unwrap_or_default()
        }
    }

    #[async_trait]
    impl GattLink for GattDevice {
        fn mtu(&self) -> usize {
            self.mtu
        }

        async fn write(
            &mut self,
            service: GattUuid,
            characteristic: GattUuid,
            bytes: &[u8],
        ) -> Result<(), RadioError> {
            let (tx, _) = self.controls();
            if service != RPC_SERVICE || bytes.len() > self.mtu.max(20) {
                return Err(RadioError::Refused);
            }
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if characteristic == tx {
                let len = <[u8; 4]>::try_from(bytes).map_err(|_| RadioError::Refused)?;
                state.expected = Some(u32::from_be_bytes(len) as usize);
                state.request.clear();
                state.answer.clear();
                state.read = 0;
                return Ok(());
            }
            if characteristic != DATA {
                return Err(RadioError::Refused);
            }
            let expected = state.expected.ok_or(RadioError::Refused)?;
            state.request.extend_from_slice(bytes);
            if state.request.len() >= expected {
                let request = std::mem::take(&mut state.request);
                state.expected = None;
                state.answer = self.answer(&request);
            }
            Ok(())
        }

        async fn read(
            &mut self,
            service: GattUuid,
            characteristic: GattUuid,
        ) -> Result<Vec<u8>, RadioError> {
            let (_, rx) = self.controls();
            if service != RPC_SERVICE {
                return Err(RadioError::Refused);
            }
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if characteristic == rx {
                let left = state.answer.len() - state.read;
                let len = self
                    .wire
                    .announce_more
                    .unwrap_or(u32::try_from(left).unwrap_or(u32::MAX));
                return Ok(len.to_be_bytes().to_vec());
            }
            if characteristic != DATA {
                return Err(RadioError::Refused);
            }
            let from = state.read;
            let to = (from + self.mtu).min(state.answer.len());
            state.read = to;
            Ok(state.answer[from..to].to_vec())
        }

        async fn subscribe(
            &mut self,
            _service: GattUuid,
            _characteristic: GattUuid,
        ) -> Result<mpsc::Receiver<Vec<u8>>, RadioError> {
            Err(RadioError::Refused)
        }

        async fn close(self: Box<Self>) {}
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::device::{GattDevice, Handler, Wire};
    use super::*;

    fn echo(seen: Asked) -> Handler {
        Arc::new(move |method, params| {
            seen.lock()
                .unwrap()
                .push((method.to_owned(), params.clone()));
            match method {
                "Shelly.GetDeviceInfo" => {
                    Ok(json!({ "id": "shellyplus1pm-000000000001", "provision": "pending" }))
                }
                "Big.Answer" => Ok(json!({ "text": "x".repeat(5_000) })),
                _ => Err((-114, "Method not found".to_owned())),
            }
        })
    }

    /// What the pretend device was asked.
    type Asked = Arc<Mutex<Vec<(String, Value)>>>;

    fn connect(wire: Wire, mtu: usize) -> (BleRpc, Asked) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let device = GattDevice::new(echo(Arc::clone(&seen)), wire, mtu);
        (BleRpc::new(Box::new(device)), seen)
    }

    #[tokio::test]
    async fn a_request_and_its_answer_cross_in_chunks() {
        let (mut rpc, seen) = connect(Wire::default(), 20);
        let info = rpc
            .request("Shelly.GetDeviceInfo", &json!({ "ident": true }))
            .await
            .unwrap();
        assert_eq!(info["provision"], "pending");
        // Longer than one read, in chunks of 20.
        let big = rpc.request("Big.Answer", &json!({})).await.unwrap();
        assert_eq!(big["text"].as_str().unwrap().len(), 5_000);
        assert_eq!(
            rpc.request("Nope.Nope", &json!({})).await.err(),
            Some(BleError::Device(-114))
        );
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen[0],
            ("Shelly.GetDeviceInfo".to_owned(), json!({ "ident": true }))
        );
    }

    #[tokio::test]
    async fn the_protection_is_never_sent_over_the_air() {
        let (mut rpc, seen) = connect(Wire::default(), 185);
        let auth = Setup::SetAuth {
            realm: "shellyplus1pm-00005e005310",
            ha1: "ha1",
        };
        for setup in [auth, Setup::ApOff, Setup::BleRpcOff] {
            assert_eq!(
                rpc.call(&setup).await.err(),
                Some(BleError::Radio(RadioError::Refused))
            );
        }
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_other_reading_of_the_uuids_is_tried_once_and_kept() {
        let (mut rpc, _) = connect(
            Wire {
                swapped: true,
                ..Wire::default()
            },
            185,
        );
        rpc.request("Shelly.GetDeviceInfo", &json!({}))
            .await
            .unwrap();
        assert_eq!(rpc.swapped, Some(true));
        rpc.request("Shelly.GetDeviceInfo", &json!({}))
            .await
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_too_long_or_never_ready_is_refused() {
        let (mut rpc, _) = connect(
            Wire {
                announce_more: Some(u32::try_from(MAX_ANSWER).unwrap() + 1),
                ..Wire::default()
            },
            185,
        );
        assert_eq!(
            rpc.request("Shelly.GetDeviceInfo", &json!({})).await.err(),
            Some(BleError::TooLong)
        );
        let (mut rpc, _) = connect(
            Wire {
                announce_more: Some(0),
                ..Wire::default()
            },
            185,
        );
        assert_eq!(
            rpc.request("Shelly.GetDeviceInfo", &json!({})).await.err(),
            Some(BleError::NoAnswer)
        );
    }
}
