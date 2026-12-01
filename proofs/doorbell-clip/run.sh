#!/bin/sh
# The whole proof, on this machine only (loopback):
#   1. go2rtc (official release, downloaded into .tools/ and checked against
#      the digest GitHub publishes) plays a made-up camera: ffmpeg's test
#      picture with noise, H.264 1920x1080 at 15 fps, a keyframe every 2 s,
#      no extra keyframes on scene cuts (as a camera), about 3 Mbit/s, served over RTSP on loopback only;
#   2. doorbell-clip (Rust) holds its last seconds and, on two simulated
#      rings, writes two clips that start before each ring;
#   3. its processor time and memory are sampled every second;
#   4. the clips are checked with ffprobe, decoded in full by ffmpeg, and
#      opened by AVFoundation, which also saves frames to look at.
# Usage: ./run.sh [PRE] [POST] [RINGS]   (defaults: 5 10 60,100)
set -eu
cd "$(dirname "$0")"

PRE=${1:-5}
POST=${2:-10}
RINGS=${3:-60,100}
# Ports on loopback, away from go2rtc's defaults (8554 is also the Android
# emulator's own control port).
RTSP_PORT=${RTSP_PORT:-28554}
API_PORT=${API_PORT:-21984}
WEBRTC_PORT=${WEBRTC_PORT:-28555}
GO2RTC_VERSION=v1.10.0
GO2RTC_SHA256=637090072bef360f373de716e5db8764f609282b871e2efaf942d2e5504fac2b

for tool in ffmpeg ffprobe curl shasum; do
  command -v "$tool" >/dev/null || { echo "needs $tool"; exit 1; }
done

GO2RTC=.tools/go2rtc-dl/go2rtc_darwin_arm64
if [ ! -x "$GO2RTC" ]; then
  mkdir -p .tools/go2rtc-dl
  curl -sSL -o .tools/go2rtc-dl/go2rtc.tar.gz \
    "https://github.com/AlexxIT/go2rtc/releases/download/$GO2RTC_VERSION/go2rtc_darwin_arm64.tar.gz"
  echo "$GO2RTC_SHA256  .tools/go2rtc-dl/go2rtc.tar.gz" | shasum -a 256 -c -
  tar -xzf .tools/go2rtc-dl/go2rtc.tar.gz -C .tools/go2rtc-dl
fi

cargo build --release --quiet

rm -rf run && mkdir -p run/clips run/frames && chmod 700 run
PW=$(openssl rand -hex 16)
# Written by the script, never by a person, as the Hub would. Every listener
# on loopback; no STUN server (go2rtc's default is a public one); SRTP
# (HomeKit, on :8443 by default) off; only the modules the proof needs.
cat > run/go2rtc.yaml <<EOF
app:
  modules: [api, rtsp, exec, mp4]
log:
  level: info
api:
  listen: "127.0.0.1:${API_PORT}"
  username: proof
  password: "$PW"
  local_auth: true
rtsp:
  listen: "127.0.0.1:${RTSP_PORT}"
  username: proof
  password: "$PW"
webrtc:
  listen: "127.0.0.1:${WEBRTC_PORT}"
  ice_servers: []
srtp:
  listen: ""
streams:
  doorcam: "exec:ffmpeg -hide_banner -loglevel error -re -f lavfi -i testsrc=size=1920x1080:rate=15 -vf noise=alls=8:allf=t -c:v libx264 -preset veryfast -tune zerolatency -profile:v main -pix_fmt yuv420p -g 30 -keyint_min 30 -sc_threshold 0 -bf 0 -b:v 3M -maxrate 3M -bufsize 3M -rtsp_transport tcp -f rtsp {output}"
EOF
chmod 600 run/go2rtc.yaml

"$GO2RTC" -config run/go2rtc.yaml > run/go2rtc.log 2>&1 &
G2=$!
REC=""
cleanup() {
  [ -n "$REC" ] && kill "$REC" 2>/dev/null || true
  kill "$G2" 2>/dev/null || true
}
trap cleanup EXIT INT TERM
i=0
until nc -z 127.0.0.1 "$RTSP_PORT" 2>/dev/null; do
  i=$((i + 1)); [ $i -gt 50 ] && { echo "go2rtc did not start"; cat run/go2rtc.log; exit 1; }
  sleep 0.1
done
# Something else may hold a port (then nc above talked to it, not to go2rtc).
sleep 0.5
if grep -q 'address already in use' run/go2rtc.log; then
  echo "a port is taken by another program (RTSP_PORT=$RTSP_PORT API_PORT=$API_PORT WEBRTC_PORT=$WEBRTC_PORT):"
  grep 'address already in use' run/go2rtc.log; exit 1
fi

CAMERA_USER=proof CAMERA_PASSWORD="$PW" ./target/release/doorbell-clip \
  --url rtsp://127.0.0.1:${RTSP_PORT}/doorcam --pre "$PRE" --post "$POST" --ring-at "$RINGS" \
  --out run/clips > run/recorder.log 2>&1 &
REC=$!
START=$(date +%s)
echo "seconds,rss_kb,cpu_time" > run/usage.csv
n=0
while kill -0 "$REC" 2>/dev/null; do
  line=$(ps -o rss=,time= -p "$REC" 2>/dev/null || true)
  [ -n "$line" ] && echo "$n,$(echo $line | tr ' ' ',')" >> run/usage.csv
  if [ $n -eq 30 ]; then
    {
      # (the user column left out: this file may be quoted in public)
      echo "== sockets of go2rtc"; lsof -nP -a -p "$G2" -i | awk '{$3=""; print}' || true
      echo "== sockets of doorbell-clip"; lsof -nP -a -p "$REC" -i | awk '{$3=""; print}' || true
    } > run/sockets.txt
    # go2rtc's RTSP server skips its password for loopback clients: anything
    # on the same machine can read the stream without it.
    if ffprobe -v error -rtsp_transport tcp -select_streams v -show_entries stream=codec_name,width,height \
        -of csv=p=0 rtsp://127.0.0.1:${RTSP_PORT}/doorcam > run/rtsp-without-password.txt 2>&1; then
      echo "RTSP without a password from loopback: ANSWERED ($(cat run/rtsp-without-password.txt))" >> run/sockets.txt
    else
      echo "RTSP without a password from loopback: refused" >> run/sockets.txt
    fi
    # The API with local_auth: true refuses loopback without the password.
    code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${API_PORT}/api/streams")
    echo "API without a password from loopback (local_auth: true): HTTP $code" >> run/sockets.txt
    # go2rtc writing an MP4 itself: from the request on, never before it.
    curl -s -u "proof:$PW" -o run/go2rtc-5s.mp4 \
      "http://127.0.0.1:${API_PORT}/api/stream.mp4?src=doorcam&duration=5&filename=go2rtc-5s.mp4" &
  fi
  sleep 1
  n=$(( $(date +%s) - START ))
done
wait "$REC" || { echo "doorbell-clip failed"; cat run/recorder.log; exit 1; }
REC=""
cat run/recorder.log

echo
echo "== processor and memory of doorbell-clip (sampled every second by ps)"
FIRST_RING=${RINGS%%,*}
awk -F, -v ring="$FIRST_RING" -v post="$POST" '
  function secs(t,  a, n) { n = split(t, a, ":"); return n == 3 ? a[1]*3600 + a[2]*60 + a[3] : a[1]*60 + a[2] }
  NR == 1 { next }
  { s = $1; c = secs($3); rss = $2
    if (rss > peak) peak = rss
    if (s >= 10 && s <= ring - 1) { if (!w0s) { w0s = s; w0c = c } w1s = s; w1c = c; if (rss > wpeak) wpeak = rss }
    if (s >= ring && s <= ring + post + 2) { if (!r0s) { r0s = s; r0c = c } r1s = s; r1c = c; if (rss > rpeak) rpeak = rss }
    last = c }
  END {
    printf "waiting (%d s to %d s): %.2f %% of one core on average, resident memory up to %.1f MB\n", w0s, w1s, 100 * (w1c - w0c) / (w1s - w0s), wpeak / 1024
    printf "ring and clip (%d s to %d s): %.2f %% of one core on average, resident memory up to %.1f MB\n", r0s, r1s, 100 * (r1c - r0c) / (r1s - r0s), rpeak / 1024
    printf "whole run: %.2f s of processor time, peak resident memory %.1f MB\n", last, peak / 1024
  }' run/usage.csv

echo
cat run/sockets.txt

echo
echo "== the clips"
for clip in run/clips/*.mp4; do
  name=$(basename "$clip" .mp4)
  echo "-- $clip"
  ffprobe -v error -show_entries format=format_name,duration,size:stream=codec_name,profile,width,height,avg_frame_rate,nb_frames \
    -of default=nw=1 "$clip"
  errors=$(ffmpeg -v error -i "$clip" -f null - 2>&1 | wc -l | tr -d ' ')
  echo "ffmpeg decoded every frame: $errors error line(s)"
  head -c 40 "$clip" | xxd | head -3
  # The frame at the clip's start, and the frame at the ring.
  before=$(grep "ring ${name#ring-} written" run/recorder.log | sed -E 's/.*starts ([0-9.]+) s before.*/\1/')
  if command -v swift >/dev/null; then
    swift check-clip.swift "$clip" "run/frames/$name" 0 "$before" || echo "AVFoundation check failed"
  fi
done
if [ -s run/go2rtc-5s.mp4 ]; then
  echo "-- run/go2rtc-5s.mp4 (go2rtc's own /api/stream.mp4?duration=5)"
  ffprobe -v error -show_entries format=format_name,duration,size:stream=codec_name,nb_frames -of default=nw=1 run/go2rtc-5s.mp4
fi
