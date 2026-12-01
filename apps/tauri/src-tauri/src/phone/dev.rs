//! Development only, in a debug build on a computer: a computer has no
//! camera to read the code with (the design gives such devices invite links
//! later, `pairing.md`), so the link can be pasted into the terminal the app
//! was started from. Not part of the product: release builds and phones do
//! not have it. The link goes from the terminal to Rust, never to the page.

use std::io::BufRead;

use tauri::{AppHandle, Manager, Runtime, async_runtime};

use super::PhoneShell;

pub fn read_links<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    eprintln!(
        "Development build: to add this computer to a home, open \"Add a phone\" on its wall \
         panel, read the code with any reader and paste the link here (then press Enter)."
    );
    let spawned = std::thread::Builder::new()
        .name("vesta-dev-links".to_owned())
        .spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                let link = line.trim().to_owned();
                if link.is_empty() {
                    continue;
                }
                let Some(shell) = app.try_state::<PhoneShell>() else {
                    break;
                };
                let phone = shell.phone().clone();
                async_runtime::spawn(async move {
                    phone.receive(link).await;
                });
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "links cannot be pasted into the terminal");
    }
}
