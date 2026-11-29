//! Public repository: nothing in the app's iOS project names a developer
//! team, a provisioning profile, someone's signing certificate or a path in
//! someone's home folder.
//!
//! A device build needs a team (`APPLE_DEVELOPMENT_TEAM`), and Tauri writes
//! it into the generated Xcode project (`project.pbxproj`) and its export
//! options (`ExportOptions.plist`) while building (README, "iOS and
//! iPadOS"): this fails if such a change, or a team in the Tauri config, is
//! ever committed. What git ignores in the generated project (build output)
//! is not looked at.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The folders `dir/.gitignore` ignores by name (`build/`).
fn ignored_folders(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join(".gitignore"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().strip_suffix('/'))
        .map(|name| name.trim_start_matches('/').to_owned())
        .collect()
}

/// Every file under `dir` that git would see (none when `dir` does not
/// exist yet): not in the folders `skip` names, nor in a folder whose own
/// `.gitignore` ignores everything (Tauri's `.tauri`).
fn files_under(
    dir: &Path,
    skip: &[String],
    found: &mut Vec<PathBuf>,
) -> Result<(), Box<dyn Error>> {
    if !dir.is_dir() {
        return Ok(());
    }
    if fs::read_to_string(dir.join(".gitignore")).is_ok_and(|ignore| ignore.trim() == "*") {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if !skip.iter().any(|skipped| skipped == name) {
                files_under(&path, skip, found)?;
            }
        } else {
            found.push(path);
        }
    }
    Ok(())
}

/// Settings whose value names a team or a profile.
const TEAM_OR_PROFILE: [&str; 5] = [
    "DEVELOPMENT_TEAM",
    "developmentTeam",
    "teamID",
    "PROVISIONING_PROFILE",
    "provisioningProfiles",
];

/// Settings whose value is a certificate: a generic one (`iPhone
/// Developer`) is fine, a person's (`Apple Development: Name (ID)`) is not.
const CERTIFICATE: [&str; 2] = ["CODE_SIGN_IDENTITY", "signingCertificate"];

/// The value of a setting on `line`: `KEY = X;` (Xcode), `KEY: X`
/// (XcodeGen), `"key": "X",` (Tauri).
fn value_of(line: &str) -> &str {
    line.split_once(['=', ':'])
        .map(|(_, value)| value)
        .unwrap_or_default()
        .trim()
        .trim_end_matches([';', ','])
        .trim_matches('"')
        .trim()
}

/// The value in a property list, on the line after `<key>KEY</key>`: the
/// text of `<string>X</string>`, or the element itself (`<dict>`, `<true/>`).
fn plist_value_of(line: &str) -> &str {
    let line = line.trim();
    if line == "<string/>" {
        return "";
    }
    line.strip_prefix("<string>")
        .map_or(line, |value| value.trim_end_matches("</string>").trim())
}

/// The signing settings in `text` that name someone. An empty value and
/// the template's own placeholder are fine.
fn signing_settings_in(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let certificate = CERTIFICATE.iter().any(|key| line.contains(key));
        if !certificate && !TEAM_OR_PROFILE.iter().any(|key| line.contains(key)) {
            continue;
        }
        let value = if line.trim_start().starts_with("<key>") {
            lines.get(i + 1).map_or("", |next| plist_value_of(next))
        } else {
            value_of(line)
        };
        let names_someone = if certificate {
            value.contains([':', '('])
        } else {
            !(value.is_empty() || value.starts_with("{{"))
        };
        if names_someone {
            found.push(line.trim().to_owned());
        }
    }
    found
}

/// The lines of `text` with a path in someone's home folder.
fn home_folders_in(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.contains("/Users/") || line.contains("/home/"))
        .map(|line| line.trim().to_owned())
        .collect()
}

#[test]
fn recognises_a_team_a_profile_or_a_certificate() {
    assert_eq!(
        signing_settings_in("\t\t\t\tDEVELOPMENT_TEAM = ABCDE12345;\n"),
        ["DEVELOPMENT_TEAM = ABCDE12345;"]
    );
    assert_eq!(
        signing_settings_in("      DEVELOPMENT_TEAM: ABCDE12345\n").len(),
        1
    );
    assert_eq!(
        signing_settings_in(r#"  "developmentTeam": "ABCDE12345","#).len(),
        1
    );
    assert_eq!(
        signing_settings_in("\t<key>teamID</key>\n\t<string>ABCDE12345</string>\n").len(),
        1
    );
    assert_eq!(
        signing_settings_in("\t\t\t\t\"DEVELOPMENT_TEAM[sdk=iphoneos*]\" = ABCDE12345;\n").len(),
        1
    );
    assert_eq!(
        signing_settings_in("\t\t\t\tPROVISIONING_PROFILE_SPECIFIER = \"A profile\";\n").len(),
        1
    );
    assert_eq!(
        signing_settings_in("\t<key>provisioningProfiles</key>\n\t<dict>\n").len(),
        1
    );
    assert_eq!(
        signing_settings_in(
            "\t\t\t\tCODE_SIGN_IDENTITY = \"Apple Development: Jane Doe (ABCDE12345)\";\n"
        )
        .len(),
        1
    );
}

#[test]
fn lets_placeholders_and_generic_values_through() {
    assert!(signing_settings_in("      DEVELOPMENT_TEAM: {{apple.development-team}}\n").is_empty());
    assert!(signing_settings_in("\t\t\t\tDEVELOPMENT_TEAM = \"\";\n").is_empty());
    assert!(signing_settings_in("{{#if apple.development-team}}\n").is_empty());
    assert!(signing_settings_in("\t\t\t\tCODE_SIGN_IDENTITY = \"iPhone Developer\";\n").is_empty());
    assert!(signing_settings_in("\t<key>teamID</key>\n\t<string></string>\n").is_empty());
    assert!(signing_settings_in("\t<key>method</key>\n\t<string>debugging</string>\n").is_empty());
}

#[test]
fn recognises_a_home_folder() {
    assert_eq!(
        home_folders_in("\t\t\tpath = /Users/jane/vesta/src;\n").len(),
        1
    );
    assert_eq!(home_folders_in("cd /home/jane/vesta\n").len(), 1);
    assert!(home_folders_in("\t\t\tpath = ../../src;\n").is_empty());
}

#[test]
fn nothing_identifying_in_the_ios_project() -> Result<(), Box<dyn Error>> {
    let dir = manifest_dir();
    let mut files = vec![
        dir.join("tauri.conf.json"),
        dir.join("ios-project.yml"),
        dir.join("Info.ios.plist"),
    ];
    let generated = dir.join("gen").join("apple");
    files_under(&generated, &ignored_folders(&generated), &mut files)?;
    for file in files {
        // Images and other binary files cannot hold either.
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        let settings = signing_settings_in(&text);
        assert!(
            settings.is_empty(),
            "{} names a team, a profile or a certificate: {settings:?}",
            file.display()
        );
        let paths = home_folders_in(&text);
        assert!(
            paths.is_empty(),
            "{} has a path in someone's home folder: {paths:?}",
            file.display()
        );
    }
    Ok(())
}
