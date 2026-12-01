//! The app's identifier is `org.usevesta.app`, under the domain the project
//! holds (`usevesta.org`), and the plugins' packages are `org.usevesta.*`.
//! The identifier it had before named a domain the project does not hold:
//! nothing in the repository names it, or a package under it, outside the
//! one sentence of the README that records the change.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The identifier, on every platform.
const IDENTIFIER: &str = "org.usevesta.app";
/// The old prefix, in pieces so that this file does not hold it.
const OLD: &str = concat!("com", ".", "usevesta");
/// The one file that may name it, once.
const RECORD: &str = "README.md";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// Every file of the repository with its bytes: tracked, or new and not
/// ignored. `None` outside a git checkout (a `git archive` copy), which
/// fails in CI.
fn contents() -> Option<Vec<(String, Vec<u8>)>> {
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
        .ok()
        .filter(|out| out.status.success());
    let Some(out) = out else {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI must run this in a git checkout"
        );
        eprintln!("not a git checkout: the repository is not searched");
        return None;
    };
    let root = root();
    let mut paths: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect();
    // During a merge, a file with conflicts is listed once per stage.
    paths.sort();
    paths.dedup();
    Some(
        paths
            .into_iter()
            .filter_map(|path| Some((std::fs::read(root.join(&path)).ok()?, path)))
            .map(|(bytes, path)| (path, bytes))
            .collect(),
    )
}

/// The line of each place `bytes` names the old prefix, ignoring case and
/// however the dot is written: `x.y`, `x\.y`, `x_y` (JNI symbols) or `x/y`
/// (JNI class names). `x/y` right after a dot, as in `github.com/usevesta`, is a web address's
/// path (the GitHub organisation), not the identifier.
fn old_names(bytes: &[u8]) -> Vec<usize> {
    let text = String::from_utf8_lossy(bytes)
        .to_ascii_lowercase()
        .replace("\\\\.", ".")
        .replace("\\.", ".");
    let (head, tail) = OLD.split_once('.').unwrap_or((OLD, ""));
    let mut lines = Vec::new();
    for (number, line) in text.lines().enumerate() {
        for separator in ['.', '_', '/'] {
            let name = format!("{head}{separator}{tail}");
            for (at, _) in line.match_indices(&name) {
                let after_a_dot = line[..at].ends_with('.');
                if separator == '/' && after_a_dot {
                    continue;
                }
                lines.push(number + 1);
            }
        }
    }
    lines
}

#[test]
fn no_file_names_the_old_identifier() {
    let Some(contents) = contents() else { return };
    let found: Vec<(String, usize)> = contents
        .iter()
        .flat_map(|(path, bytes)| {
            old_names(bytes)
                .into_iter()
                .map(move |line| (path.clone(), line))
        })
        .collect();
    let elsewhere: Vec<String> = found
        .iter()
        .filter(|(path, _)| path != RECORD)
        .map(|(path, line)| format!("{path}:{line}"))
        .collect();
    assert!(
        elsewhere.is_empty(),
        "the app's identifier is {IDENTIFIER} (packages org.usevesta.*); found the old one at {elsewhere:?}"
    );
    assert!(
        found.len() <= 1,
        "{RECORD} names the old identifier once, in the sentence that records the change: {found:?}"
    );
}

#[test]
fn the_guard_finds_what_it_must() {
    let (head, tail) = OLD.split_once('.').unwrap_or((OLD, ""));
    let text = format!(
        "a {head}.{tail}.app\nb Java_{head}_{tail}_panel\nc \"{head}/{tail}/phone/KeySeal\"\n\
         d {head}\\.{tail}\\.app\ne https://github.{head}/{tail}/vesta\nf {IDENTIFIER}\n"
    );
    assert_eq!(old_names(text.as_bytes()), [1, 2, 3, 4]);
}

/// Each platform's own record of the identifier says `org.usevesta.app`.
#[test]
fn every_platform_has_the_identifier() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |path: &str| std::fs::read_to_string(dir.join(path)).unwrap_or_default();
    assert!(read("tauri.conf.json").contains(&format!("\"identifier\": \"{IDENTIFIER}\"")));
    let gradle = read("gen/android/app/build.gradle.kts");
    assert!(gradle.contains(&format!("applicationId = \"{IDENTIFIER}\"")));
    assert!(gradle.contains(&format!("namespace = \"{IDENTIFIER}\"")));
    assert!(
        read("gen/apple/project.yml").contains(&format!("PRODUCT_BUNDLE_IDENTIFIER: {IDENTIFIER}"))
    );
    assert!(
        read("gen/apple/vesta-app.xcodeproj/project.pbxproj")
            .contains(&format!("PRODUCT_BUNDLE_IDENTIFIER = {IDENTIFIER};"))
    );
}
