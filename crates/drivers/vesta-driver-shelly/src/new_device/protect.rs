//! Protecting a device just set up (`new-devices.md`, section 4, steps 11
//! to 14), as the work a flow leaves once its entry is saved: it runs to
//! its end whatever happens to the screen.
//!
//! The entry was saved first with a password the home made, marked
//! "protection pending". Then, on the home network:
//! - immediately before, it must still be the device seen and have no
//!   password, or already the home's (a run before this one got that far);
//!   anyone else's means its entry is removed;
//! - its entry must still be there as saved: the household may have taken
//!   it out meanwhile, and then nothing is sent;
//! - `Shelly.SetAuth` gives it the password's `ha1`, and one request with
//!   the password proves it (refused without, answered with). The password
//!   itself is never sent; `ha1` is as good as it for the device, and goes
//!   over the home network in the clear to a device without HTTPS;
//! - its access point and its RPC over Bluetooth are switched off and read
//!   back;
//! - it is checked again as it left the factory, its cloud still off, now
//!   with its password: anything changed on the way removes its entry;
//! - the mark is cleared.
//!
//! When the device cannot be reached, nothing is undone: the entry keeps
//! its mark, and the device works, without a password yet.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use vesta_core::account::{AfterSaving, SavedDevices};
use vesta_core::{DeviceId, async_trait};
use zeroize::Zeroizing;

use super::near::{self, Found};
use super::setup::Setup;
use crate::config::{Address, Route, ShellyConfig};
use crate::digest;
use crate::discovery::DeviceInfo;
use crate::http::Http;
use crate::rpc::Failure;

/// The work left after saving a device set up from its box.
pub struct Protect {
    /// The entry saved for it.
    pub(crate) entry: DeviceId,
    /// Its settings as saved (with the password, and the mark).
    pub(crate) config: ShellyConfig,
    /// The id it gave over the radio.
    pub(crate) shelly_id: String,
    pub(crate) request: Duration,
}

impl std::fmt::Debug for Protect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Protect")
    }
}

/// How protecting it went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Protected {
    Done,
    /// Someone else put a password on it: its entry goes.
    Taken,
    /// It is not as it left the factory any more: its entry goes.
    Changed,
    /// Not reached, or it did not do it: the mark stays.
    NotYet,
}

#[async_trait]
impl AfterSaving for Protect {
    async fn run(self: Box<Self>, home: Arc<dyn SavedDevices>) {
        let entry = self.entry.clone();
        match protect(&self, home.as_ref()).await {
            Protected::Done => {
                let mut config = self.config.clone();
                config.protection_pending = false;
                let cleared = match serde_json::to_value(&config) {
                    Ok(config) => home.set_config(&entry, config).await.is_ok(),
                    Err(_) => false,
                };
                if cleared {
                    tracing::info!(device = %entry, "a new device has its password");
                } else {
                    tracing::warn!(device = %entry, "a new device has its password; its mark could not be cleared");
                }
            }
            outcome @ (Protected::Taken | Protected::Changed) => {
                tracing::warn!(device = %entry, ?outcome, "a new device was not as expected: taken out of the home");
                let _ = home.remove(&entry).await;
            }
            Protected::NotYet => {
                tracing::warn!(device = %entry, "a new device could not be given its password yet");
            }
        }
    }
}

/// How the entry reaches its device: its address, and HTTPS to its pinned
/// key when it has one (never plain HTTP then).
fn route_of(config: &ShellyConfig) -> Option<Route> {
    Some(Route {
        address: Address::parse(&config.host).ok()?,
        https: config.https,
    })
}

async fn protect(work: &Protect, home: &dyn SavedDevices) -> Protected {
    let Some(route) = route_of(&work.config) else {
        return Protected::NotYet;
    };
    let Some(password) = work.config.password.clone() else {
        return Protected::NotYet;
    };
    let src = crate::source_name();
    let (Ok(open), Ok(authed)) = (
        Http::new(work.request, None, src.clone()),
        Http::new(work.request, Some(password.clone()), src),
    ) else {
        return Protected::NotYet;
    };
    // Immediately before: still the device seen, and its password none or
    // already the home's.
    let has_password = match open.call_setup(&route, &Setup::GetDeviceInfo).await {
        Ok(answer) => match serde_json::from_value::<DeviceInfo>(answer.result) {
            Ok(info) if info.id == work.shelly_id => info.auth_en,
            _ => return Protected::NotYet,
        },
        Err(_) => return Protected::NotYet,
    };
    if has_password {
        return match authed.call_setup(&route, &Setup::GetStatus).await {
            // Ours, from a run before this one.
            Ok(_) => close_and_check(&authed, &route).await,
            Err(Failure::WrongPassword | Failure::NeedsPassword) => Protected::Taken,
            Err(_) => Protected::NotYet,
        };
    }
    // Nothing that cannot be taken back is sent for an entry the household
    // took out (or changed) meanwhile.
    if !home.still_there(&work.entry).await {
        return Protected::NotYet;
    }
    let ha1 = Zeroizing::new(digest::ha1(
        digest::USER,
        &work.shelly_id,
        password.expose(),
    ));
    let set = Setup::SetAuth {
        realm: &work.shelly_id,
        ha1: &ha1,
    };
    if open.call_setup(&route, &set).await.is_err() {
        return Protected::NotYet;
    }
    drop(ha1);
    // Proven: refused without it, answered with it.
    let refused = matches!(
        open.call_setup(&route, &Setup::GetStatus).await,
        Err(Failure::NeedsPassword)
    );
    if !refused || authed.call_setup(&route, &Setup::GetStatus).await.is_err() {
        return Protected::NotYet;
    }
    close_and_check(&authed, &route).await
}

/// With its password set: its access point and its RPC over Bluetooth off
/// and read back, then the factory check again.
async fn close_and_check(authed: &Http, route: &Route) -> Protected {
    for setup in [Setup::ApOff, Setup::BleRpcOff] {
        if authed.call_setup(route, &setup).await.is_err() {
            return Protected::NotYet;
        }
    }
    let read = |setup: Setup<'static>| async move {
        authed
            .call_setup(route, &setup)
            .await
            .ok()
            .map(|answer| answer.result)
    };
    let closed = read(Setup::WifiGetConfig)
        .await
        .is_some_and(|wifi| wifi.pointer("/ap/enable").and_then(Value::as_bool) == Some(false))
        && read(Setup::BleGetConfig)
            .await
            .is_some_and(|ble| ble.pointer("/rpc/enable").and_then(Value::as_bool) == Some(false));
    if !closed {
        return Protected::NotYet;
    }
    // Checked again, as it left the factory, now that nothing else can
    // reach it.
    let Some(config) = read(Setup::GetConfig).await else {
        return Protected::NotYet;
    };
    // Its cloud stayed off since it joined.
    if config.pointer("/cloud/enable").and_then(Value::as_bool) != Some(false) {
        return Protected::Changed;
    }
    let matter = config.get("matter").is_some();
    let mut found = Found {
        config,
        ..Found::default()
    };
    for (setup, slot) in [
        (Setup::WifiGetConfig, &mut found.wifi),
        (Setup::ScriptList, &mut found.scripts),
        (Setup::WebhookList, &mut found.webhooks),
        (Setup::ScheduleList, &mut found.schedules),
        (Setup::KvsList, &mut found.kvs),
        (Setup::SysGetStatus, &mut found.sys),
    ] {
        let Some(value) = read(setup).await else {
            return Protected::NotYet;
        };
        *slot = value;
    }
    if matter {
        let Some(status) = read(Setup::MatterGetStatus).await else {
            return Protected::NotYet;
        };
        found.matter = Some(status);
    }
    if near::changed_from_factory(&found).is_empty() {
        Protected::Done
    } else {
        Protected::Changed
    }
}
