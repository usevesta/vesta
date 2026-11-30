#!/bin/sh
# Builds the iOS app: `pnpm tauri ios build` with the same arguments, made
# safe for this public repository and for the Apple account.
#
#   cd apps/tauri
#   ./scripts/ios-build.sh --debug --target aarch64-sim              # a simulator
#   APPLE_DEVELOPMENT_TEAM=<team> ./scripts/ios-build.sh --debug     # a device
#
# - A device build needs the developer team, and Tauri writes it into the
#   Xcode project (project.pbxproj) while building. This puts the project
#   back when the build ends, however it ends, so the team never stays in a
#   file that could be committed. It refuses to start if those files already
#   have changes of their own, so it never throws away anyone's edits.
# - Tauri passes -allowProvisioningUpdates to every xcodebuild it runs,
#   which lets Xcode create or renew profiles, identifiers and devices in
#   the Apple account signed in to Xcode. This drops it: the app is signed
#   only with what the Mac already has (an Apple Development identity and a
#   profile that covers com.usevesta.app and the device), and fails plainly
#   when that is missing. To let Xcode fix that in your account, run
#   `pnpm tauri ios build` yourself (and restore the project afterwards).
set -eu

cd "$(dirname "$0")/.."
generated=src-tauri/gen/apple
written="$generated/vesta-app.xcodeproj/project.pbxproj $generated/ExportOptions.plist"

# shellcheck disable=SC2086 # two paths, no spaces
if ! git diff --quiet -- $written; then
  echo "$written: changes of their own; commit or restore them first (this script puts them back after building)." >&2
  exit 1
fi

shim=$(mktemp -d)
# shellcheck disable=SC2086
cleanup() { git restore -- $written; rm -rf "$shim"; }
trap cleanup EXIT
trap 'exit 130' INT TERM

cat > "$shim/xcodebuild" <<'EOF'
#!/bin/sh
# Every argument but -allowProvisioningUpdates (scripts/ios-build.sh).
for arg do
  shift
  [ "$arg" = -allowProvisioningUpdates ] || set -- "$@" "$arg"
done
exec /usr/bin/xcodebuild "$@"
EOF
chmod +x "$shim/xcodebuild"

PATH="$shim:$PATH" pnpm tauri ios build "$@"
