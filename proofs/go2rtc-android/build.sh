#!/bin/sh
# Builds VESTA's wall-tablet app (debug, arm64, --features go2rtc-spike) as
# main has it, plus the spike. PROOF, NOT FOR MERGING.
#   ./build.sh extracted   go2rtc inside, libraries extracted at install (default)
#   ./build.sh in-apk      go2rtc inside, libraries left in the APK (Android's default)
#   ./build.sh without     no go2rtc (the baseline for sizes)
# Output: run/vesta-<variant>.apk
set -eu
cd "$(dirname "$0")"
VARIANT=${1:-extracted}
ROOT=$(cd ../.. && pwd)
LIB=$ROOT/apps/tauri/plugins/panel/android/src/main/jniLibs/arm64-v8a/libgo2rtc.so
export ANDROID_HOME=${ANDROID_HOME:-$HOME/Library/Android/sdk}
export NDK_HOME=${NDK_HOME:-$(ls -d "$ANDROID_HOME"/ndk/* | tail -1)}
export JAVA_HOME=${JAVA_HOME:-$(/usr/libexec/java_home -v 17)}
mkdir -p run
case "$VARIANT" in
  extracted) export VESTA_LEGACY_PACKAGING=true ;;
  in-apk) export VESTA_LEGACY_PACKAGING=false ;;
  without) export VESTA_LEGACY_PACKAGING=false; [ -f "$LIB" ] && mv "$LIB" run/libgo2rtc.so.aside ;;
  *) echo "extracted | in-apk | without"; exit 2 ;;
esac
[ "$VARIANT" = without ] || [ -f "$LIB" ] || { echo "run ./fetch-go2rtc.sh first"; exit 1; }
restore() { [ -f run/libgo2rtc.so.aside ] && mv run/libgo2rtc.so.aside "$LIB" || true; }
trap restore EXIT
(cd "$ROOT/apps/tauri" && pnpm tauri android build --debug --target aarch64 --apk --features go2rtc-spike)
cp "$ROOT/apps/tauri/src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk" "run/vesta-$VARIANT.apk"
ls -l "run/vesta-$VARIANT.apk"
