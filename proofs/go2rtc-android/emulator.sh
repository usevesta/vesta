#!/bin/sh
# Starts the existing AVD (vesta_tablet unless AVD is set) read-only and
# without a window, on its own console port, and waits for it to boot.
# Stop it with: $ANDROID_HOME/platform-tools/adb -s emulator-5584 emu kill
# PROOF, NOT FOR MERGING.
set -eu
cd "$(dirname "$0")"
export ANDROID_HOME=${ANDROID_HOME:-$HOME/Library/Android/sdk}
AVD=${AVD:-vesta_tablet}
PORT=${PORT:-5584}
ADB="$ANDROID_HOME/platform-tools/adb -s emulator-$PORT"
mkdir -p run
"$ANDROID_HOME/emulator/emulator" -avd "$AVD" -read-only -no-window -no-audio -no-boot-anim \
  -port "$PORT" > run/emulator.log 2>&1 &
$ADB wait-for-device
until [ "$($ADB shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; do sleep 2; done
echo "emulator-$PORT booted: $($ADB shell getprop ro.build.version.release | tr -d '\r') (API $($ADB shell getprop ro.build.version.sdk | tr -d '\r')), $($ADB shell getprop ro.product.cpu.abi | tr -d '\r')"
