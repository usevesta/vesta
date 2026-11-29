//! The phone on Android: the link from the phone's camera app, the screen
//! that times out as usual, and the window after Android rebuilt it.
//!
//! - When the phone's camera app (or any app) opens
//!   `https://pair.usevesta.com/p#…`, Android starts VESTA with it (or hands
//!   it to the running app). The phone plugin keeps it until Rust takes it,
//!   and Rust joins the home: the link never reaches the page. The page
//!   shows how it went from the phone's state, like a join from the scanner.
//! - The panel plugin keeps the screen on for a wall panel from the moment
//!   a window exists; on a phone it is told not to.
//! - When Android recreates the activity for a configuration change the app
//!   does not handle itself (navigation mode, font or display size), the
//!   WebView reloads its first, spent sign-in link: a fresh one is loaded
//!   into it, as on the tablet.

use tauri::{AppHandle, Manager, Runtime, async_runtime};
use tauri_plugin_vesta_panel::{Panel as NativePanel, PanelEvent};
use tauri_plugin_vesta_phone::Phone as NativePhone;

use super::PhoneShell;
use crate::panel::Panel;

pub fn start<R: Runtime>(app: &AppHandle<R>) {
    if let Some(native) = app.try_state::<NativePanel<R>>() {
        if let Err(error) = native.use_on_phone() {
            tracing::warn!(%error, "the screen may stay on while the app is open");
        }
        let handle = app.clone();
        let watched = native.watch(move |event| {
            if event == PanelEvent::Recreated {
                sign_in_rebuilt(&handle);
            }
        });
        if let Err(error) = watched {
            tracing::warn!(%error, "a rebuilt window will not sign in again by itself");
        }
    }
    let Some(native) = app.try_state::<NativePhone<R>>() else {
        tracing::warn!("the phone plugin is not registered: links from the camera app do nothing");
        return;
    };
    let handle = app.clone();
    if let Err(error) = native.watch_links(move || take_link(&handle)) {
        tracing::warn!(%error, "links opened while the app runs will be missed");
    }
    // The link the app was started with, if any.
    take_link(app);
}

/// What the phone calls itself, for the home it joins.
pub fn device_name<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
    let native = app.try_state::<NativePhone<R>>()?;
    match native.device_name() {
        Ok(name) => name,
        Err(error) => {
            tracing::warn!(%error, "no device name");
            None
        }
    }
}

/// Takes the waiting link from the plugin and joins its home. Called on
/// Android's main thread: everything happens elsewhere.
fn take_link<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    async_runtime::spawn(async move {
        let native = app.clone();
        let taken = async_runtime::spawn_blocking(move || {
            native
                .try_state::<NativePhone<R>>()
                .map(|phone| phone.take_link())
        })
        .await;
        let link = match taken {
            Ok(Some(Ok(Some(link)))) => link,
            Ok(Some(Err(error))) => {
                tracing::warn!(%error, "could not take the link Android opened the app with");
                return;
            }
            _ => return,
        };
        let Some(shell) = app.try_state::<PhoneShell>() else {
            return;
        };
        let phone = shell.phone().clone();
        phone.join(link).await;
    });
}

fn sign_in_rebuilt<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    drop(async_runtime::spawn_blocking(move || {
        let Some(shell) = app.try_state::<PhoneShell>() else {
            return;
        };
        let url = match shell.panel() {
            Ok(Panel::Local(url) | Panel::DevServer(url)) => url,
            Ok(Panel::Bundled) => return,
            Err(error) => {
                tracing::warn!("no sign-in for the rebuilt window: {error:#}");
                return;
            }
        };
        let loaded = app
            .try_state::<NativePanel<R>>()
            .map(|native| native.load_panel(url.as_str()));
        match loaded {
            Some(Ok(true)) => tracing::info!("signed the rebuilt window in again"),
            Some(Ok(false)) => tracing::warn!("the rebuilt window has no page to sign in"),
            Some(Err(error)) => tracing::warn!(%error, "could not sign the rebuilt window in"),
            None => {}
        }
    }));
}
