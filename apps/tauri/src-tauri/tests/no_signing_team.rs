//! Public repository: no Apple developer team in any file of the app's iOS
//! project. The team comes from `APPLE_DEVELOPMENT_TEAM` when someone
//! builds for a device, and Tauri writes it into the generated Xcode
//! project then (README, "iOS and iPadOS"): this fails if such a change, or
//! a team in the Tauri config, is ever committed.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Every file under `dir` (none when it does not exist yet).
fn files_under(dir: &Path, found: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            files_under(&path, found)?;
        } else {
            found.push(path);
        }
    }
    Ok(())
}

/// The team settings in `text` that hold a value: `DEVELOPMENT_TEAM = X;`
/// (Xcode), `DEVELOPMENT_TEAM: X` (XcodeGen), `"developmentTeam": "X"`
/// (Tauri). An empty value and the template's own placeholder are fine.
fn teams_in(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.contains("DEVELOPMENT_TEAM") || line.contains("developmentTeam"))
        .filter(|line| {
            let value = line
                .split_once(['=', ':'])
                .map(|(_, value)| value)
                .unwrap_or_default()
                .trim()
                .trim_end_matches([';', ','])
                .trim_matches('"')
                .trim();
            !(value.is_empty() || value.starts_with("{{"))
        })
        .map(|line| line.trim().to_owned())
        .collect()
}

#[test]
fn recognises_a_team() {
    assert_eq!(
        teams_in("\t\t\t\tDEVELOPMENT_TEAM = ABCDE12345;\n"),
        ["DEVELOPMENT_TEAM = ABCDE12345;"]
    );
    assert_eq!(teams_in("      DEVELOPMENT_TEAM: ABCDE12345\n").len(), 1);
    assert_eq!(teams_in(r#"  "developmentTeam": "ABCDE12345","#).len(), 1);
    assert!(teams_in("      DEVELOPMENT_TEAM: {{apple.development-team}}\n").is_empty());
    assert!(teams_in("\t\t\t\tDEVELOPMENT_TEAM = \"\";\n").is_empty());
    assert!(teams_in("{{#if apple.development-team}}\n").is_empty());
}

#[test]
fn no_team_in_the_ios_project() -> Result<(), Box<dyn Error>> {
    let dir = manifest_dir();
    let mut files = vec![
        dir.join("tauri.conf.json"),
        dir.join("ios-project.yml"),
        dir.join("Info.ios.plist"),
    ];
    files_under(&dir.join("gen").join("apple"), &mut files)?;
    for file in files {
        // Images and other binary files cannot hold the setting.
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        let teams = teams_in(&text);
        assert!(
            teams.is_empty(),
            "{} names a developer team: {teams:?}",
            file.display()
        );
    }
    Ok(())
}
