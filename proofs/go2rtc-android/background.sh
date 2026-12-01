#!/bin/sh
# The panel off screen, the screen off, the tablet forced into Doze, for
# MINUTES (default 4); then back. Is go2rtc still there and still playing?
# PROOF, NOT FOR MERGING. Output: run/background.txt (and the spike's log).
set -u
cd "$(dirname "$0")"
export ANDROID_HOME=${ANDROID_HOME:-$HOME/Library/Android/sdk}
PORT=${PORT:-5584}
PKG=${PKG:-org.usevesta.app}
MINUTES=${1:-4}
a() { "$ANDROID_HOME/platform-tools/adb" -s "emulator-$PORT" "$@" 2>&1 | tr -d '\r'; }
{
  echo "== before: go2rtc $(a shell pidof libgo2rtc.so), the app $(a shell pidof $PKG), at $(date +%H:%M:%S)"
  a shell input keyevent KEYCODE_HOME
  a shell input keyevent KEYCODE_SLEEP
  a shell dumpsys battery unplug
  a shell dumpsys deviceidle force-idle
  echo "== Doze: $(a shell dumpsys deviceidle get deep); screen: $(a shell dumpsys power | grep -m1 -o 'mWakefulness=[A-Za-z]*')"
  echo "== the app's state: $(a shell dumpsys activity processes $PKG | grep -m1 -oE 'procState=[A-Z_]+|curProcState=[0-9]+')"
  sleep $((MINUTES * 60))
  echo "== after $MINUTES min: go2rtc $(a shell pidof libgo2rtc.so), the app $(a shell pidof $PKG), at $(date +%H:%M:%S)"
  echo "== Doze: $(a shell dumpsys deviceidle get deep)"
  a shell dumpsys deviceidle unforce
  a shell dumpsys battery reset
  a shell input keyevent KEYCODE_WAKEUP
} > run/background.txt
cat run/background.txt
