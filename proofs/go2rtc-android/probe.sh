#!/bin/sh
# What another app could reach, with `adb shell` as the stand-in: the shell
# user (uid 2000, SELinux domain `shell`) on the emulator. It is not an
# installed app (`untrusted_app`): it may read more of /proc and run
# dumpsys, and it cannot do what only the app's own user can. For files it
# is denied what an app is denied (another user's 0700 folder); for the
# network it can reach what any app with INTERNET can reach.
# PROOF, NOT FOR MERGING. Output: run/probe.txt
set -u
cd "$(dirname "$0")"
export ANDROID_HOME=${ANDROID_HOME:-$HOME/Library/Android/sdk}
PORT=${PORT:-5584}
PKG=${PKG:-com.usevesta.app}
sh_() { "$ANDROID_HOME/platform-tools/adb" -s "emulator-$PORT" shell "$@" 2>&1 | tr -d '\r'; }
{
  echo "== who the probe is: $(sh_ id)"
  G=$(sh_ "pidof libgo2rtc.so")
  APP=$(sh_ "pidof $PKG")
  echo "== processes: the app $APP, go2rtc $G"
  sh_ "ps -A -o PID,PPID,USER,LABEL,RSS,NAME" | grep -E "PID|$PKG|go2rtc" | sed 's/  */ /g'
  echo "== every TCP and UDP listener on the tablet (address:port, user id)"
  sh_ "cat /proc/net/tcp /proc/net/tcp6" | awk 'NR > 1 && $4 == "0A" { print "tcp", $2, "uid", $8 }' | sort -u
  sh_ "cat /proc/net/udp /proc/net/udp6" | awk 'NR > 1 && $2 !~ /local_address/ { print "udp", $2, "uid", $8 }' | sort -u
  echo "   (hex address:port; 0100007F = 127.0.0.1; the app's uid: $(sh_ "stat -c %u /proc/$APP"))"
  echo "== loopback ports go2rtc would use by default: 1984 (API), 8554 (RTSP), 8443 (SRTP), 8555 (WebRTC)"
  for p in 1984 8554 8443 8555; do
    r=$(sh_ "echo | nc -w 2 127.0.0.1 $p >/dev/null 2>&1 && echo OPEN || echo refused")
    echo "   127.0.0.1:$p -> $r"
  done
  echo "== the app's private folders"
  sh_ "ls -la /data/user/0/$PKG/" | head -3
  sh_ "ls -la /data/user/0/$PKG/no_backup/go2rtc/" | head -3
  echo "== go2rtc's Unix socket, connected to directly"
  sh_ "echo 'GET /api HTTP/1.0' | nc -U /data/user/0/$PKG/no_backup/go2rtc/g.sock" | head -3
  echo "== go2rtc's memory and environment, read directly"
  sh_ "cat /proc/$G/environ" | head -c 200; echo
  sh_ "grep -E 'VmRSS|Threads' /proc/$G/status"
  echo "== the WebRTC port on the tablet's own address (media only, not HTTP)"
  IP=$(sh_ "ip -4 -o addr" | awk '$4 !~ /^127\./ { sub(/\/.*/, "", $4); print $4; exit }')
  sh_ "printf 'GET /api HTTP/1.0\r\n\r\n' | nc -w 2 $IP 8555" | head -c 200; echo " <- its answer to an HTTP request at $IP:8555"
  echo "== as the app's own user (run-as: debuggable builds only)"
  sh_ "run-as $PKG ls -la no_backup/go2rtc/"
} > run/probe.txt 2>&1
cat run/probe.txt
