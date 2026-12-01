//! The pairing domain is one the project holds ([`PAIRING_DOMAIN`],
//! `pairing.md`, "QR payload"), and the app claims from the system exactly
//! the host it reads links from.
//!
//! The project's domain is `usevesta.org`. Any other `usevesta.<name>` is a
//! domain the project does not hold (the one the code used before belongs
//! to someone else, and the one first named in its place was never
//! registered): nothing in the repository names one, outside the one
//! sentence in `pairing.md` that records why the pairing domain changed.

use std::path::{Path, PathBuf};
use std::process::Command;

use vesta_link::PAIRING_DOMAIN;

/// The project's own domain name after `usevesta.`.
const OURS: &str = "org";
/// The one file that may name another, on one line: the sentence that says
/// why the pairing domain changed.
const RECORD: &str = "docs/architecture/pairing.md";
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

/// `bytes` in lower case, with the ways code and URLs spell a dot (`\.`,
/// `\\.`, `[.]`, `%2e`) written as one. Newlines stay where they were.
fn normalized(bytes: &[u8]) -> Vec<u8> {
    let lower = bytes.to_ascii_lowercase();
    let mut out = Vec::with_capacity(lower.len());
    let mut at = 0;
    while at < lower.len() {
        let rest = &lower[at..];
        let dot = [&b"\\\\."[..], b"\\.", b"[.]", b"%2e"]
            .into_iter()
            .find(|form| rest.starts_with(form));
        match dot {
            Some(form) => {
                out.push(b'.');
                at += form.len();
            }
            None => {
                out.push(lower[at]);
                at += 1;
            }
        }
    }
    out
}

/// Each `usevesta.<name>` in `bytes` that is not the project's domain, with
/// its line. Reverse-DNS identifiers (`com.usevesta.…`, `org.usevesta.…`)
/// name no domain and are skipped, as is `usevesta.` followed by no name
/// (a format string).
fn other_domains(bytes: &[u8]) -> Vec<(usize, String)> {
    const NAME: &[u8] = b"usevesta.";
    let text = normalized(bytes);
    let mut found = Vec::new();
    let mut line = 1;
    let mut counted = 0;
    for at in 0..text.len() {
        if !text[at..].starts_with(NAME) {
            continue;
        }
        line += text[counted..at].iter().filter(|&&b| b == b'\n').count();
        counted = at;
        let before = &text[at.saturating_sub(4)..at];
        if before == b"com." || before == b"org." {
            continue;
        }
        let word: String = text[at + NAME.len()..]
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || **b == b'-')
            .map(|&b| char::from(b))
            .collect();
        if !word.is_empty() && word != OURS {
            found.push((line, format!("usevesta.{word}")));
        }
    }
    found
}

#[test]
fn no_file_names_a_domain_the_project_does_not_hold() {
    let Some(contents) = contents() else { return };
    let mut found = Vec::new();
    for (path, bytes) in contents {
        for (line, name) in other_domains(&bytes) {
            found.push((path.clone(), line, name));
        }
    }
    let elsewhere: Vec<String> = found
        .iter()
        .filter(|(path, _, _)| path != RECORD)
        .map(|(path, line, name)| format!("{path}:{line} ({name})"))
        .collect();
    assert!(
        elsewhere.is_empty(),
        "not the project's domain (usevesta.{OURS}): the pairing domain is {PAIRING_DOMAIN}. Found at {elsewhere:?}"
    );
    // The record names each at most once, in one sentence (one line).
    let mut names: Vec<&String> = found.iter().map(|(_, _, name)| name).collect();
    let all = names.len();
    names.sort();
    names.dedup();
    assert_eq!(
        names.len(),
        all,
        "{RECORD} names one more than once: {found:?}"
    );
    let mut lines: Vec<usize> = found.iter().map(|(_, line, _)| *line).collect();
    lines.dedup();
    assert!(
        lines.len() <= 1,
        "{RECORD} names them only in the one sentence that says why the pairing domain changed: lines {lines:?}"
    );
}

#[test]
fn the_guard_finds_what_it_must() {
    let found = |text: &str| -> Vec<String> {
        other_domains(text.as_bytes())
            .into_iter()
            .map(|(line, name)| format!("{line}:{name}"))
            .collect()
    };
    // Built from pieces, so that this file names none of them.
    let name = "usevesta";
    assert_eq!(
        found(&format!("x\nhttps://pair.{name}.{}/p#", "com")),
        [format!("2:{name}.{}", "com")]
    );
    assert_eq!(
        found(&format!(r"^https://pair\.{name}\.{}/p#", "dev")),
        [format!("1:{name}.{}", "dev")]
    );
    assert_eq!(
        found(&format!("{name}[.]{} and {name}%2E{}", "APP", "com")),
        [format!("1:{name}.{}", "app"), format!("1:{name}.{}", "com")]
    );
    assert!(
        found(&format!(
            "pair.{name}.{OURS} com.{name}.app org.{name}.panel pair.{name}.{{}}"
        ))
        .is_empty()
    );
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
