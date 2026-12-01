//! The app's identifier is `org.usevesta.app`, under the domain the project
//! holds (`usevesta.org`), on every platform.
//!
//! That no file names the identifier it had before, or a package under it
//! (documents included), is checked by
//! `.github/guards/the-old-app-identifier.sh`, which CI runs on every change,
//! a pull request of documents alone included.

use std::path::Path;

/// The identifier, on every platform.
const IDENTIFIER: &str = "org.usevesta.app";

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
