#!/bin/sh
# Every check of this proof, in order, on the existing AVD, then the
# emulator shut down. Needs run/vesta-extracted.apk and run/vesta-in-apk.apk
# (./build.sh), and ./camera.sh running. About 15 minutes.
# Output: run/*.txt, copied into evidence/ by the end. PROOF, NOT FOR MERGING.
set -u
cd "$(dirname "$0")"
export ANDROID_HOME=${ANDROID_HOME:-$HOME/Library/Android/sdk}
export PORT=${PORT:-5584}
export PKG=${PKG:-org.usevesta.app}
a() { "$ANDROID_HOME/platform-tools/adb" -s "emulator-$PORT" "$@" 2>&1 | tr -d '\r'; }
wait_log() { i=0; until grep -q "$1" run/logcat.txt || [ $i -ge "$2" ]; do sleep 1; i=$((i + 1)); done; }

./emulator.sh
"$ANDROID_HOME/platform-tools/adb" -s "emulator-$PORT" logcat -v threadtime -T 1 > run/logcat.txt 2>&1 &
LOGCAT=$!
trap 'kill $LOGCAT 2>/dev/null; a emu kill >/dev/null' EXIT INT TERM

echo "== install and open the panel"
a install -r run/vesta-extracted.apk | tail -1
a shell am start -n "$PKG/.MainActivity" | tail -1
wait_log 'SPIKE memory (idle' 90
sleep 30

echo "== what another app can reach"; ./probe.sh > /dev/null
echo "== 4 minutes in the background"; ./background.sh 4 > /dev/null
echo "== lifecycle"; ./lifecycle.sh service > /dev/null; ./lifecycle.sh kill > /dev/null

echo "== the phantom-process limit"
./lifecycle.sh phantoms > /dev/null
start=$(date +%s)
{
  while [ $(( $(date +%s) - start )) -lt 600 ]; do
    n=$(a shell dumpsys activity processes | grep -c PhantomProcessRecord)
    s=$(a shell pidof sleep | wc -w | tr -d ' ')
    echo "$(date +%H:%M:%S) known phantoms $n, sleeps alive $s, go2rtc $(a shell pidof libgo2rtc.so)"
    if [ "$n" -gt 30 ] || { [ "$n" -gt 0 ] && [ "$s" -lt 40 ]; }; then
      sleep 30
      echo "$(date +%H:%M:%S) 30 s later: sleeps alive $(a shell pidof sleep | wc -w | tr -d ' '), go2rtc $(a shell pidof libgo2rtc.so)"
      break
    fi
    sleep 20
  done
  a logcat -d -v time -s ActivityManager:I | grep -i phantom | tail -15
} > run/phantoms-watch.txt
a shell run-as "$PKG" pkill -f 'sleep 3600'

echo "== go2rtc's processor time over 60 s"
sleep 10
G=$(a shell pidof libgo2rtc.so)
t1=$(a shell run-as "$PKG" cat "/proc/$G/stat" | awk '{ print $14 + $15 }')
sleep 60
t2=$(a shell run-as "$PKG" cat "/proc/$G/stat" | awk '{ print $14 + $15 }')
echo "go2rtc pid $G (still $(a shell pidof libgo2rtc.so)): $((t2 - t1)) ticks of 1/100 s in 60 s on $(a shell nproc) cores" > run/cpu.txt

./lifecycle.sh stop > /dev/null

echo "== Android's default packaging (libraries left in the APK)"
a install -r run/vesta-in-apk.apk | tail -1
mark=$(wc -l < run/logcat.txt | tr -d " ")
a shell am start -n "$PKG/.MainActivity" | tail -1
i=0; until tail -n +"$mark" run/logcat.txt | grep -q 'SPIKE failed\|go2rtc started' || [ $i -ge 60 ]; do sleep 1; i=$((i + 1)); done
tail -n +"$mark" run/logcat.txt | grep 'SPIKE' | sed -E 's/^12-01 ([0-9:]+)\.[0-9]+ .*go2rtc_spike: /\1 /' > run/in-apk.txt
a shell am force-stop "$PKG"

kill $LOGCAT 2>/dev/null
a emu kill
trap - EXIT INT TERM
sleep 3

mkdir -p evidence
grep -E 'SPIKE|GO2RTC|PhantomProcessRecord' run/logcat.txt \
  | sed -E 's/ RustStdoutStderr: [0-9TZ:.-]+ +INFO vesta_app_lib::hub::go2rtc_spike:/ /; s/ RustStdoutStderr: [0-9TZ:.-]+ +(WARN|ERROR) vesta_app_lib::hub::go2rtc_spike:/ \1/' \
  > evidence/spike-log.txt
grep 'avc' run/logcat.txt | grep ' libgo2rtc.so: ' >> evidence/spike-log.txt
cp run/probe.txt run/background.txt run/phantoms-watch.txt run/in-apk.txt run/cpu.txt evidence/
cat run/lifecycle-service.txt run/lifecycle-kill.txt run/lifecycle-phantoms.txt run/lifecycle-stop.txt > evidence/lifecycle.txt
{
  for v in in-apk extracted; do
    echo "== $v"
    unzip -lv "run/vesta-$v.apk" | grep 'lib/arm64-v8a/' | awk '{ printf "%-12s %-7s %-12s %s\n", $1, $2, $3, $NF }'
  done
} > evidence/apk-sizes.txt
echo "done: evidence/"
