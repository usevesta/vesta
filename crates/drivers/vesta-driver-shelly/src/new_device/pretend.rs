//! A pretend radio lent to a flow, for tests and `mock_shelly --new`: the
//! pretend devices around ([`MockShelly`] out of its box), as their
//! advertisements and their RPC over Bluetooth, answered by the mock's own
//! handlers. Advertisements are read again at every scan, so a device that
//! locks or joins shows it.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use vesta_core::account::{Advert, GattLink, NearbyRadio, RadioError};
use vesta_core::async_trait;

use super::air::ALLTERCO;
use super::gatt::device::{GattDevice, Wire};
use crate::mock::MockShelly;

/// The write and read size a phone typically negotiates.
const MTU: usize = 185;

/// The devices around, and what was done through it.
pub struct PretendRadio {
    devices: Vec<Arc<MockShelly>>,
    /// Heard only from the second scan on, with how many scans were made.
    later: Vec<Arc<MockShelly>>,
    scans: AtomicUsize,
    wire: Mutex<Wire>,
    gone: Arc<AtomicBool>,
    connects: AtomicUsize,
}

impl PretendRadio {
    pub fn new(devices: Vec<Arc<MockShelly>>) -> Self {
        Self {
            devices,
            later: Vec::new(),
            scans: AtomicUsize::new(0),
            wire: Mutex::new(Wire::default()),
            gone: Arc::new(AtomicBool::new(false)),
            connects: AtomicUsize::new(0),
        }
    }

    /// The devices take the request's length on the other characteristic
    /// (the reading of Shelly's API page).
    #[must_use]
    pub fn swapped(self) -> Self {
        self.wire
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .swapped = true;
        self
    }

    /// `device` is heard from the second scan on: something that turns up
    /// while the flow is under way.
    #[must_use]
    pub fn appearing_later(mut self, device: Arc<MockShelly>) -> Self {
        self.later.push(device);
        self
    }

    /// The phone stops lending it: everything after fails.
    pub fn go(&self) {
        self.gone.store(true, Ordering::Release);
    }

    /// Connections made through it.
    pub fn connects(&self) -> usize {
        self.connects.load(Ordering::Acquire)
    }

    fn check(&self) -> Result<(), RadioError> {
        if self.gone.load(Ordering::Acquire) {
            return Err(RadioError::Gone);
        }
        Ok(())
    }
}

impl std::fmt::Debug for PretendRadio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PretendRadio")
    }
}

#[async_trait]
impl NearbyRadio for PretendRadio {
    async fn scan(&self, listen: Duration) -> Result<Vec<Advert>, RadioError> {
        self.check()?;
        tokio::time::sleep(listen.min(Duration::from_secs(1))).await;
        let first = self.scans.fetch_add(1, Ordering::AcqRel) == 0;
        let later: &[Arc<MockShelly>] = if first { &[] } else { &self.later };
        Ok(self
            .devices
            .iter()
            .chain(later)
            .enumerate()
            .filter_map(|(at, device)| {
                let air = device.on_air()?;
                Some(Advert {
                    id: (at + 1).to_string(),
                    manufacturer_data: vec![(ALLTERCO, air.manufacturer_data)],
                    services: Vec::new(),
                    rssi: air.rssi,
                })
            })
            .collect())
    }

    async fn connect(&self, advert: &str) -> Result<Box<dyn GattLink>, RadioError> {
        self.check()?;
        let at: usize = advert.parse().map_err(|_| RadioError::Refused)?;
        let device = at
            .checked_sub(1)
            .and_then(|at| self.devices.iter().chain(&self.later).nth(at))
            .ok_or(RadioError::OutOfReach)?;
        let air = device.on_air().ok_or(RadioError::OutOfReach)?;
        self.connects.fetch_add(1, Ordering::AcqRel);
        let wire = *self.wire.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(Box::new(Gated {
            device: GattDevice::new(air.handler, wire, MTU),
            radio_gone: Arc::clone(&self.gone),
        }))
    }
}

/// A link that fails once the radio is gone.
struct Gated {
    device: GattDevice,
    radio_gone: Arc<AtomicBool>,
}

#[async_trait]
impl GattLink for Gated {
    fn mtu(&self) -> usize {
        self.device.mtu()
    }

    async fn write(
        &mut self,
        service: vesta_core::account::GattUuid,
        characteristic: vesta_core::account::GattUuid,
        bytes: &[u8],
    ) -> Result<(), RadioError> {
        if self.radio_gone.load(Ordering::Acquire) {
            return Err(RadioError::Gone);
        }
        self.device.write(service, characteristic, bytes).await
    }

    async fn read(
        &mut self,
        service: vesta_core::account::GattUuid,
        characteristic: vesta_core::account::GattUuid,
    ) -> Result<Vec<u8>, RadioError> {
        if self.radio_gone.load(Ordering::Acquire) {
            return Err(RadioError::Gone);
        }
        self.device.read(service, characteristic).await
    }

    async fn subscribe(
        &mut self,
        service: vesta_core::account::GattUuid,
        characteristic: vesta_core::account::GattUuid,
    ) -> Result<tokio::sync::mpsc::Receiver<Vec<u8>>, RadioError> {
        self.device.subscribe(service, characteristic).await
    }

    async fn close(self: Box<Self>) {}
}
