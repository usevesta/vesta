//! The app claims from the system exactly the host it reads links from:
//! the pairing domain ([`PAIRING_DOMAIN`], `pairing.md`, "QR payload"), one
//! the project holds.
//!
//! That no file names a domain the project does not hold (any
//! `usevesta.<name>` but `usevesta.org`, documents included) is checked by
//! `.github/guards/domains-the-project-does-not-hold.sh`, which CI runs on
//! every change, a pull request of documents alone included.

use std::path::{Path, PathBuf};
use std::process::Command;

use vesta_link::PAIRING_DOMAIN;

/// The phone plugin's code that tells Android's links apart, and the
/// manifest that claims them.
const PAIRING_LINKS_KT: &str = "apps/tauri/plugins/phone/android/src/main/java/PairingLinks.kt";
const PHONE_MANIFEST: &str = "apps/tauri/plugins/phone/android/src/main/AndroidManifest.xml";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every file of the repository: tracked, or new and not ignored (so a file
/// not added yet counts too). `None` outside a git checkout (a `git
/// archive` copy); CI always has one.
fn files() -> Option<Vec<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root())
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let list = String::from_utf8(out.stdout).ok()?;
    let mut files: Vec<String> = list
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect();
    // During a merge, a file with conflicts is listed once per stage.
    files.sort();
    files.dedup();
    Some(files)
}

/// Each file's path and bytes, skipping what cannot be read (a tracked file
/// deleted in the working tree, a submodule's folder). `None` outside a git
/// checkout, which fails in CI.
fn contents() -> Option<Vec<(String, Vec<u8>)>> {
    let Some(files) = files() else {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI must run this in a git checkout"
        );
        eprintln!("not a git checkout: the repository is not searched");
        return None;
    };
    let root = root();
    Some(
        files
            .into_iter()
            .filter_map(|path| Some((std::fs::read(root.join(&path)).ok()?, path)))
            .map(|(bytes, path)| (path, bytes))
            .collect(),
    )
}

/// The values of attribute `name` in `text`: `name="…"` or `name='…'`,
/// spaces around `=` allowed.
fn attr_values<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    text.match_indices(name)
        .filter_map(|(at, _)| {
            let rest = text[at + name.len()..].trim_start();
            let rest = rest.strip_prefix('=')?.trim_start();
            let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let rest = &rest[1..];
            rest.find(quote).map(|end| &rest[..end])
        })
        .collect()
}

/// Each `<intent-filter>…</intent-filter>` in `text`.
fn intent_filters(text: &str) -> Vec<&str> {
    text.split("<intent-filter")
        .skip(1)
        .map(|rest| rest.split("</intent-filter>").next().unwrap_or(rest))
        .collect()
}

/// Every host the app claims from the system (Android's link filters,
/// Apple's associated domains) is the pairing domain, no web link filter
/// claims every host, no deep-link plugin claims hosts of its own, and the
/// phone plugin reads Android's links on the pairing domain alone.
#[test]
fn the_app_claims_only_the_pairing_domain() {
    let Some(contents) = contents() else { return };
    let mut claimed = Vec::new();
    let mut kotlin = None;
    for (path, bytes) in contents {
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let file = path.rsplit('/').next().unwrap_or(&path);
        if path.ends_with(".xml") {
            for host in attr_values(&text, "android:host") {
                claimed.push((path.clone(), host.to_owned()));
            }
            // A web link filter names its hosts: one without a host, or
            // with a scheme-specific part, would claim every web address.
            for filter in intent_filters(&text) {
                let web = attr_values(filter, "android:scheme").iter().any(|scheme| {
                    scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
                });
                if web {
                    assert!(
                        !attr_values(filter, "android:host").is_empty(),
                        "{path}: a web link filter without a host claims every host"
                    );
                    assert!(
                        !filter.contains("android:ssp"),
                        "{path}: a web link filter with a scheme-specific part"
                    );
                }
            }
        }
        let apple = [
            ".plist",
            ".entitlements",
            ".yml",
            ".yaml",
            ".json",
            ".pbxproj",
        ];
        if apple.iter().any(|ext| path.ends_with(ext)) {
            for (at, _) in text.match_indices("applinks:") {
                let host: String = text[at + "applinks:".len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '*'))
                    .collect();
                claimed.push((path.clone(), host));
            }
        }
        if (file.starts_with("tauri") && file.ends_with(".json")) || file == "Cargo.toml" {
            assert!(
                !text.contains("deep-link"),
                "{path}: a deep-link plugin claims hosts of its own; check them here first"
            );
        }
        if path == PAIRING_LINKS_KT {
            kotlin = Some(text);
        }
    }
    for (path, host) in &claimed {
        assert_eq!(
            host, PAIRING_DOMAIN,
            "{path} claims a host that is not the pairing domain"
        );
    }
    assert!(
        claimed
            .iter()
            .any(|(path, host)| path == PHONE_MANIFEST && host == PAIRING_DOMAIN),
        "the phone's link filter claims the pairing domain"
    );
    let kotlin = kotlin.unwrap_or_else(|| panic!("{PAIRING_LINKS_KT} is where it was"));
    assert_eq!(
        attr_values(&kotlin, "const val HOST"),
        [PAIRING_DOMAIN],
        "{PAIRING_LINKS_KT} reads links on the pairing domain alone"
    );
}

#[test]
fn the_claims_check_reads_what_it_must() {
    let manifest = r#"<intent-filter android:autoVerify="true">
        <data android:scheme = 'https' />
        <data android:host="pair.example.org" android:sspPrefix="x" />
    </intent-filter>"#;
    let filters = intent_filters(manifest);
    assert_eq!(filters.len(), 1);
    assert_eq!(attr_values(filters[0], "android:scheme"), ["https"]);
    assert_eq!(
        attr_values(filters[0], "android:host"),
        ["pair.example.org"]
    );
    assert!(filters[0].contains("android:ssp"));
    assert_eq!(
        attr_values(r#"const val HOST = "pair.example.org""#, "const val HOST"),
        ["pair.example.org"]
    );
}
