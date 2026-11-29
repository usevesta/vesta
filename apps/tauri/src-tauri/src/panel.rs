//! The panel window: where it loads from, where it may go, and which IPC
//! its page gets.
//!
//! - Navigation is locked to the origin the window starts on; links to
//!   anything else and new windows are refused.
//! - The page may call the app's own commands for this build and nothing
//!   else: the kiosk commands on a wall panel (`--features hub`), the phone
//!   commands (and on mobile the scanner's) on a phone
//!   ([`crate::phone::permissions`]). When the page is served by the local
//!   endpoint the shell started (the in-process Hub, or the phone's proxy:
//!   `http://127.0.0.1:<port>`, a remote origin for Tauri), that grant is
//!   added at runtime for **exactly** that origin, port included, never for
//!   a pattern such as `127.0.0.1:*`.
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

/// Label of the one panel window (of the first one, on Android).
pub const MAIN_WINDOW: &str = "main";
/// Labels of the panel windows opened again on Android ([`reopen`]).
#[cfg(all(feature = "hub", target_os = "android"))]
const REOPENED_WINDOW: &str = "main-";

/// Where the panel page comes from.
#[derive(Debug, Clone)]
pub enum Panel {
    /// The UI bundled with the app, on Tauri's own (local) origin. Not
    /// used by either side of the app today: the wall panel and the phone
    /// both load their page from a local endpoint.
    #[allow(dead_code)]
    Bundled,
    /// A page on the app's own dev server (development, which proxies
    /// `/api` to the local endpoint): a local origin for Tauri.
    DevServer(Url),
    /// A page served by a local endpoint the shell started (the
    /// in-process Hub, or the phone's proxy): a remote origin, granted IPC
    /// by exact origin.
    Local(Url),
}

/// The IPC a panel page gets, as plain data (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Grant {
    /// The window labels it applies to.
    pub windows: Vec<String>,
    /// `Some`: exactly this remote origin, never a pattern. `None`: the
    /// app's local origin (the dev server).
    pub remote: Option<String>,
    pub permissions: Vec<String>,
}

/// The app's own commands this build gives its page.
fn page_permissions() -> Vec<String> {
    #[cfg(feature = "hub")]
    {
        crate::kiosk::permissions().collect()
    }
    #[cfg(not(feature = "hub"))]
    {
        crate::phone::permissions()
    }
}

/// The grant for a page on `origin` (`scheme://host:port`).
pub(crate) fn grant_for(origin: &str, remote: bool) -> Grant {
    #[allow(unused_mut)]
    let mut windows = vec![MAIN_WINDOW.to_owned()];
    #[cfg(all(feature = "hub", target_os = "android"))]
    windows.push(format!("{REOPENED_WINDOW}*"));
    Grant {
        windows,
        remote: remote.then(|| origin.to_owned()),
        permissions: page_permissions(),
    }
}

/// The window may only go where it started (`allowed`, from
/// [`origin_of`]): same scheme, host and port. A URL without a host
/// (`data:`, `about:blank`) is on no one's origin.
pub(crate) fn may_navigate(allowed: &str, target: &Url) -> bool {
    target.host().is_some() && origin_of(target) == allowed
}

/// `scheme://host[:port]`, as the URL standard writes a web origin (the
/// default port left out). Not `Url::origin` itself: for a scheme the
/// standard does not know, such as the bundled UI's `tauri://localhost`
/// (iOS, macOS, Linux), that origin is opaque and written `null`, which
/// would refuse the panel's own first page.
pub(crate) fn origin_of(url: &Url) -> String {
    match (url.host_str(), url.port()) {
        (Some(host), Some(port)) => format!("{}://{host}:{port}", url.scheme()),
        (Some(host), None) => format!("{}://{host}", url.scheme()),
        (None, _) => format!("{}:", url.scheme()),
    }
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
    let origin = match &url {
        WebviewUrl::External(url) => origin_of(url),
        // The bundled UI: `tauri://localhost` (`http://tauri.localhost` on
        // Windows and Android), or the dev server in development.
        _ => origin_of(&app_url(app)?),
    };

    if grant {
        let Grant {
            windows,
            remote,
            permissions,
        } = grant_for(&origin, remote);
        let mut capability = CapabilityBuilder::new("panel-kiosk").local(remote.is_none());
        for window in windows {
            capability = capability.window(window);
        }
        if let Some(remote) = remote {
            capability = capability.remote(remote);
        }
        for permission in permissions {
            capability = capability.permission(permission);
        }
        app.add_capability(capability)?;
    }

    let allowed = origin.clone();
    let builder = WebviewWindowBuilder::new(app, label, url).on_navigation(
        move |target| {
            let allowed_here = may_navigate(&allowed, target);
            if !allowed_here {
                tracing::warn!(target = %origin_of(target), "blocked navigation away from the panel");
            }
            allowed_here
        },
    );
    // A wall panel's window, or a phone-sized one for the phone's app on a
    // computer (development).
    #[cfg(all(desktop, feature = "hub"))]
    let builder = builder
        .inner_size(1280.0, 800.0)
        .min_inner_size(480.0, 600.0);
    #[cfg(all(desktop, not(feature = "hub")))]
    let builder = builder
        .inner_size(430.0, 880.0)
        .min_inner_size(360.0, 560.0);
    // A development home (`VESTA_DEV_HOME`) keeps nothing in the WebView's
    // storage, which it would otherwise share with the installed app.
    #[cfg(feature = "hub")]
    let builder = builder.incognito(crate::hub::dev_home().is_some());
    #[cfg(desktop)]
    let builder = builder
        .title("VESTA")
        .on_new_window(|_, _| NewWindowResponse::Deny);
    builder.build()?;
    tracing::info!(%origin, label, "panel window open");
    Ok(())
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

    fn origin(url: &str) -> String {
        Url::parse(url).unwrap().origin().ascii_serialization()
    }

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
        let allowed = origin_of(&panel);
        assert_eq!(allowed, "tauri://localhost");
        assert!(may_navigate(&allowed, &url("tauri://localhost/index.html")));
        assert!(may_navigate(
            &allowed,
            &url("tauri://localhost/settings?tab=1#top")
        ));
        for refused in [
            "tauri://elsewhere/index.html",
            "tauri://localhost:8080/",
            "https://localhost/",
            "about:blank",
        ] {
            assert!(!may_navigate(&allowed, &url(refused)), "{refused}");
        }
        assert_eq!(origin_of(&url("about:blank")), "about:");
    }

    /// For every web origin: what the URL standard's origins say, and
    /// written as it writes them.
    #[test]
    fn web_origins_compare_as_the_standard_does() {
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
                    may_navigate(&origin_of(panel), target),
                    target.origin() == panel.origin(),
                    "{target} on {panel}"
                );
            }
            if target.origin().is_tuple() {
                assert_eq!(origin_of(target), target.origin().ascii_serialization());
            }
        }
    }

    /// IPC goes to exactly the origin the shell bound, port included, and
    /// only for this build's own commands.
    #[test]
    fn the_grant_names_one_exact_origin() {
        let local = origin("http://127.0.0.1:43123/api/v1/session?code=abc");
        let grant = grant_for(&local, true);
        assert_eq!(grant.remote.as_deref(), Some("http://127.0.0.1:43123"));
        assert!(grant.windows.contains(&MAIN_WINDOW.to_owned()));
        assert!(!grant.windows.iter().any(|window| window == "*"));
        assert!(!grant.permissions.is_empty());
        for permission in &grant.permissions {
            assert!(!permission.starts_with("core:"), "{permission}");
            assert!(!permission.contains('*'), "{permission}");
            #[cfg(feature = "hub")]
            assert!(permission.starts_with("allow-kiosk-"), "{permission}");
            #[cfg(not(feature = "hub"))]
            assert!(
                permission.starts_with("allow-phone-")
                    || permission.starts_with("barcode-scanner:allow-"),
                "{permission}"
            );
        }
        // The dev server is the app's own (local) origin: nothing remote.
        let dev = grant_for(&origin("http://localhost:1420/"), false);
        assert_eq!(dev.remote, None);
    }

    #[test]
    fn the_window_stays_on_its_origin() {
        let allowed = origin("http://127.0.0.1:43123/");
        for ok in [
            "http://127.0.0.1:43123/",
            "http://127.0.0.1:43123/api/v1/session?code=next",
            "http://127.0.0.1:43123/some/page#here",
        ] {
            assert!(may_navigate(&allowed, &Url::parse(ok).unwrap()), "{ok}");
        }
        for refused in [
            "http://127.0.0.1:43124/",
            "http://localhost:43123/",
            "https://127.0.0.1:43123/",
            "http://192.168.1.10:43123/",
            "https://pair.usevesta.com/p#abc",
            "https://example.com/",
            "data:text/html,hello",
            "file:///etc/hosts",
            "tauri://localhost/",
            "about:blank",
        ] {
            assert!(
                !may_navigate(&allowed, &Url::parse(refused).unwrap()),
                "{refused}"
            );
        }
    }
}
