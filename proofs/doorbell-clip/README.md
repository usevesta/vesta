# Proof, not for merging: a doorbell clip that starts before the ring

This folder answers the hardest part of [`docs/architecture/cameras.md`](../../docs/architecture/cameras.md)
(section 3, "Clips"): **can the Hub, in Rust, always hold a camera's last seconds and, on a ring,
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
  about 3 Mbit/s, served over RTSP on `127.0.0.1:8554` only. The picture burns in the seconds
  since the source started, so a frame says by itself when it was taken. The configuration is
  written by the script, as the Hub would write it: every listener on loopback, no STUN server
  (go2rtc's default is a public one), SRTP (HomeKit, on `:8443` by default) off, only the modules
  the proof needs, a random password per run in a `0600` file.
- **`doorbell-clip`** (`src/`), what the Hub would run: it connects with RTSP over TCP, keeps the
  camera's H.264 frames as they arrive (nothing decoded or encoded) and always holds **the last
  5 s plus at most one keyframe interval** (`src/preroll.rs`, with unit tests). On a simulated
  ring (at 60 s and at 100 s: what a `doorbell.pressed` event would start) it takes the frames
  from the last keyframe at least 5 s before the ring, and keeps recording until 10 s after it.
  The clip is written **as it goes**, on a thread of its own so the stream never waits for the
  disk (`src/clip.rs`): the held frames at once, then each frame as it arrives; space for the
  index is kept at the front, so the finished file starts with it ("fast start"); it is written
  to `ring-N.mp4.part`, flushed to the disk and renamed only when complete.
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
(git-ignored). `cargo test` runs the buffer's tests.

## What it showed (this Mac, 2026-12-01)
An Apple M5 Pro on macOS 27.2.1. Trimmed; the whole summary is in `evidence/run-summary.txt`.

```text
[  0.071] connected (RTSP over TCP, loopback); H.264 at 90000 Hz; holding the last 5 s
[ 10.072] waiting: 158 frames received; the buffer holds 6.47 s, 98 frames, 2.59 MB (peak 2.73 MB)
…
[ 60.002] RING 1 (simulated) at stream time 60.400 s; the buffer gives 97 frames from the keyframe at 54.000 s, 6.40 s before the ring
[ 69.987] ring 1 written: run/clips/ring-1.mp4 — stream time 54.000 s to 70.400 s, 16.40 s of video, 247 frames (9 keyframes), 6.25 MB, index at the front (fast start); the clip starts 6.40 s before the ring and ends 10.00 s after it; the writer's thread was busy 26.7 ms in all
[100.002] RING 2 (simulated) at stream time 100.400 s; the buffer gives 97 frames from the keyframe at 94.000 s, 6.40 s before the ring
[109.986] ring 2 written: run/clips/ring-2.mp4 — … 16.40 s of video, 247 frames (9 keyframes), 6.24 MB, … the writer's thread was busy 21.2 ms in all
[109.986] done: 2 clip(s); the buffer's peak was 2.74 MB in 105 frames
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
| Whole run (110 s, two clips) | 0.13 s of processor time |
| Resident memory, whole process | 9.7 MB waiting, **10.2 MB peak** |
| The buffer itself (5 s + one 2 s interval at 3 Mbit/s) | 2.74 MB peak, 105 frames |
| The writer's thread, per clip, all of its work | 21 to 27 ms |
| One clip (6.4 s before + 10 s after) | 6.24 to 6.25 MB |
| `doorbell-clip`, release, stripped: macOS arm64 / Android arm64 | 2.2 MB / 2.2 MB |
| `unsafe` in the proof's own code | none (`#![forbid(unsafe_code)]`); `shiguredo_mp4`: none; `retina`: 5 lines in 3 files |
| C code compiled | none (no `cc`, OpenSSL or `bindgen` in the tree) |

These are a desktop processor's figures. A wall tablet's cores are several times slower; the
work is so small (copying about 400 KB a second, no decoding) that it stays far below one per
cent of a core, but that was **not measured on a tablet**.

**What else it showed about go2rtc** (`evidence/run-summary.txt`):
- Every listener was on loopback (`127.0.0.1:1984` and `127.0.0.1:8554`); the recorder had one
  socket, to `127.0.0.1:8554`.
- **go2rtc's RTSP server answers loopback clients without its password**: `ffprobe` with no
  credentials read the stream (`h264,1920,1080`). Its code says so (`internal/rtsp/rtsp.go`,
  "skip check auth for localhost"). On an Android tablet every app can reach loopback, so the
  Hub must keep go2rtc's RTSP server off (design, section 1).
- **Its API, with `local_auth: true`, refused loopback without the password** (HTTP 401).
- **go2rtc can write an MP4 itself** (`/api/stream.mp4?src=…&duration=5`), but only from the
  request on, starting at the next keyframe: it returned 3.4 s of the 5 asked, and nothing
  before the request.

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
- **Several cameras, long runs, a camera that drops the stream.** One camera, two minutes; the
  Hub must reconnect with back-off and say when a camera is gone.
- **Interop with go2rtc's live view at the same time.** The recorder opens its own connection;
  how many a camera allows is in the design.
