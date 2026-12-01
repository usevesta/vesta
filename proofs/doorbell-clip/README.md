# Proof, not for merging: a doorbell clip that starts before the ring

This folder answers the hardest part of [`docs/architecture/cameras.md`](../../docs/architecture/cameras.md)
(section 4, "Recordings"): **can the Hub, in Rust, always hold a camera's last seconds and, on a ring,
write a clip that starts *before* the ring, as an ordinary MP4 file, without re-encoding, cheaply
enough for a modest wall tablet?** It also answers "who writes it": here, pure Rust
([`retina`](https://github.com/scottlamb/retina) for RTSP and H.264,
[`shiguredo_mp4`](https://github.com/shiguredo/mp4-rs) for the file).

It is a branch and a draft pull request only. It is its own Cargo workspace, outside the
repository's members, so the repository's CI, lockfile and crates are untouched.

## What it does
- **The made-up camera.** [go2rtc](https://github.com/AlexxIT/go2rtc) v1.10.0 (its official
  release for macOS arm64, downloaded into `.tools/` by `run.sh` and checked against the SHA-256
  digest GitHub publishes for the asset) runs ffmpeg's test picture with noise as a stream:
  H.264 Main, 1920×1080, 15 fps, a keyframe every 2 s and none on scene cuts (as a camera),
  about 3 Mbit/s, served over RTSP on `127.0.0.1:28554` only (`run.sh` keeps off go2rtc's default
  ports; 8554 is also the Android emulator's own control port). The picture burns in the seconds
  since the source started, so a frame says by itself when it was taken. The configuration is
  written by the script, as the Hub would write it: every listener on loopback, no STUN server
  (go2rtc's default is a public one), SRTP (HomeKit, on `:8443` by default) off, only the modules
  the proof needs, a random password per run in a `0600` file.
- **`doorbell-clip`** (`src/`), what the Hub would run: it connects with RTSP over TCP, keeps the
  camera's H.264 frames as they arrive (nothing decoded or encoded) and always holds **the last
  5 s plus at most one keyframe interval** (`src/preroll.rs`, with unit tests). On a simulated
  ring (at 60 s and at 100 s: what a `doorbell.pressed` event would start) it takes the frames
  from the last keyframe at least 5 s before the ring, and keeps recording until 10 s after it.
  A second ring extends the recording, up to 2 minutes from its start (the index's space is
  reserved for that longest case, so it stays at the front).
  The clip is written **as it goes**, on a thread of its own so the stream never waits for the
  disk (`src/clip.rs`): the held frames at once, then each frame as it arrives; space for the
  index is kept at the front, so the finished file starts with it ("fast start"); it is written
  to `ring-N.mp4.part`, flushed to the disk and renamed only when complete; a recording that
  does not end cleanly (cut short, a frame whose time does not grow) is deleted, never renamed.
- **Hard limits** whatever the camera sends: the buffer never holds more than 64 MB or 4,000
  frames (a camera that stops sending keyframes cannot fill the memory), a clock that goes back
  starts it again, and retina ends the session if the camera's clock jumps by more than 10 s.
  Unit tests for each.
- **`lockdown.sh`** checks the go2rtc configuration the design asks the Hub to write
  ([below](#the-lock-down)); its output is `evidence/lockdown.txt`.
- **`run.sh`** starts go2rtc, runs `doorbell-clip`, samples its processor time and memory every
  second with `ps`, lists both programs' sockets at 30 s, and checks each clip with `ffprobe`, a
  full decode by `ffmpeg`, and **AVFoundation** (`check-clip.swift`: the media stack of
  QuickTime Player, Safari and the iPhone's and iPad's web views), which also saves the frame at
  the clip's start and the frame at the ring.

The recorder accepts only a loopback address and takes the camera's user name and password from
`CAMERA_USER` and `CAMERA_PASSWORD`, never from the URL, and never prints them.
`#![forbid(unsafe_code)]`.

## Run it
```sh
cd proofs/doorbell-clip
./run.sh                 # about two minutes; ./run.sh PRE POST RINGS, defaults 5 10 60,100
```
Needs `ffmpeg` and `ffprobe` on the path (for the made-up camera and the checks) and, for the
AVFoundation check, `swift` (Xcode's command line tools). Everything it makes goes into `run/`
(git-ignored). `cargo test` runs the buffer's tests. `./lockdown.sh` (after `run.sh` has
downloaded go2rtc) runs the lock-down check.

## What it showed (this Mac, 2026-12-01)
An Apple M5 Pro on macOS 27.2.1, with the hardened recorder (the limits above). Trimmed; the whole
summary is in `evidence/run-summary.txt`.

```text
[  0.071] connected (RTSP over TCP, loopback); H.264 at 90000 Hz; holding the last 5 s
…
[ 60.003] RING 1 (simulated) at stream time 60.400 s; the buffer gives 97 frames from the keyframe at 54.000 s, 6.40 s before the ring
[ 69.977] ring 1 written: run/clips/ring-1.mp4 — stream time 54.000 s to 70.400 s, 16.40 s of video, 247 frames (9 keyframes), 6.35 MB, index at the front (fast start); the clip starts 6.40 s before the ring and ends 10.00 s after it; the writer's thread was busy 26.8 ms in all
[100.002] RING 2 (simulated) at stream time 100.400 s; the buffer gives 97 frames from the keyframe at 94.000 s, 6.40 s before the ring
[109.969] ring 2 written: run/clips/ring-2.mp4 — … 16.40 s of video, 247 frames (9 keyframes), 6.36 MB, … the writer's thread was busy 18.0 ms in all
[109.970] done: 2 clip(s); the buffer's peak was 2.74 MB in 105 frames
```

**The clips are valid.** For each: `ffprobe` reads an MP4 (`mov,mp4,…`) with one H.264 Main
stream, 1920×1080, 15 fps, 247 frames, 16.47 s; `ffmpeg` decodes every frame with no error
line; the file starts with `ftyp` and then `moov` (fast start); AVFoundation says
`playable=true duration=16.467 s`, one `vide` track, `avc1`, 1920×1080, 15 fps.

**The time before the ring is really in it.** The ring came at the camera's second 60.4. The
clip's first frame and its frame at 6.40 s, as AVFoundation decoded them, show the camera's own
clock at **54** and **60**:

![The clip's first frame shows 54; its frame at the ring shows 60](evidence/ring-1-first-frame-and-ring.jpg)

**What it costs** (sampled every second by `ps`; the stream is about 3 Mbit/s):

| | Figure |
|---|---|
| Waiting (10 s to 59 s): processor | **0.08 % of one core** on average |
| Ring and clip (60 s to 72 s): processor | **0.17 % of one core** on average |
| Whole run (110 s, two clips) | 0.11 s of processor time |
| Resident memory, whole process | 8.4 MB waiting, **9.0 MB peak** |
| The buffer itself (5 s + one 2 s interval at 3 Mbit/s) | 2.74 MB peak, 105 frames |
| The writer's thread, per clip, all of its work | 18 to 27 ms |
| One clip (6.4 s before + 10 s after) | 6.35 to 6.36 MB (the index's space is reserved for a 2-minute recording) |
| `doorbell-clip`, release, stripped: macOS arm64 / Android arm64 | 2.2 MB / 2.2 MB |
| `unsafe` in the proof's own code | none (`#![forbid(unsafe_code)]`); `shiguredo_mp4`: none; `retina`: 5 lines in 3 files |
| C code compiled | none (no `cc`, OpenSSL or `bindgen` in the tree) |

`ps` counts processor time in hundredths of a second, so the two processor figures rest on a few
ticks each: read them as **"well under 0.1 % of one core"**, not as two different numbers.
These are a desktop processor's figures. A wall tablet's cores are several times slower; the
work is so small (copying about 400 KB a second, no decoding) that it stays far below one per
cent of a core, but that was **not measured on a tablet**.

**What "the ring" is here.** The simulated ring takes the newest frame received as its moment.
The frames showing 54 and 60 prove that the recording holds the camera's own seconds before that
moment; a real press adds the button's way to the Hub (a Shelly's event over the network) and
the camera's own delay, which the seconds before are there to cover. Not measured here.

**What else it showed about go2rtc** (`evidence/run-summary.txt`):
- Every listener was on loopback (`127.0.0.1:21984` and `127.0.0.1:28554`); the recorder had one
  socket, to `127.0.0.1:28554`.
- **go2rtc's RTSP server answers loopback clients without its password**: `ffprobe` with no
  credentials read the stream (`h264,1920,1080`). Its code says so (`internal/rtsp/rtsp.go`,
  "skip check auth for localhost"). On an Android tablet every app can reach loopback, so the
  Hub must keep go2rtc's RTSP server off (the design, section 2).
- **Its API, with `local_auth: true`, refused loopback without the password** (HTTP 401).
- **go2rtc can write an MP4 itself** (`/api/stream.mp4?src=…&duration=5`), but only from the
  request on, starting at the next keyframe: it returned 3.4 s of the 5 asked, and nothing
  before the request.

## The lock-down
`lockdown.sh` runs a second go2rtc as the Hub would (`evidence/lockdown.txt`, this Mac,
2026-12-01): `modules: [api, ws, rtsp, webrtc, mp4]`; no TCP API, the API only on a Unix
socket in a `0700` folder, `local_auth: true` with a password; `allow_paths` = `/api`,
`/api/webrtc`, `/api/ws`, `/api/frame.mp4`; RTSP server and SRTP off; no STUN server; the camera's
password in go2rtc's environment (`${CAMERA_PASSWORD}` in the file).

```text
== the Hub's go2rtc: its network listeners (TCP and UDP)
IPv4 TCP 127.0.0.1:8655 (LISTEN)
IPv4 UDP 127.0.0.1:8655
== its Unix sockets
unix g.sock
== the API without the password: /api -> 401
== with the password:
   /api -> 200
   /api/frame.mp4?src=d7f3 -> 200
   /api/webrtc?src=d7f3 -> 405      (exists: a GET is not an offer)
   /api/ws?src=d7f3 -> 400          (exists: not a WebSocket upgrade)
== paths outside allow_paths, with the password (404 = never registered):
   /api/config, /api/exit, /api/streams, /api/stream.mp4, /api/frame.jpeg, /api/restart,
   /onvif/device_service -> 404
== one frame of the camera through the socket, the RTSP server off: h264,640,360
== the camera's password is not in the configuration file (it came from the environment)
== the camera's password is not in go2rtc's log
```

The WebRTC port listens on loopback here; on the tablet the Hub binds it to the tablet's own
address on the home network (the design, section 2).

## For the Android wall tablet
```sh
NDK=~/Library/Android/sdk/ndk/<version>
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$NDK/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android24-clang
cargo build --release --target aarch64-linux-android
file target/aarch64-linux-android/release/doorbell-clip
# ELF 64-bit LSB pie executable, ARM aarch64, ... interpreter /system/bin/linker64
```
It compiles and links with the NDK the app already uses (NDK 30, API 24: the app's `minSdk`).
It was not run on a device or the emulator. In VESTA this code would be a module of the Hub's
own process (`vesta-hub`), not a separate program: nothing about it needs a helper process.

## What it does not show
- **A real camera.** go2rtc and ffmpeg stand in for one. Real cameras differ in keyframe
  interval (1 to 4 s or more; some change it with motion), in RTSP quirks (retina was written
  against cheap cameras, for Moonfire NVR) and in H.265 main streams (`shiguredo_mp4` writes
  `hvc1`/`hev1` and retina reads H.265; not tried here).
- **Sound.** Video only (design, section 3, "Sound").
- **A tablet.** No figures from a tablet's processor, storage or Wi-Fi; no Doze.
- **Protection at rest.** The clips are plain files in `run/` (`0700`); the design encrypts them.
- **B-frames.** The made-up camera sends none (`-bf 0`), as IP cameras usually do; the writer
  refuses a frame whose time does not grow rather than write wrong timings. A camera with
  B-frames needs composition offsets (the design, section 4).
- **Several cameras, long runs, a camera that drops the stream.** One camera, two minutes; the
  Hub must reconnect with back-off and say when a camera is gone.
- **A second ring extending a recording.** The code path exists (up to 2 minutes, index space
  reserved for it) but the run rings only twice, 40 s apart.
- **Interop with go2rtc's live view at the same time.** The recorder opens its own connection;
  how many a camera allows is in the design.
