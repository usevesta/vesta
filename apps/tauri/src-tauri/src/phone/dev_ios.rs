//! Development only, in a debug build on iOS (the simulator, which has no
//! camera to read the code with): started with `VESTA_DEV_LINKS=1`
//! (`SIMCTL_CHILD_VESTA_DEV_LINKS=1 xcrun simctl launch …`), the app takes
//! a pairing link from the file [`FILE`] in its own temporary folder,
//! reads it once, deletes it and joins that home, as the desktop's
//! development build does with a link pasted into its terminal (`dev.rs`).
//! Not part of the product: release builds do not have it, and without the
//! variable a debug build does not look either. The link goes from the
//! file to Rust, never to the page or a log.

use std::path::Path;
#[cfg(target_os = "ios")]
use std::time::Duration;

/// The variable that turns it on.
#[cfg(target_os = "ios")]
const ENABLE: &str = "VESTA_DEV_LINKS";
/// The file's name in the app's temporary folder (`$TMPDIR`).
pub const FILE: &str = "vesta-dev-link";
/// How often the file is looked for.
#[cfg(target_os = "ios")]
const POLL: Duration = Duration::from_millis(500);

/// The link in `file`, once: the file is deleted before the link is
/// handed on, and nothing is handed on if it cannot be (or the file is
/// empty). `Err` when the file is there but cannot be deleted: it must not
/// be used again and again.
pub fn take_link(file: &Path) -> std::io::Result<Option<String>> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    std::fs::remove_file(file)?;
    let link = text.trim();
    Ok((!link.is_empty()).then(|| link.to_owned()))
}

#[cfg(target_os = "ios")]
pub fn watch_for_links<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::{Manager, async_runtime};

    use super::PhoneShell;

    if std::env::var_os(ENABLE).is_none() {
        return;
    }
    let file = std::env::temp_dir().join(FILE);
    tracing::warn!(
        file = %file.display(),
        "development build: joins the home whose link is written to this file"
    );
    let app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("vesta-dev-links".to_owned())
        .spawn(move || {
            loop {
                match take_link(&file) {
                    Ok(Some(link)) => {
                        let Some(shell) = app.try_state::<PhoneShell>() else {
                            break;
                        };
                        let phone = shell.phone().clone();
                        async_runtime::spawn(async move {
                            phone.receive(link).await;
                        });
                    }
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(%error, "the development link file cannot be used");
                        break;
                    }
                }
                std::thread::sleep(POLL);
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "links cannot be taken from a file");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_is_taken_once_and_the_file_goes() {
        let dir = std::env::temp_dir().join(format!("vesta-dev-link-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE);
        assert_eq!(take_link(&file).unwrap(), None);

        std::fs::write(&file, "  https://pair.example.invalid/p#abc\n").unwrap();
        assert_eq!(
            take_link(&file).unwrap().as_deref(),
            Some("https://pair.example.invalid/p#abc")
        );
        assert!(!file.exists());
        assert_eq!(take_link(&file).unwrap(), None);

        // An empty file is removed and hands on nothing.
        std::fs::write(&file, "\n").unwrap();
        assert_eq!(take_link(&file).unwrap(), None);
        assert!(!file.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
