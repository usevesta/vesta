//! The bundled UI, served by the proxy itself on the phone's own origin.
//!
//! The frontend is the same on every device and never comes from a home:
//! the app supplies it through [`UiSource`] (a built `web/dist` read into
//! memory for development, [`UiFiles::load_dir`]; the app's embedded
//! assets later). Responses carry the same headers the hub sends for the
//! UI: a strict `Content-Security-Policy`, `X-Content-Type-Options:
//! nosniff` and `Referrer-Policy: no-referrer`.
//!
//! The same rules as the hub's `assets.rs` (copied, since phones build
//! without the hub; to be shared later): `GET`/`HEAD` only, unknown paths
//! without an extension get `index.html`, unknown files are `404`, and
//! paths are percent-decoded and checked before the source sees them.

use std::collections::BTreeMap;
use std::path::Path;

use bytes::Bytes;
use percent_encoding::percent_decode_str;

/// One file of the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiFile {
    pub bytes: Bytes,
    /// `Content-Type`, e.g. `text/javascript; charset=utf-8`.
    pub mime: String,
}

/// Where the UI files come from.
pub trait UiSource: Send + Sync + 'static {
    /// The file at `path`, e.g. `index.html` or `assets/index-1a2b.js`.
    /// `path` is relative and already checked: `/`-separated, no `.`,
    /// `..` or empty segments, no backslashes or control characters.
    fn get(&self, path: &str) -> Option<UiFile>;

    /// `connect-src` sources the UI needs besides its own origin, e.g. the
    /// app shell's native bridge. Keep it to what the shell really uses.
    fn extra_connect_src(&self) -> &[&'static str] {
        &[]
    }
}

/// UI files held in memory, e.g. a built `web/dist` read at start-up.
#[derive(Debug, Clone, Default)]
pub struct UiFiles {
    files: BTreeMap<String, UiFile>,
}

pub(crate) const INDEX: &str = "index.html";

impl UiFiles {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds (or replaces) `path`, typed by its extension.
    pub fn insert(&mut self, path: impl Into<String>, bytes: impl Into<Bytes>) -> &mut Self {
        let path = path.into();
        let mime = mime_for(&path).to_owned();
        self.files.insert(
            path,
            UiFile {
                bytes: bytes.into(),
                mime,
            },
        );
        self
    }

    /// Reads every regular file under `dir` (a built `web/dist`), skipping
    /// hidden files and not following links out of it. Fails if there is
    /// no `index.html`.
    pub fn load_dir(dir: &Path) -> std::io::Result<Self> {
        fn walk(dir: &Path, prefix: &str, files: &mut UiFiles) -> std::io::Result<()> {
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                let path = format!("{prefix}{name}");
                // `file_type` does not follow symbolic links: they are skipped.
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    walk(&entry.path(), &format!("{path}/"), files)?;
                } else if kind.is_file() {
                    files.insert(path, std::fs::read(entry.path())?);
                }
            }
            Ok(())
        }
        let mut files = Self::new();
        walk(dir, "", &mut files)?;
        if !files.files.contains_key(INDEX) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{} has no {INDEX}", dir.display()),
            ));
        }
        Ok(files)
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

impl UiSource for UiFiles {
    fn get(&self, path: &str) -> Option<UiFile> {
        self.files.get(path).cloned()
    }
}

/// `Content-Type` for the file types a Vite build produces.
pub fn mime_for(path: &str) -> &'static str {
    let extension = path.rsplit_once('.').map_or("", |(_, ext)| ext);
    match extension.to_ascii_lowercase().as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

/// The policy for every UI response: the hub's. Scripts only from this
/// origin; inline styles are allowed because UI libraries insert `<style>`
/// elements at runtime (toasts, scroll locking).
pub(crate) fn content_security_policy(extra_connect_src: &[&str]) -> String {
    let mut connect = String::from("'self'");
    for source in extra_connect_src {
        // Static strings from the embedder; keep the header well-formed.
        if !source.is_empty() && !source.contains([';', ',', '\r', '\n']) {
            connect.push(' ');
            connect.push_str(source);
        }
    }
    format!(
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
         img-src 'self'; font-src 'self'; connect-src {connect}; object-src 'none'; \
         base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    )
}

/// The request path as a checked relative path (`index.html` for `/`).
pub(crate) fn checked_path(raw: &str) -> Option<String> {
    let decoded = percent_decode_str(raw).decode_utf8().ok()?;
    let relative = decoded.strip_prefix('/')?;
    if relative.is_empty() {
        return Some(INDEX.to_owned());
    }
    let relative = relative.strip_suffix('/').unwrap_or(relative);
    let valid = relative.split('/').all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && !segment.contains('\\')
            && !segment.chars().any(char::is_control)
    });
    valid.then(|| relative.to_owned())
}

/// `assets/app.js` names a file; `rooms/kitchen` is a client-side route.
pub(crate) fn names_a_file(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| name.contains('.'))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn checks_paths() {
        assert_eq!(checked_path("/").as_deref(), Some("index.html"));
        assert_eq!(
            checked_path("/assets/index-1a2b.js").as_deref(),
            Some("assets/index-1a2b.js")
        );
        assert_eq!(checked_path("/Sal%C3%B3n").as_deref(), Some("Salón"));
        for bad in [
            "",
            "assets/x.js",
            "/../secret",
            "/assets/%2e%2e/secret",
            "/assets/..%2fsecret",
            "/./index.html",
            "//index.html",
            "/assets\\..\\secret",
            "/a%00b",
            "/%ff",
        ] {
            assert_eq!(checked_path(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_policy_is_the_hubs() {
        let csp = content_security_policy(&["ipc:", "bad; script-src *"]);
        assert!(csp.starts_with("default-src 'self'; script-src 'self';"));
        assert!(csp.contains("connect-src 'self' ipc:;"));
        assert!(csp.contains("frame-ancestors 'none'"));
        assert!(!csp.contains("script-src *"));
    }

    #[test]
    fn loads_a_built_ui_and_needs_an_index() {
        let mut suffix = [0u8; 8];
        crate::os_random(&mut suffix).unwrap();
        let name: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("vesta-ui-{name}"));
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        assert!(UiFiles::load_dir(&dir).is_err(), "no index.html");
        std::fs::write(dir.join("index.html"), b"<!doctype html>").unwrap();
        std::fs::write(dir.join("assets/app.js"), b"1").unwrap();
        std::fs::write(dir.join(".hidden"), b"no").unwrap();
        let files = UiFiles::load_dir(&dir).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(
            files.get("assets/app.js").unwrap().mime,
            "text/javascript; charset=utf-8"
        );
        assert!(files.get(".hidden").is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
