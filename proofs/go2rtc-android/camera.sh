#!/bin/sh
# The made-up camera, on this computer only: go2rtc (official macOS release,
# checked against GitHub's digest) serving ffmpeg's test picture as H.264
# 1920x1080, 15 fps, a keyframe every 2 s, about 3 Mbit/s, over RTSP on
# 127.0.0.1:28654. The emulator reaches this computer's loopback as
# 10.0.2.2; nothing listens on the home network. Ctrl-C stops it.
# PROOF, NOT FOR MERGING.
set -eu
cd "$(dirname "$0")"
VERSION=v1.10.0
ASSET=go2rtc_darwin_arm64.tar.gz
G=.tools/mac/go2rtc_darwin_arm64
if [ ! -x "$G" ]; then
  mkdir -p .tools/mac
  digest=$(curl -sSL "https://api.github.com/repos/AlexxIT/go2rtc/releases/tags/$VERSION" \
    | python3 -I -c "import json,sys; print([a['digest'] for a in json.load(sys.stdin)['assets'] if a['name']=='$ASSET'][0])")
  curl -sSL -o ".tools/mac/$ASSET" "https://github.com/AlexxIT/go2rtc/releases/download/$VERSION/$ASSET"
  echo "${digest#sha256:}  .tools/mac/$ASSET" | shasum -a 256 -c -
  tar -xzf ".tools/mac/$ASSET" -C .tools/mac
fi
mkdir -p run && chmod 700 run
cat > run/camera.yaml <<'YAML'
app: { modules: [rtsp, exec] }
api: { listen: "" }
rtsp: { listen: "127.0.0.1:28654" }
srtp: { listen: "" }
webrtc: { listen: "" }
streams:
  doorcam: "exec:ffmpeg -hide_banner -loglevel error -re -f lavfi -i testsrc=size=1920x1080:rate=15 -vf noise=alls=8:allf=t -c:v libx264 -preset veryfast -tune zerolatency -profile:v main -pix_fmt yuv420p -g 30 -keyint_min 30 -sc_threshold 0 -bf 0 -b:v 3M -maxrate 3M -bufsize 3M -rtsp_transport tcp -f rtsp {output}"
YAML
exec "$G" -config run/camera.yaml
