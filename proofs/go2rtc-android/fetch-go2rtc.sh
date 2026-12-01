#!/bin/sh
# Puts go2rtc's official Linux arm64 release into the panel plugin's native
# libraries as libgo2rtc.so (git-ignored), after checking it against the
# SHA-256 digest GitHub publishes for the asset. PROOF, NOT FOR MERGING.
set -eu
cd "$(dirname "$0")"
VERSION=v1.10.0
ASSET=go2rtc_linux_arm64.tar.gz
DEST=../../apps/tauri/plugins/panel/android/src/main/jniLibs/arm64-v8a
mkdir -p .tools/dl "$DEST"
digest=$(curl -sSL "https://api.github.com/repos/AlexxIT/go2rtc/releases/tags/$VERSION" \
  | python3 -I -c "import json,sys; print([a['digest'] for a in json.load(sys.stdin)['assets'] if a['name']=='$ASSET'][0])")
curl -sSL -o ".tools/dl/$ASSET" "https://github.com/AlexxIT/go2rtc/releases/download/$VERSION/$ASSET"
echo "${digest#sha256:}  .tools/dl/$ASSET" | shasum -a 256 -c -
tar -xzf ".tools/dl/$ASSET" -C .tools/dl
cp .tools/dl/go2rtc_linux_arm64 "$DEST/libgo2rtc.so"
file "$DEST/libgo2rtc.so"
ls -l "$DEST/libgo2rtc.so"
