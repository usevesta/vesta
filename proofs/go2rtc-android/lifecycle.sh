#!/bin/sh
# go2rtc's life under the home's foreground service. PROOF, NOT FOR MERGING.
#   ./lifecycle.sh service   reinstall the same APK: Android restarts the app's
#                            process and the home's service starts the home with
#                            nothing opened (android-hub.md: "after an update of
#                            the app"); is go2rtc started with it?
#   ./lifecycle.sh kill      kill go2rtc (as the app's own user): does the Hub's
#                            loop start it again?
#   ./lifecycle.sh phantoms  the spike starts 40 more children: what does
#                            Android's limit on phantom processes kill?
#   ./lifecycle.sh stop      force-stop VESTA: does go2rtc go with it?
# Output: run/lifecycle-<step>.txt
set -u
cd "$(dirname "$0")"
export ANDROID_HOME=${ANDROID_HOME:-$HOME/Library/Android/sdk}
PORT=${PORT:-5584}
PKG=${PKG:-org.usevesta.app}
APK=${APK:-run/vesta-extracted.apk}
STEP=${1:?service | kill | phantoms | stop}
a() { "$ANDROID_HOME/platform-tools/adb" -s "emulator-$PORT" "$@" 2>&1 | tr -d '\r'; }
state() {
  echo "   at $(date +%H:%M:%S): the app $(a shell pidof $PKG), go2rtc $(a shell pidof libgo2rtc.so), sleeps $(a shell pidof sleep | wc -w | tr -d ' ')"
}
{
  echo "== $STEP"
  state
  case "$STEP" in
    service)
      a install -r "$APK" | tail -1
      i=0; until [ -n "$(a shell pidof libgo2rtc.so)" ] || [ $i -ge 60 ]; do sleep 1; i=$((i + 1)); done
      state
      echo "   on screen: $(a shell dumpsys activity activities | grep -m1 -E 'topResumedActivity|mResumedActivity' | sed 's/^ *//')"
      echo "   the home's service: $(a shell dumpsys activity services $PKG | grep -m1 -oE 'ServiceRecord\{[^}]*\}')"
      ;;
    kill)
      G=$(a shell pidof libgo2rtc.so)
      a shell run-as "$PKG" kill "$G"
      sleep 25
      state
      ;;
    phantoms)
      a shell run-as "$PKG" touch no_backup/go2rtc/phantoms
      sleep 40
      state
      echo "   Android's log about phantom processes:"
      a logcat -d -v time -s ActivityManager:I | grep -i phantom | tail -8
      ;;
    stop)
      a shell am force-stop "$PKG"
      sleep 5
      state
      ;;
  esac
} > "run/lifecycle-$STEP.txt"
cat "run/lifecycle-$STEP.txt"
