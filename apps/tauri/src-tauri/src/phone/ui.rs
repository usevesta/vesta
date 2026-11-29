//! The frontend Tauri embedded at build time (`web/dist`), served by the
//! phone's local proxy on its own origin: byte for byte the UI the wall
//! panel serves (`AGENTS.md` rule 2). The proxy checks paths and does the
//! single-page fallback itself; only exact file names are looked up here.

use std::collections::HashSet;

use tauri::{AssetResolver, Runtime};
use vesta_link::proxy::{UiFile, UiSource, mime_for};

pub struct EmbeddedUi<R: Runtime> {
    resolver: AssetResolver<R>,
    files: HashSet<String>,
}

impl<R: Runtime> EmbeddedUi<R> {
    pub fn new(resolver: AssetResolver<R>) -> Self {
        let files = resolver
            .iter()
            .map(|(key, _)| key.trim_start_matches('/').to_owned())
            .collect();
        Self { resolver, files }
    }
}

impl<R: Runtime> UiSource for EmbeddedUi<R> {
    fn get(&self, path: &str) -> Option<UiFile> {
        if !self.files.contains(path) {
            return None;
        }
        let asset = self.resolver.get(path.to_owned())?;
        Some(UiFile {
            bytes: asset.bytes.into(),
            // The proxy's own table, with the charset named for text.
            mime: mime_for(path).to_owned(),
        })
    }

    /// Tauri's IPC tries a custom-protocol `fetch` first (`ipc://localhost`,
    /// `http://ipc.localhost` on Windows and Android) and falls back to
    /// `postMessage`.
    fn extra_connect_src(&self) -> &[&'static str] {
        &["ipc:", "http://ipc.localhost"]
    }
}
