//! Lending this phone's Bluetooth to its home for "Something new"
//! (`docs/architecture/new-devices.md`, "The borrowed radio").
//!
//! The page calls `phone_radio_lend` once the home's flow says it needs a
//! phone next to the new device, with the flow's id. The link
//! (`vesta_link::radio::lend`) then serves what the home asks, within the
//! phone's own rules, until:
//! - the flow ends;
//! - the person leaves the screen (Android pauses the app: `Radio.kt` lets
//!   the device go and says so);
//! - or the page calls `phone_radio_stop`.
//!
//! One lending at a time; a new one stops the last first.
//!
//! Android only for now (`Radio.kt` in the phone plugin). Elsewhere the
//! answer is [`RadioLend::Unavailable`]. iOS will need CoreBluetooth in the
//! plugin's Swift, and `NSBluetoothAlwaysUsageDescription` in
//! `Info.ios.plist`.

// Only Android lends (`phone_radio_lend` answers `Unavailable` elsewhere).
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use tauri::{AppHandle, Runtime, State};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use vesta_core::account::{GattUuid, RadioError};
use vesta_link::radio::{LendError, LendLimits, Lending, Radio};

use super::{Phone, PhoneError, PhoneShell, blocking};

/// How `phone_radio_lend` went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export_to = "phone-shell/"))]
#[serde(rename_all = "snake_case")]
pub enum RadioLend {
    /// Lent: the home's flow uses it until the flow ends, the app leaves
    /// the screen, or `phone_radio_stop`.
    Lent,
    /// Bluetooth may not be used yet: not asked, or refused once (`ask`
    /// shows the phone's own question).
    Ask,
    /// Refused for good: only the phone's settings can change it.
    Refused,
    /// Bluetooth is off.
    Off,
    /// This phone cannot lend its Bluetooth (not built for it yet).
    Unavailable,
    /// Only at home, on the home's Wi-Fi.
    NotAtHome,
    /// The home did not take it: no flow of this phone's by that id (or it
    /// ended), the phone is no longer an admin or part of the home, or the
    /// home asked for more than the phone ever lends.
    NotTaken,
    /// The home is busy; try again in a moment.
    Busy,
    /// The home did not answer.
    Unreachable,
    /// Stopped before the home took it: the app left the screen, or
    /// `phone_radio_stop`.
    Stopped,
}

/// The lending running, if any.
#[derive(Default)]
pub(super) struct Lendings {
    /// One `phone_radio_lend` at a time.
    starting: tokio::sync::Mutex<()>,
    current: Mutex<Current>,
    /// Whether the plugin's "left the screen" is listened to (Android).
    watching: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct Current {
    /// Bumped by every stop: a lending still connecting is let go when it
    /// arrives.
    stops: u64,
    /// What stops the lending (dropped, it stops too) and its end.
    running: Option<(oneshot::Sender<()>, JoinHandle<()>)>,
}

impl Lendings {
    fn current(&self) -> std::sync::MutexGuard<'_, Current> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stops the lending now, without waiting (Android's main thread).
    pub(super) fn stop_now(&self) -> Option<JoinHandle<()>> {
        let mut current = self.current();
        current.stops = current.stops.wrapping_add(1);
        // Dropping the sender stops it.
        current.running.take().map(|(_stop, done)| done)
    }

    /// Stops the lending and waits until the device is let go.
    pub(super) async fn stop(&self) {
        if let Some(done) = self.stop_now() {
            let _ = done.await;
        }
    }

    fn stops(&self) -> u64 {
        self.current().stops
    }

    /// Keeps `lending` running, unless a stop came since `stops`.
    async fn keep(&self, lending: Lending, stops: u64) -> RadioLend {
        let late = {
            let mut current = self.current();
            if current.stops == stops {
                let (stop, stopped) = oneshot::channel();
                let done = tokio::spawn(run(lending, stopped));
                current.running = Some((stop, done));
                None
            } else {
                Some(lending)
            }
        };
        match late {
            None => RadioLend::Lent,
            Some(lending) => {
                lending.stop().await;
                RadioLend::Stopped
            }
        }
    }
}

/// Lets `lending` run until it ends or `stopped` says (or goes).
async fn run(mut lending: Lending, stopped: oneshot::Receiver<()>) {
    let end = tokio::select! {
        end = lending.ended() => end,
        _ = stopped => lending.stop().await,
    };
    tracing::info!(?end, "the phone's Bluetooth is no longer lent");
}

impl Lendings {
    /// Whether a lending is running now.
    #[cfg(test)]
    pub(super) fn running(&self) -> bool {
        self.current()
            .running
            .as_ref()
            .is_some_and(|(_, done)| !done.is_finished())
    }
}

impl Phone {
    /// Lends `radio` to the flow `session` of the home the page calls `id`.
    pub(super) async fn lend_radio(
        &self,
        id: &str,
        session: &str,
        radio: Arc<dyn Radio>,
    ) -> Result<RadioLend, PhoneError> {
        let lendings = &self.radio;
        let _one = lendings.starting.lock().await;
        let entry = self.entry(id)?;
        // The last one is let go first: one device at a time.
        lendings.stop().await;
        let stops = lendings.stops();
        let homes = self.proxy.homes().clone();
        let hub = entry.home.hub;
        let key = blocking(move || homes.key(&hub)).await.map_err(|error| {
            tracing::warn!("could not read this phone's key for its home: {error}");
            PhoneError::Failed
        })?;
        let lent = vesta_link::radio::lend(
            &entry.home,
            key,
            &self.settings.client,
            session,
            radio,
            LendLimits::default(),
        )
        .await;
        match lent {
            Ok(lending) => Ok(lendings.keep(lending, stops).await),
            Err(error) => {
                tracing::info!("the home did not take the phone's Bluetooth: {error}");
                Ok(not_lent(error))
            }
        }
    }
}

fn not_lent(error: LendError) -> RadioLend {
    match error {
        LendError::NotAtHome => RadioLend::NotAtHome,
        LendError::Busy => RadioLend::Busy,
        LendError::Unreachable => RadioLend::Unreachable,
        LendError::NotPaired
        | LendError::NotAdmin
        | LendError::NotLent
        | LendError::OutsideRules => RadioLend::NotTaken,
    }
}

/// What the Kotlin side's failure code means (`RadioFailure`).
fn radio_error(code: &str) -> RadioError {
    match code {
        "out_of_reach" => RadioError::OutOfReach,
        "timeout" => RadioError::Timeout,
        "gone" | "bluetooth_off" => RadioError::Gone,
        _ => RadioError::Refused,
    }
}

/// The UUIDs the Kotlin side named, in the usual form; others are left out.
fn uuids(texts: &[String]) -> Vec<GattUuid> {
    texts.iter().filter_map(|text| text.parse().ok()).collect()
}

/// `phone_radio_lend`: lends this phone's Bluetooth to the flow `session`
/// of the home `home` (the page's id for it); with `ask`, the phone's own
/// question first when it may not be used yet.
#[tauri::command]
pub async fn phone_radio_lend<R: Runtime>(
    app: AppHandle<R>,
    shell: State<'_, PhoneShell>,
    home: String,
    session: String,
    ask: bool,
) -> Result<RadioLend, PhoneError> {
    #[cfg(target_os = "android")]
    {
        let phone = Arc::clone(shell.phone());
        if let Some(answer) = android::ready(&app, ask).await {
            return Ok(answer);
        }
        android::watch(&app, &phone);
        let radio: Arc<dyn Radio> = Arc::new(android::PluginRadio::new(app));
        phone.lend_radio(&home, &session, radio).await
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, shell, home, session, ask);
        Ok(RadioLend::Unavailable)
    }
}

/// `phone_radio_stop`: stops lending (the person left the flow); the device
/// is let go before it answers.
#[tauri::command]
pub async fn phone_radio_stop(shell: State<'_, PhoneShell>) -> Result<(), PhoneError> {
    shell.phone().radio.stop().await;
    Ok(())
}

#[cfg(target_os = "android")]
mod android {
    use std::sync::Weak;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use tauri::Manager;
    use tauri_plugin_vesta_phone::{
        CameraPermission as Permission, Phone as NativePhone, RadioCallError,
    };
    use tokio::sync::mpsc;
    use vesta_core::account::RadioFilter;
    use vesta_core::async_trait;
    use vesta_link::radio::{FoundService, Heard, RadioLink};

    use super::*;

    /// Runs `op` against the plugin, off the async threads (each call waits
    /// for the Kotlin side).
    async fn call<R: Runtime, T: Send + 'static>(
        app: &AppHandle<R>,
        op: impl FnOnce(&NativePhone<R>) -> Result<T, RadioCallError> + Send + 'static,
    ) -> Result<T, RadioError> {
        let app = app.clone();
        tokio::task::spawn_blocking(move || {
            let native = app.try_state::<NativePhone<R>>().ok_or(RadioError::Gone)?;
            op(&native).map_err(|RadioCallError(code)| radio_error(&code))
        })
        .await
        .unwrap_or(Err(RadioError::Gone))
    }

    /// Whether Bluetooth can be lent as the phone says it is; `None`: it can.
    fn not_ready(state: Permission, on: bool) -> Option<RadioLend> {
        match state {
            Permission::Granted if on => None,
            Permission::Granted => Some(RadioLend::Off),
            Permission::Prompt | Permission::PromptWithRationale => Some(RadioLend::Ask),
            Permission::Denied => Some(RadioLend::Refused),
        }
    }

    /// Whether Bluetooth can be lent now; `None`: it can.
    pub(super) async fn ready<R: Runtime>(app: &AppHandle<R>, ask: bool) -> Option<RadioLend> {
        let app = app.clone();
        let answer = tokio::task::spawn_blocking(move || {
            app.try_state::<NativePhone<R>>()
                .map(|native| native.radio_permission(ask))
        })
        .await;
        match answer {
            Ok(Some(Ok(ready))) => not_ready(ready.state, ready.on),
            Ok(Some(Err(error))) => {
                tracing::warn!(%error, "could not tell whether Bluetooth may be used");
                Some(RadioLend::Unavailable)
            }
            _ => Some(RadioLend::Unavailable),
        }
    }

    /// Stops lending when the app leaves the screen (`Radio.kt` has let the
    /// device go already). Once per run.
    pub(super) fn watch<R: Runtime>(app: &AppHandle<R>, phone: &Arc<Phone>) {
        if phone.radio.watching.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(native) = app.try_state::<NativePhone<R>>() else {
            return;
        };
        let weak: Weak<Phone> = Arc::downgrade(phone);
        let watched = native.watch_radio(move || {
            if let Some(phone) = weak.upgrade() {
                // Android's main thread: no waiting here.
                drop(phone.radio.stop_now());
            }
        });
        if let Err(error) = watched {
            tracing::warn!(%error, "could not listen for the app leaving the screen");
            phone.radio.watching.store(false, Ordering::SeqCst);
        }
    }

    /// The phone's Bluetooth through the plugin (`Radio.kt`).
    pub(super) struct PluginRadio<R: Runtime>(AppHandle<R>);

    impl<R: Runtime> PluginRadio<R> {
        pub(super) fn new(app: AppHandle<R>) -> Self {
            Self(app)
        }
    }

    impl<R: Runtime> Drop for PluginRadio<R> {
        /// The lending is over: the device is let go, and a scan ends.
        fn drop(&mut self) {
            let app = self.0.clone();
            drop(tokio::task::spawn_blocking(move || {
                if let Some(native) = app.try_state::<NativePhone<R>>() {
                    native.radio_close();
                }
            }));
        }
    }

    #[async_trait]
    impl<R: Runtime> Radio for PluginRadio<R> {
        async fn scan(
            &self,
            filter: &RadioFilter,
            listen: Duration,
        ) -> Result<Vec<Heard>, RadioError> {
            let ids = filter.manufacturer_ids.clone();
            let services: Vec<String> = filter.services.iter().map(ToString::to_string).collect();
            let listen_ms = u64::try_from(listen.as_millis()).unwrap_or(u64::MAX);
            let heard = call(&self.0, move |native| {
                native.radio_scan(&ids, &services, listen_ms)
            })
            .await?;
            Ok(heard
                .into_iter()
                .map(|one| Heard {
                    device: one.device,
                    manufacturer_data: one
                        .manufacturer
                        .into_iter()
                        .filter_map(|(id, data)| STANDARD.decode(data).ok().map(|data| (id, data)))
                        .collect(),
                    services: uuids(&one.services),
                    rssi: one.rssi,
                })
                .collect())
        }

        async fn connect(&self, device: &str) -> Result<Box<dyn RadioLink>, RadioError> {
            let device = device.to_owned();
            let connected = call(&self.0, move |native| native.radio_connect(&device)).await?;
            let services = connected
                .services
                .into_iter()
                .filter_map(|service| {
                    Some(FoundService {
                        uuid: service.uuid.parse().ok()?,
                        characteristics: uuids(&service.characteristics),
                    })
                })
                .collect();
            Ok(Box::new(PluginLink {
                app: self.0.clone(),
                services,
                mtu: connected.mtu,
            }))
        }
    }

    /// One device connected through the plugin.
    struct PluginLink<R: Runtime> {
        app: AppHandle<R>,
        services: Vec<FoundService>,
        mtu: usize,
    }

    #[async_trait]
    impl<R: Runtime> RadioLink for PluginLink<R> {
        fn services(&self) -> &[FoundService] {
            &self.services
        }

        fn mtu(&self) -> usize {
            self.mtu
        }

        async fn write(
            &mut self,
            service: GattUuid,
            characteristic: GattUuid,
            bytes: &[u8],
        ) -> Result<(), RadioError> {
            let bytes = STANDARD.encode(bytes);
            call(&self.app, move |native| {
                native.radio_write(&service.to_string(), &characteristic.to_string(), &bytes)
            })
            .await
        }

        async fn read(
            &mut self,
            service: GattUuid,
            characteristic: GattUuid,
        ) -> Result<Vec<u8>, RadioError> {
            let bytes = call(&self.app, move |native| {
                native.radio_read(&service.to_string(), &characteristic.to_string())
            })
            .await?;
            STANDARD.decode(bytes).map_err(|_| RadioError::Refused)
        }

        /// Not built on Android yet: no flow subscribes so far (Shelly's
        /// reads). Refused, so a flow that needs it says so.
        async fn subscribe(
            &mut self,
            _service: GattUuid,
            _characteristic: GattUuid,
        ) -> Result<mpsc::Receiver<Vec<u8>>, RadioError> {
            Err(RadioError::Refused)
        }

        async fn close(self: Box<Self>) {
            let _ = call(&self.app, |native| {
                native.radio_close();
                Ok(())
            })
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_kotlin_side_says_means_what_it_should() {
        assert_eq!(radio_error("out_of_reach"), RadioError::OutOfReach);
        assert_eq!(radio_error("timeout"), RadioError::Timeout);
        assert_eq!(radio_error("gone"), RadioError::Gone);
        assert_eq!(radio_error("bluetooth_off"), RadioError::Gone);
        assert_eq!(radio_error("refused"), RadioError::Refused);
        assert_eq!(radio_error("anything else"), RadioError::Refused);
        assert_eq!(
            uuids(&[
                "5f6d4f53-5f52-5043-5f53-56435f49445f".to_owned(),
                "not one".to_owned(),
            ]),
            [GattUuid(0x5f6d4f53_5f52_5043_5f53_56435f49445f)]
        );
    }

    #[test]
    fn a_home_that_does_not_take_it_is_said_plainly() {
        assert_eq!(not_lent(LendError::NotAtHome), RadioLend::NotAtHome);
        assert_eq!(not_lent(LendError::Busy), RadioLend::Busy);
        assert_eq!(not_lent(LendError::Unreachable), RadioLend::Unreachable);
        for error in [
            LendError::NotPaired,
            LendError::NotAdmin,
            LendError::NotLent,
            LendError::OutsideRules,
        ] {
            assert_eq!(not_lent(error), RadioLend::NotTaken);
        }
    }

    #[test]
    fn a_stop_counts_even_with_nothing_lent() {
        let lendings = Lendings::default();
        let before = lendings.stops();
        assert!(lendings.stop_now().is_none());
        assert_ne!(lendings.stops(), before);
    }
}
