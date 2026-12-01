//! The wall tablet's home service hands Android's context to `ndk-context`
//! when it starts the home before the panel (`src/entry.rs`), and Tauri's
//! glue sets it again when the panel's first activity starts. The original
//! crate panics on that second call and would end the app as the panel
//! opens; the workspace builds a patched copy instead (`vendor/ndk-context`,
//! `[patch.crates-io]` in the workspace's `Cargo.toml`).
//!
//! Cargo only warns when a patch stops applying (for example once Tauri
//! moves to another `ndk-context` version), and the original would come
//! back without a sound. This fails instead: the lock file must hold one
//! `ndk-context`, the patched copy's version, built from the copy (no
//! registry source), and no unused patch.

const LOCK: &str = include_str!("../../../../Cargo.lock");
const WORKSPACE: &str = include_str!("../../../../Cargo.toml");
const PATCHED: &str = include_str!("../../../../vendor/ndk-context/Cargo.toml");
const PATCHED_SOURCE: &str = include_str!("../../../../vendor/ndk-context/src/lib.rs");

/// The `[[package]]` (or `[[patch.unused]]`) entries of the lock file named
/// `name`.
fn entries<'a>(lock: &'a str, section: &str, name: &str) -> Vec<&'a str> {
    lock.split("\n[[")
        .filter(|entry| entry.starts_with(section))
        .filter(|entry| {
            entry
                .lines()
                .any(|line| line == format!("name = \"{name}\""))
        })
        .collect()
}

fn version_of(manifest: &str) -> Option<&str> {
    manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \""))
        .and_then(|rest| rest.strip_suffix('"'))
}

#[test]
fn the_patched_ndk_context_is_the_one_in_the_build() {
    let patched = version_of(PATCHED).expect("the patched copy names its version");

    let built = entries(LOCK, "package]]", "ndk-context");
    assert_eq!(
        built.len(),
        1,
        "exactly one ndk-context in the build: {built:?}"
    );
    let built = built[0];
    assert!(
        built.contains(&format!("version = \"{patched}\"")),
        "the build's ndk-context is the patched copy's version {patched}: {built}"
    );
    assert!(
        !built.contains("source = "),
        "the build's ndk-context comes from vendor/ndk-context, not a registry: {built}"
    );
    assert!(
        entries(LOCK, "patch.unused]]", "ndk-context").is_empty(),
        "the ndk-context patch is unused: the original crate is back in the build"
    );

    // Pinned to that exact version, and patched from the copy.
    assert!(WORKSPACE.contains(&format!("ndk-context = \"={patched}\"")));
    let patch = WORKSPACE
        .split_once("[patch.crates-io]")
        .map(|(_, rest)| rest)
        .expect("the workspace patches crates.io");
    assert!(
        patch
            .lines()
            .any(|line| line.starts_with("ndk-context") && line.contains("vendor/ndk-context")),
        "ndk-context is patched from vendor/ndk-context"
    );
}

/// The copy still does what it is there for, should it ever be refreshed
/// from upstream: the first context set stays, behind a `OnceLock`, and
/// nothing in it asserts (upstream asserts the context was never set). A
/// test calling it would need `unsafe` code; this reads its source.
#[test]
fn the_patched_ndk_context_keeps_the_first_context() {
    assert!(PATCHED_SOURCE.contains("static ANDROID_CONTEXT: OnceLock<AndroidContext>"));
    assert!(PATCHED_SOURCE.contains("let _ = ANDROID_CONTEXT.set(AndroidContext {"));
    assert!(!PATCHED_SOURCE.contains("static mut"));
    assert!(!PATCHED_SOURCE.contains("assert!"));
    assert!(!PATCHED_SOURCE.contains(".take()"));
}
