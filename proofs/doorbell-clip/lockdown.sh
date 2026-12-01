#!/bin/sh
# The go2rtc configuration the design asks the Hub to write
# (docs/architecture/cameras.md, section 2), checked on this machine:
#   - a made-up camera (go2rtc + ffmpeg) on 127.0.0.1:8654;
#   - "the Hub's go2rtc": no TCP API, the API only on a Unix socket with a
#     password even for local callers, only the paths VESTA uses, RTSP server
#     off, the camera's password passed in the environment (the file holds
#     none), no STUN server;
#   - then: what listens, what answers without and with the password, which
#     paths exist, and that the RTSP client still pulls the camera.
# Output: evidence/lockdown.txt. Loopback only.
set -eu
cd "$(dirname "$0")"
GO2RTC=$PWD/.tools/go2rtc-dl/go2rtc_darwin_arm64
[ -x "$GO2RTC" ] || { echo "run ./run.sh once first (it downloads go2rtc)"; exit 1; }
OUT=$PWD/evidence/lockdown.txt

rm -rf run/lockdown && mkdir -p run/lockdown && chmod 700 run/lockdown
cd run/lockdown
API_PW=$(openssl rand -hex 16)
CAMERA_PASSWORD=$(openssl rand -hex 8)
export CAMERA_PASSWORD

cat > cam.yaml <<'EOF'
app: { modules: [api, rtsp, exec] }
api: { listen: "" }
rtsp: { listen: "127.0.0.1:8654" }
srtp: { listen: "" }
streams:
  doorcam: "exec:ffmpeg -hide_banner -loglevel error -re -f lavfi -i testsrc=size=640x360:rate=15 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -sc_threshold 0 -bf 0 -pix_fmt yuv420p -rtsp_transport tcp -f rtsp {output}"
EOF
# The Hub's: a short socket path (sun_path is 104 bytes on macOS), relative
# to this 0700 folder.
cat > hub.yaml <<EOF
app: { modules: [api, ws, rtsp, webrtc, mp4] }
api:
  listen: ""
  unix_listen: "g.sock"
  local_auth: true
  username: hub
  password: "$API_PW"
  allow_paths: [/api, /api/webrtc, /api/ws, /api/frame.mp4]
rtsp: { listen: "" }
srtp: { listen: "" }
webrtc: { listen: "127.0.0.1:8655", ice_servers: [] }
streams:
  d7f3: "rtsp://vesta:\${CAMERA_PASSWORD}@127.0.0.1:8654/doorcam#backchannel=0#media=video"
EOF
chmod 600 cam.yaml hub.yaml

"$GO2RTC" -config cam.yaml > cam.log 2>&1 & CAM=$!
"$GO2RTC" -config hub.yaml > hub.log 2>&1 & HUB=$!
trap 'kill $CAM $HUB 2>/dev/null || true' EXIT INT TERM
sleep 1.5

code() { curl -s -o /dev/null -w '%{http_code}' --unix-socket g.sock "$@"; }
{
  echo "go2rtc $("$GO2RTC" --version 2>&1 | head -1 | sed 's/^go2rtc //')"
  echo "== the Hub's go2rtc: its network listeners (TCP and UDP)"
  lsof -nP -a -p "$HUB" -i | awk 'NR > 1 { print $5, $8, $9, $10 }'
  echo "== its Unix sockets"
  lsof -nP -a -p "$HUB" -U | awk 'NR > 1 && $NF ~ /sock/ { print $5, $NF }' | sed 's#.*/##'
  echo "== the socket file and folder"
  ls -ld . g.sock | awk '{ print $1, $NF }'
  echo "== the API without the password: /api -> $(code http://x/api)"
  echo "== with the password:"
  for p in /api "/api/frame.mp4?src=d7f3" "/api/webrtc?src=d7f3" "/api/ws?src=d7f3"; do
    echo "   $p -> $(code -u "hub:$API_PW" "http://x$p")"
  done
  echo "== paths outside allow_paths, with the password (404 = never registered):"
  for p in /api/config /api/exit /api/streams "/api/stream.mp4?src=d7f3" "/api/frame.jpeg?src=d7f3" /api/restart /onvif/device_service; do
    echo "   $p -> $(code -u "hub:$API_PW" "http://x$p")"
  done
  curl -s -u "hub:$API_PW" --unix-socket g.sock 'http://x/api/frame.mp4?src=d7f3' -o frame.mp4
  echo "== one frame of the camera through the socket, the RTSP server off: $(ffprobe -v error -show_entries stream=codec_name,width,height -of csv=p=0 frame.mp4)"
  if grep -q "$CAMERA_PASSWORD" hub.yaml; then
    echo "== the camera's password IS in the configuration file"
  else
    echo "== the camera's password is not in the configuration file (it came from the environment)"
  fi
  if grep -q "$CAMERA_PASSWORD" hub.log; then
    echo "== the camera's password IS in go2rtc's log"
  else
    echo "== the camera's password is not in go2rtc's log"
  fi
} > "$OUT" 2>&1
cat "$OUT"
