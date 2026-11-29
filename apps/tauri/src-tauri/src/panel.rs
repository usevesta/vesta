//! The panel window: where it loads from, where it may go, and which IPC
//! its page gets.
//!
//! - Navigation is locked to the origin the window starts on; links to
//!   anything else and new windows are refused.
//! - The page may call the kiosk commands and nothing else. When the page
//!   is served by the in-process Hub (`http://127.0.0.1:<port>`, a remote
//!   origin for Tauri), that grant is added at runtime for **exactly** that
//!   origin, port included, never for a pattern such as `127.0.0.1:*`.
//! - On Android the window can be opened again ([`reopen`]) after Android
//!   destroyed it, on the same origin and with the same grant. Each new
//!   window gets a new label (`main-1`, `main-2`, ...): the WebView layer
//!   keys a window's IPC by its label and drops the old window's handlers
//!   when Android gets round to destroying it, which can be after the new
//!   window exists.

use tauri::ipc::CapabilityBuilder;
#[cfg(desktop)]
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, Runtime, Url, WebviewUrl, WebviewWindowBuilder};

use crate::kiosk;

/// Label of the one panel window (of the first one, on Android).
pub const MAIN_WINDOW: &str = "main";
/// Labels of the panel windows opened again on Android ([`reopen`]).
#[cfg(all(feature = "hub", target_os = "android"))]
const REOPENED_WINDOW: &str = "main-";

/// Where the panel page comes from.
#[derive(Debug, Clone)]
pub enum Panel {
    /// The UI bundled with the app (the dev server in development). Tauri
    /// treats it as a local origin. Clients, until `vesta-link` lands.
    #[cfg_attr(feature = "hub", allow(dead_code))]
    Bundled,
    /// A page on the app's own dev server (development with the Hub
    /// in-process): a local origin too.
    #[cfg_attr(not(feature = "hub"), allow(dead_code))]
    DevServer(Url),
    /// A page served by a local endpoint the shell started (the
    /// in-process Hub): a remote origin, granted IPC by exact origin.
    #[cfg_attr(not(feature = "hub"), allow(dead_code))]
    Local(Url),
}

/// Grants the page its IPC and opens the panel window.
pub fn open<R: Runtime>(app: &AppHandle<R>, panel: Panel) -> anyhow::Result<()> {
    show(app, panel, true, MAIN_WINDOW)
}

/// Opens the panel window again after Android destroyed it while the app
/// kept running: same origin as [`open`], so the grant it added applies.
#[cfg(all(feature = "hub", target_os = "android"))]
pub fn reopen<R: Runtime>(app: &AppHandle<R>, panel: Panel) -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static REOPENED: AtomicU32 = AtomicU32::new(0);
    let label = format!(
        "{REOPENED_WINDOW}{}",
        REOPENED.fetch_add(1, Ordering::Relaxed) + 1
    );
    show(app, panel, false, &label)
}

/// Whether a panel window is open.
#[cfg(all(feature = "hub", target_os = "android"))]
pub fn is_open<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.webview_windows().keys().any(|label| is_panel(label))
}

#[cfg(all(feature = "hub", target_os = "android"))]
fn is_panel(label: &str) -> bool {
    label == MAIN_WINDOW || label.starts_with(REOPENED_WINDOW)
}

fn show<R: Runtime>(
    app: &AppHandle<R>,
    panel: Panel,
    grant: bool,
    label: &str,
) -> anyhow::Result<()> {
    let (url, remote) = match panel {
        Panel::Bundled => (WebviewUrl::App("index.html".into()), false),
        Panel::DevServer(url) => (WebviewUrl::External(url), false),
        Panel::Local(url) => (WebviewUrl::External(url), true),
    };
    let start = match &url {
        WebviewUrl::External(url) => url.clone(),
        // The bundled UI: `tauri://localhost` (`http://tauri.localhost` on
        // Windows and Android), or the dev server in development.
        _ => app_url(app)?,
    };
    let origin = start.origin();

    if grant {
        let mut capability = CapabilityBuilder::new("panel-kiosk")
            .window(MAIN_WINDOW)
            .local(!remote);
        #[cfg(all(feature = "hub", target_os = "android"))]
        {
            capability = capability.window(format!("{REOPENED_WINDOW}*"));
        }
        if remote {
            capability = capability.remote(origin.ascii_serialization());
        }
        for permission in kiosk::permissions() {
            capability = capability.permission(permission);
        }
        app.add_capability(capability)?;
    }

    let shown = origin_of(&start);
    let builder = WebviewWindowBuilder::new(app, label, url).on_navigation(move |target| {
        let allowed_here = same_origin(target, &start);
        if !allowed_here {
            tracing::warn!(target = %origin_of(target), "blocked navigation away from the panel");
        }
        allowed_here
    });
    #[cfg(desktop)]
    let builder = builder
        .title("VESTA")
        .inner_size(1280.0, 800.0)
        .min_inner_size(480.0, 600.0)
        .on_new_window(|_, _| NewWindowResponse::Deny);
    builder.build()?;
    tracing::info!(origin = %shown, label, "panel window open");
    Ok(())
}

/// Whether `target` is on the panel's origin: the same scheme, host and
/// port, as the URL standard's origins compare them. Not `Url::origin`
/// itself: for a scheme the standard does not know, such as the bundled
/// UI's `tauri://localhost` (iOS, macOS, Linux), that is an opaque origin,
/// which equals nothing, itself included, so the panel's own first page
/// would be refused. A URL without a host (`about:blank`, `data:`) is on
/// no one's origin.
fn same_origin(target: &Url, panel: &Url) -> bool {
    target.host().is_some()
        && target.scheme() == panel.scheme()
        && target.host() == panel.host()
        && target.port_or_known_default() == panel.port_or_known_default()
}

/// An origin for the log (`tauri://localhost` too, not "null").
fn origin_of(url: &Url) -> String {
    match (url.host_str(), url.port()) {
        (Some(host), Some(port)) => format!("{}://{host}:{port}", url.scheme()),
        (Some(host), None) => format!("{}://{host}", url.scheme()),
        (None, _) => format!("{}:", url.scheme()),
    }
}

/// The bundled UI's origin.
fn app_url<R: Runtime>(app: &AppHandle<R>) -> anyhow::Result<Url> {
    if tauri::is_dev()
        && let Some(dev_url) = &app.config().build.dev_url
    {
        return Ok(dev_url.clone());
    }
    let url = if cfg!(any(windows, target_os = "android")) {
        "http://tauri.localhost"
    } else {
        "tauri://localhost"
    };
    Ok(Url::parse(url)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    /// iOS (and macOS or Linux without the hub): the bundled UI's origin
    /// is opaque for the URL standard, and still the panel's own.
    #[test]
    fn the_bundled_ui_stays_on_its_own_origin() {
        let panel = url("tauri://localhost");
        assert!(!panel.origin().is_tuple());
        assert_ne!(panel.origin(), panel.origin());
        assert!(same_origin(&url("tauri://localhost/index.html"), &panel));
        assert!(same_origin(
            &url("tauri://localhost/settings?tab=1#top"),
            &panel
        ));
        assert!(!same_origin(&url("tauri://elsewhere/index.html"), &panel));
        assert!(!same_origin(&url("tauri://localhost:8080/"), &panel));
        assert!(!same_origin(&url("https://localhost/"), &panel));
        assert!(!same_origin(&url("about:blank"), &panel));
        assert_eq!(origin_of(&panel), "tauri://localhost");
        assert_eq!(origin_of(&url("about:blank")), "about:");
    }

    /// Everywhere else nothing changes: the same answer as comparing the
    /// URL standard's origins, port included.
    #[test]
    fn web_origins_compare_as_before() {
        let urls = [
            "http://127.0.0.1:8181/api/v1/session?code=x",
            "http://127.0.0.1:8181/",
            "http://127.0.0.1:8182/",
            "https://127.0.0.1:8181/",
            "http://localhost:8181/",
            "http://tauri.localhost/index.html",
            "http://tauri.localhost:80/",
            "https://tauri.localhost/",
            "http://[::1]:8181/",
            "about:blank",
        ]
        .map(url);
        for target in &urls {
            for panel in &urls {
                assert_eq!(
                    same_origin(target, panel),
                    target.origin() == panel.origin(),
                    "{target} on {panel}"
                );
            }
        }
        assert_eq!(
            origin_of(&url("http://127.0.0.1:8181/x")),
            "http://127.0.0.1:8181"
        );
    }
}
