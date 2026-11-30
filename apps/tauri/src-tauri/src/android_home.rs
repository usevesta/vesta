//! The home on the Android wall tablet: the hub keeps running when Android
//! stops showing the panel.
//!
//! Tauri starts our Rust side with the app's first activity and ends the
//! process when its last window is destroyed. On a wall tablet the hub must
//! outlive the screen and the window:
//! - [`start`], once the hub and its window are up, starts the panel
//!   plugin's foreground service (`HomeService.kt`): the process keeps
//!   running, and keeps its network, with the screen off, in Doze and in
//!   the background, behind the quiet notice "Your home is running on this
//!   screen". [`stopped`] takes the notice away when the hub stops, so it
//!   never says the home runs when it does not.
//! - [`keep_process`] keeps the process when Android destroyed the window
//!   (the task swiped away from Recents) while the hub runs; when an
//!   activity comes back ([`PanelEvent::Shown`]) the window opens again,
//!   signed in with a fresh code. When VESTA opens as the tablet's Home
//!   screen while it is also open as an app (or the other way round), the
//!   plugin closes the older activity and the window moves to the new one
//!   ([`PanelEvent::Moved`]).
//! - When Android recreates the activity for a configuration change the
//!   app does not handle itself (navigation mode, font or display size),
//!   the window stays but its WebView reloads the spent one-time sign-in
//!   link; [`PanelEvent::Recreated`] signs it in again with a fresh one.
//! - If Android stops the service ([`PanelEvent::HomeStopped`]) the hub
//!   stops and the app closes.
//!
//! What this cannot do: start the hub without the panel. If the process
//! really dies (a crash, or Android or the tablet's maker killing it), or
//! the tablet restarts, the home comes back when the panel opens: by
//! itself only where VESTA is the tablet's Home screen ("Open VESTA when
//! this tablet starts", `HomeScreen.kt`), otherwise when someone opens it.
//! The service, restarted by Android without the hub, says so instead.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_vesta_panel::{Panel, PanelEvent};

use crate::hub::InProcessHub;
use crate::panel;

/// One window reopening at a time (activities resume in bursts).
static REOPENING: AtomicBool = AtomicBool::new(false);
/// How long a moving panel waits for its old window to be gone.
const MOVE_TIMEOUT: Duration = Duration::from_secs(5);

/// The hub and its window are up: keep the home running with the screen off.
pub fn start<R: Runtime>(app: &AppHandle<R>) {
    let Some(native) = app.try_state::<Panel<R>>() else {
        tracing::warn!("the panel plugin is not registered: the home stops with the screen");
        return;
    };
    if let Err(error) = native.start_home() {
        tracing::warn!(%error, "could not keep the home running with the screen off");
    }
    let handle = app.clone();
    if let Err(error) = native.watch(move |event| on_event(&handle, event)) {
        tracing::warn!(%error, "the panel will not come back by itself if Android closes it");
    }
}

/// The hub has stopped: the notice goes.
pub fn stopped<R: Runtime>(app: &AppHandle<R>) {
    if let Some(native) = app.try_state::<Panel<R>>()
        && let Err(error) = native.stop_home()
    {
        tracing::warn!(%error, "could not take the home's notice away");
    }
}

/// `RunEvent::ExitRequested` without an exit code: Android destroyed the
/// panel's last window. Keep the process (and the home) while the hub runs.
pub fn keep_process<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.try_state::<InProcessHub>()
        .is_some_and(|hub| hub.is_running())
}

/// Runs on Android's main thread, which opening a window needs free.
fn on_event<R: Runtime>(app: &AppHandle<R>, event: PanelEvent) {
    let work: Box<dyn FnOnce() + Send> = match event {
        PanelEvent::Shown if !panel::is_open(app) => {
            let app = app.clone();
            Box::new(move || reopen(&app))
        }
        PanelEvent::Shown => return,
        PanelEvent::Moved => {
            let app = app.clone();
            Box::new(move || {
                wait_for_window_gone(&app);
                reopen(&app);
            })
        }
        PanelEvent::Recreated => {
            let app = app.clone();
            Box::new(move || sign_in_again(&app))
        }
        PanelEvent::HomeStopped => {
            let app = app.clone();
            Box::new(move || home_stopped(&app))
        }
        // iOS's only: never sent on Android.
        PanelEvent::NetworkPath { .. } => return,
        // Another network: the home's link looks at its paths again.
        PanelEvent::Network { .. } => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Some(hub) = app.try_state::<InProcessHub>() {
                    hub.network_change().await;
                }
            });
            return;
        }
    };
    if let Err(error) = std::thread::Builder::new()
        .name("vesta-panel".to_owned())
        .spawn(work)
    {
        tracing::error!(%error, "could not handle {event:?}");
    }
}

/// The old activity is destroyed; its window goes once the event loop has
/// seen it.
fn wait_for_window_gone<R: Runtime>(app: &AppHandle<R>) {
    let deadline = Instant::now() + MOVE_TIMEOUT;
    while panel::is_open(app) {
        if Instant::now() >= deadline {
            tracing::warn!("the panel's old window is still there; not moving it");
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn reopen<R: Runtime>(app: &AppHandle<R>) {
    if REOPENING.swap(true, Ordering::AcqRel) {
        return;
    }
    let reopened = (|| {
        if panel::is_open(app) {
            return Ok(false);
        }
        let hub = app
            .try_state::<InProcessHub>()
            .context("no hub in this app")?;
        if !hub.is_running() {
            bail!("the hub is not running");
        }
        panel::reopen(app, hub.panel()?)?;
        anyhow::Ok(true)
    })();
    REOPENING.store(false, Ordering::Release);
    match reopened {
        Ok(true) => tracing::info!("panel window open again"),
        Ok(false) => {}
        Err(error) => tracing::error!("could not open the panel again: {error:#}"),
    }
}

/// Android rebuilt the panel's WebView on its first, spent sign-in link:
/// load a fresh one, straight into the WebView now on screen (the window
/// itself still points at the old one until the WebView layer catches up).
fn sign_in_again<R: Runtime>(app: &AppHandle<R>) {
    let signed_in = (|| {
        let hub = app
            .try_state::<InProcessHub>()
            .context("no hub in this app")?;
        let native = app
            .try_state::<Panel<R>>()
            .context("the panel plugin is not registered")?;
        let url = match hub.panel()? {
            panel::Panel::Local(url) | panel::Panel::DevServer(url) => url,
            panel::Panel::Bundled => return anyhow::Ok(false),
        };
        anyhow::Ok(native.load_panel(url.as_str())?)
    })();
    match signed_in {
        Ok(true) => tracing::info!("panel signed in again after Android recreated it"),
        Ok(false) => {}
        Err(error) => tracing::error!("could not sign the panel in again: {error:#}"),
    }
}

/// Android stopped the service while the hub ran: stop the hub (the notice
/// is gone) and close the app, so opening it starts the home again.
fn home_stopped<R: Runtime>(app: &AppHandle<R>) {
    tracing::warn!("Android stopped the home's service: stopping the home");
    if let Some(hub) = app.try_state::<InProcessHub>() {
        hub.stop();
    }
    app.exit(0);
}
