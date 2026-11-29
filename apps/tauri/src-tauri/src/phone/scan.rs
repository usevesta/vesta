//! Reading the code on the wall panel with the phone's camera: which
//! scanner reads it, and the app's own scanner behind the phone commands
//! (`pairing.md`, "Reading the code").
//!
//! On Android two scanners can read the code, behind the same screen and
//! words (the person cannot tell which one reads):
//! - **the system's**: Google's ML Kit, through Play services, in Tauri's
//!   barcode-scanner plugin. The page starts it (`plugin:barcode-scanner|
//!   scan`) and hands the link it read to `phone_join` at once.
//! - **the app's own**: CameraX and ZXing in the phone plugin
//!   (`CodeScanner.kt`, `QrReader.kt`), nothing of Google's services. The
//!   page asks `phone_scan`; the link goes from Kotlin to Rust and straight
//!   into the join, never to the page and never to a log; the page gets the
//!   join's typed outcome.
//!
//! The system's reads only when it can read right now: Play services on
//! the phone and usable, and its code-reading part already downloaded.
//! Otherwise the app's own reads, at once ([`reader_for`]): nobody waits for
//! a download to add a phone, nobody is asked to install or update
//! anything. The camera permission always goes through the app's own
//! commands. iOS has only the system's reader (Apple's), through the
//! plugin, as before.
//!
//! Making the app's scanner the only one on Android is deleting code:
//! [`Reader::System`] and [`SystemReader`] here, `Scan::UseSystem` and the
//! page's branch for it, `SystemReader.kt` and its `compileOnly` line, and
//! the barcode-scanner plugin on Android (its crate becomes iOS-only), which
//! takes Google's closed-source library and the page's two scanner
//! permissions there with it.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::Phone;
use super::state::{CameraAccess, Scan};

/// Who reads the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reader {
    /// The system's scanner (Google's on Android), started by the page.
    System,
    /// The app's own (`CodeScanner.kt`).
    Own,
}

/// What the phone says about the system's scanner, asked without
/// downloading or installing anything (`SystemReader.kt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub enum SystemReader {
    /// No Play services on this phone.
    Absent,
    /// Play services is there but disabled, out of date, or did not answer.
    Unavailable,
    /// Its code-reading part is not on the phone: it would be downloaded.
    NotDownloaded,
    /// It can read a code right now.
    Ready,
}

/// What decides before the phone is even asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Switches {
    /// The debug-only switch: the app's own scanner, whatever the phone
    /// has (`debug.vesta.scanner` = `own`, README).
    pub forced_own: bool,
    /// The system's scanner did not start earlier in this run.
    pub system_failed: bool,
}

/// Who reads: the system's scanner only when it can read right now, the
/// app's own in every other case. `system` is asked only when the switches
/// leave the choice open (so a forced phone never touches Play services).
pub fn reader_for(switches: Switches, system: impl FnOnce() -> SystemReader) -> Reader {
    if switches.forced_own || switches.system_failed {
        return Reader::Own;
    }
    match system() {
        SystemReader::Ready => Reader::System,
        SystemReader::Absent | SystemReader::Unavailable | SystemReader::NotDownloaded => {
            Reader::Own
        }
    }
}

/// What the app's own scanner read. `Debug` never shows the text.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub enum Read {
    /// The code's text: the pairing link, a secret.
    Text(String),
    Cancelled,
    /// The camera may not be used.
    Refused,
    /// The camera did not start.
    Failed,
}

impl fmt::Debug for Read {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Text(_) => "Text(…)",
            Self::Cancelled => "Cancelled",
            Self::Refused => "Refused",
            Self::Failed => "Failed",
        })
    }
}

/// The phone's camera and the app's own scanner, on the native side (the
/// phone plugin on Android; a fake in tests). Every call may wait: call
/// them off the async threads.
pub trait CodeReader: Send + Sync + 'static {
    /// Whether the camera may be used; with `ask`, the phone's own
    /// question first (nothing after a "no" for good).
    fn camera(&self, ask: bool) -> CameraAccess;
    /// This app's page in the phone's settings. `false`: it did not open.
    fn open_settings(&self) -> bool;
    /// The debug-only switch (only read in debug builds).
    fn forced_own(&self) -> bool;
    /// What the phone says about the system's scanner.
    fn system_reader(&self) -> SystemReader;
    /// Reads one code: waits until one is read, scan `ticket` (or a later
    /// one) is cancelled, or the camera fails.
    fn read(&self, ticket: u64) -> Read;
    /// Ends scan `ticket` and those before it, even one not started yet.
    fn cancel(&self, ticket: u64);
}

/// The scans of one run of the app.
#[derive(Debug, Default)]
pub struct Scans {
    /// The last scan's number (they start at 1).
    ticket: AtomicU64,
    /// The system's scanner said no once: the app's own reads from now on.
    system_failed: AtomicBool,
}

impl Phone {
    /// `phone_scan`: reads the code with the app's own scanner and joins
    /// its home, unless the system's can read right now
    /// ([`Scan::UseSystem`]: the page starts that one). `system_failed`:
    /// the page just saw the system's scanner fail to start.
    pub async fn scan(&self, reader: Arc<dyn CodeReader>, system_failed: bool) -> Scan {
        let scans = &self.scans;
        if system_failed && !scans.system_failed.swap(true, Ordering::SeqCst) {
            tracing::info!("the system's scanner did not start: the app's own reads from now on");
        }
        let ticket = scans.ticket.fetch_add(1, Ordering::SeqCst) + 1;
        let switches = Switches {
            forced_own: false,
            system_failed: scans.system_failed.load(Ordering::SeqCst),
        };
        let asking = reader.clone();
        let chosen = tokio::task::spawn_blocking(move || {
            let switches = Switches {
                forced_own: cfg!(debug_assertions) && asking.forced_own(),
                ..switches
            };
            reader_for(switches, || asking.system_reader())
        })
        .await;
        match chosen {
            Ok(Reader::System) => return Scan::UseSystem,
            Ok(Reader::Own) => {}
            Err(_) => return Scan::Failed,
        }
        let read = tokio::task::spawn_blocking(move || reader.read(ticket))
            .await
            .unwrap_or(Read::Failed);
        match read {
            // Straight into the join; the page only hears how it went.
            Read::Text(link) => Scan::Read {
                outcome: self.join(link).await,
            },
            Read::Cancelled => Scan::Cancelled,
            Read::Refused => Scan::Refused,
            Read::Failed => Scan::Failed,
        }
    }

    /// `phone_scan_cancel`: ends the latest scan, even one still deciding
    /// who reads.
    pub async fn cancel_scan(&self, reader: Arc<dyn CodeReader>) {
        let ticket = self.scans.ticket.load(Ordering::SeqCst);
        drop(tokio::task::spawn_blocking(move || reader.cancel(ticket)).await);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every case of the rule, and which ones ask the phone at all.
    #[test]
    fn the_system_reads_only_when_it_can_right_now() {
        let open = Switches::default();
        for (system, reader) in [
            (SystemReader::Ready, Reader::System),
            // No Play services (a phone without Google, a Huawei).
            (SystemReader::Absent, Reader::Own),
            // Disabled, out of date, or not answering within a second.
            (SystemReader::Unavailable, Reader::Own),
            // Its part not downloaded yet: nobody waits for a download, and
            // with no internet it would never come.
            (SystemReader::NotDownloaded, Reader::Own),
        ] {
            assert_eq!(reader_for(open, || system), reader, "{system:?}");
        }
        // Once the system's scanner failed to start, or with the debug
        // switch, the app's own reads without even asking the phone.
        for switches in [
            Switches {
                system_failed: true,
                ..open
            },
            Switches {
                forced_own: true,
                ..open
            },
        ] {
            assert_eq!(
                reader_for(switches, || panic!("asked Play services")),
                Reader::Own,
                "{switches:?}"
            );
        }
    }

    #[test]
    fn what_was_read_never_shows() {
        let read = Read::Text("https://pair.vesta.invalid/p#c2VjcmV0".to_owned());
        assert_eq!(format!("{read:?}"), "Text(…)");
    }
}
