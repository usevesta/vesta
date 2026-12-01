//! A phone's Bluetooth, lent to a flow of something new
//! (`docs/architecture/new-devices.md`, "The borrowed radio"). The link has
//! checked the phone's key, that it is an admin's and on the home network;
//! here the radio is bound to the session it names, only if that phone
//! started it, and every operation checks again that the phone is still an
//! admin of the home and the session still there.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use subtle::ConstantTimeEq;
use tokio::sync::mpsc;
use vesta_core::account::{Advert, GattLink, GattUuid, NearbyRadio, RadioError};
use vesta_core::async_trait;
use vesta_core::pairing::{LentRadio, PhoneLink, PhoneRole};

use super::{Accounts, SignIn, Starter, ended};

/// Numbers the radios bound, so a radio that ends after another replaced
/// it does not take the new one away.
static NEXT_RADIO: AtomicU64 = AtomicU64::new(1);

/// Binds each radio phones lend to its flow, while the Hub runs.
pub(super) async fn serve(accounts: Weak<Accounts>, mut radios: mpsc::Receiver<LentRadio>) {
    while let Some(lent) = radios.recv().await {
        let Some(accounts) = accounts.upgrade() else {
            return;
        };
        tokio::spawn(bind(accounts, lent));
    }
}

/// Binds `lent` to the session it names, or drops it (the phone is told
/// no). Then waits for the lending to end and tells the flow.
async fn bind(accounts: Arc<Accounts>, lent: LentRadio) {
    let Some(link) = accounts.runtime.phone_link().cloned() else {
        return;
    };
    let phone_id = lent.phone_id().to_owned();
    if !is_admin(link.as_ref(), &phone_id).await {
        return;
    }
    let found = {
        let sessions = accounts.sessions();
        sessions
            .list
            .iter()
            .find(|session| bool::from(session.id.as_bytes().ct_eq(lent.session().as_bytes())))
            .filter(|session| {
                session.at_home_only
                    && !ended(session)
                    && session.starter == Starter::Phone(phone_id.clone())
            })
            .and_then(|session| {
                let filter = session.filter.clone()?;
                Some((
                    Arc::clone(&session.state),
                    Arc::clone(&session.dropped),
                    filter,
                ))
            })
    };
    // Nothing of the Hub's is held while the lending lasts but this flow.
    drop(accounts);
    let Some((state, dropped, filter)) = found else {
        // Not this phone's flow, ended, or one that takes no radio.
        return;
    };
    let Some((radio, lease)) = lent.accept(filter) else {
        // The phone went while the Hub decided.
        return;
    };
    let ended = lease.ended();
    let check = Arc::new(Check {
        phone_id,
        link,
        dropped,
    });
    let radio: Arc<dyn NearbyRadio> = Arc::new(Checked { radio, check });
    let number = NEXT_RADIO.fetch_add(1, Ordering::Relaxed);
    {
        let mut state = state.lock().await;
        let SignIn::Open {
            flow, radio: slot, ..
        } = &mut *state
        else {
            // Ended meanwhile: the lease goes, and the phone is let go.
            return;
        };
        if lease.is_ended() {
            // Gone already: it never takes the place of a live one.
            return;
        }
        if slot.take().is_some() {
            flow.radio_gone();
        }
        *slot = Some((number, lease));
        flow.attach_radio(radio);
    }
    tracing::info!("a phone's radio is lent to a flow");
    ended.await;
    let mut state = state.lock().await;
    if let SignIn::Open {
        flow, radio: slot, ..
    } = &mut *state
        && slot.as_ref().is_some_and(|(current, _)| *current == number)
    {
        *slot = None;
        flow.radio_gone();
        tracing::info!("the phone's radio is gone");
    }
}

/// Whether `phone_id` is, right now, an admin's phone of this home.
async fn is_admin(link: &dyn PhoneLink, phone_id: &str) -> bool {
    link.phone(phone_id)
        .await
        .is_some_and(|phone| phone.role == PhoneRole::Admin)
}

/// What every operation checks first.
struct Check {
    phone_id: String,
    link: Arc<dyn PhoneLink>,
    dropped: Arc<AtomicBool>,
}

impl Check {
    async fn allowed(&self) -> Result<(), RadioError> {
        if self.dropped.load(Ordering::Acquire)
            || !is_admin(self.link.as_ref(), &self.phone_id).await
        {
            return Err(RadioError::Gone);
        }
        Ok(())
    }
}

/// The lent radio as the flow sees it.
struct Checked {
    radio: Arc<dyn NearbyRadio>,
    check: Arc<Check>,
}

#[async_trait]
impl NearbyRadio for Checked {
    async fn scan(&self, listen: Duration) -> Result<Vec<Advert>, RadioError> {
        self.check.allowed().await?;
        self.radio.scan(listen).await
    }

    async fn connect(&self, advert: &str) -> Result<Box<dyn GattLink>, RadioError> {
        self.check.allowed().await?;
        let link = self.radio.connect(advert).await?;
        Ok(Box::new(CheckedLink {
            link,
            check: Arc::clone(&self.check),
        }))
    }
}

struct CheckedLink {
    link: Box<dyn GattLink>,
    check: Arc<Check>,
}

#[async_trait]
impl GattLink for CheckedLink {
    fn mtu(&self) -> usize {
        self.link.mtu()
    }

    async fn write(
        &mut self,
        service: GattUuid,
        characteristic: GattUuid,
        bytes: &[u8],
    ) -> Result<(), RadioError> {
        self.check.allowed().await?;
        self.link.write(service, characteristic, bytes).await
    }

    async fn read(
        &mut self,
        service: GattUuid,
        characteristic: GattUuid,
    ) -> Result<Vec<u8>, RadioError> {
        self.check.allowed().await?;
        self.link.read(service, characteristic).await
    }

    async fn subscribe(
        &mut self,
        service: GattUuid,
        characteristic: GattUuid,
    ) -> Result<mpsc::Receiver<Vec<u8>>, RadioError> {
        self.check.allowed().await?;
        self.link.subscribe(service, characteristic).await
    }

    async fn close(self: Box<Self>) {
        self.link.close().await;
    }
}
