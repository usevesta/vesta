# Proof, not for merging: go2rtc inside the Android app

This branch answers step 1 of the plan in [`docs/architecture/cameras.md`](../../docs/architecture/cameras.md)
("Spike: go2rtc inside the Android app"), on which the owner's decision **D2** depends: can the
wall tablet's app ship go2rtc as a helper program, start it from the home's foreground service
without root, keep it running, and lock it down so that no other app on the tablet reaches it?

It is a branch and a draft pull request only. It changes the app in four small, marked places
(below) behind a Cargo feature that nothing enables by default, plus this folder.

## The answer for D2
| Question | Answer on the emulator (Android 15, arm64) |
|---|---|
| Does a helper shipped as `lib*.so` start from `nativeLibraryDir`, without root? | **Yes**, once the app's libraries are extracted at install (`useLegacyPackaging = true`). With Android's default packaging the libraries stay inside the APK, the folder is empty, and there is nothing to start (shown). A copy in the app's own folder is refused: `Permission denied` (Android 10's W^X, shown) |
| Does it keep running under the home's foreground service? | **Yes**: 4 minutes with the panel off screen, the screen off and the tablet forced into deep Doze, the same process, playing the whole time. After an app update Android started the home from its service with nothing on screen, and go2rtc with it, within 4 s. It died with the app on a force-stop (no orphan) |
| Phantom-process trimming | **It can kill go2rtc, and did.** Android noticed VESTA's children about 4.5 minutes after they appeared and, with 41 of them, killed the 9 oldest; go2rtc was the oldest (SIGKILL). The spike's loop, which looks every 10 s, restarted it 11 s later. So: **the Hub must restart go2rtc, and must never run other children of its own** (they would make go2rtc the oldest of too many) |
| System-call filter, SELinux | **No kill by the system-call filter** in about 12 minutes, a 1080p stream included (no `SIGSYS` or seccomp line). **Two SELinux denials, both harmless**: an `ioctl` `0x5413` (`TIOCGWINSZ`) on its output pipe (its logger asking whether it writes to a terminal) and a read of `/proc/sys/net/core/somaxconn` (Go's network package sizing its listen queue); Go falls back on its own in both cases, and go2rtc worked throughout. Its Unix socket in the app's folder works |
| The official static release, or a build for Android? | **The official release runs as it is** (`go2rtc version 1.10.0 (e220416) linux/arm64`, statically linked, non-PIE). No build for Android is needed here; its cost was not measured (see [What it does not show](#what-it-does-not-show)) |
| Locked down as on the Mac? | **Yes.** Unix socket `0700` in a `0700` folder of the app's; no password: **401**; the four paths the Hub needs exist; `/api/config`, `/api/exit`, `/api/streams`, `/api/stream.mp4`, `/api/frame.jpeg`, `/api/restart`, the ONVIF server's path: **404**; the camera's password in neither the file nor the log; **nothing of go2rtc's on loopback**; its only network listener is the WebRTC port on the tablet's own address |
| Another app (`adb shell` as the stand-in) | Cannot list the app's folder, cannot connect to the socket, cannot read go2rtc's environment (where the camera's password is): **Permission denied** for each (and SELinux denied the shell too). Nothing answers on `127.0.0.1` at go2rtc's default ports 1984, 8554, 8443, 8555. The WebRTC port listens on one address only: on the emulator's other address it was refused ([what this does and does not prove](#what-adb-shell-proves-and-what-it-does-not)) |
| Size | go2rtc: **+8.05 MB to download** (compressed in the APK), **+19.3 MB installed** (extracted). Extraction applies to every library: the app's own Rust library (release, stripped: 28.3 MB) becomes about 11 MB compressed in the APK plus 28.3 MB extracted. Net for a release build: **the APK about 9 MB smaller than today, the installed app about 39 MB larger** (estimated from the release library's size; the APKs built here are debug builds) |
| Memory and processor while one made-up camera plays | go2rtc **17.5 MB** resident idle; **20.7 to 21.9 MB** resident (Pss up to 22.3 MB, peak 22.2 MB, 10 threads) relaying one 1080p, 15 fps, 3 Mbit/s camera to one viewer; **1.30 % of one core** (an emulated core on this Mac: a tablet's is slower) |

**For D2:** rule 3 as written can be built on Android: go2rtc as a `lib*.so` helper, started by the
Hub, locked to a private socket. The costs are the extraction of every library (installed size),
and a process Android may kill when there are too many children, which the Hub restarts. The fallback
("go2rtc's job done in Rust") is not needed now; [what it would have to cover](#if-it-had-not-worked-the-fallback)
stays written down in case real tablets behave differently.

## Where it lives
Branch `Edgarborras94/go2rtc-android-proof`. Marked `PROOF, NOT FOR MERGING` in each place:
- `apps/tauri/src-tauri/src/go2rtc_spike.rs` (new): the spike, Rust, no `unsafe`, std and the
  crate's existing dependencies only. When the home starts (from the panel or its service) it
  finds the app's native library folder (from `/proc/self/maps`; the product would get
  `ApplicationInfo.nativeLibraryDir` from `HomeService`), tries a copy in the app's folder (W^X),
  writes go2rtc's configuration as JSON (`0600`, in `no_backup/go2rtc`, `0700`; the camera's
  password only in go2rtc's environment), starts go2rtc, checks the socket, plays the camera through
  go2rtc's WebSocket stream (MSE, as the Hub would relay it to a phone away from home; the Hub
  speaks the WebSocket itself), logs go2rtc's memory every 10 s, restarts go2rtc when it exits, and
  on request starts 40 more children to cross the phantom-process limit. Every line it logs starts
  with `SPIKE` (go2rtc's own with `GO2RTC`).
- `apps/tauri/src-tauri/src/hub.rs` (+9 lines): starts the spike once when the home starts, behind
  `#[cfg(all(feature = "go2rtc-spike", target_os = "android"))]`.
- `apps/tauri/src-tauri/Cargo.toml` (+3 lines): the feature `go2rtc-spike = ["hub"]`.
- `apps/tauri/src-tauri/gen/android/app/build.gradle.kts` (+7 lines): `jniLibs.useLegacyPackaging`,
  on unless `VESTA_LEGACY_PACKAGING=false`. That file is Tauri's CLI output; the product needs this
  line somewhere that survives regeneration (see [Notes for the product](#notes-for-the-product)).
- `.gitignore` (+2 lines): go2rtc's binary in the panel plugin's `jniLibs` is never committed.
- This folder: the scripts, `evidence/`.

## Run it
Needs the Android SDK and NDK, a JDK 17 and the repository's usual build setup (README,
"Android"), an existing AVD (`vesta_tablet`), `ffmpeg` on the computer. From this folder:

```sh
./fetch-go2rtc.sh          # go2rtc's linux_arm64 release, digest checked, as libgo2rtc.so in the panel plugin
./camera.sh &              # the made-up camera on 127.0.0.1:28654 (the emulator reaches it as 10.0.2.2)
./build.sh extracted       # also: in-apk, without (for sizes); out: run/vesta-<variant>.apk
./emulator.sh              # the AVD, -read-only -no-window, console port 5584
ADB="$ANDROID_HOME/platform-tools/adb -s emulator-5584"
$ADB install -r run/vesta-extracted.apk
$ADB shell am start -n org.usevesta.app/.MainActivity
$ADB logcat -s RustStdoutStderr:V | grep -E 'SPIKE|GO2RTC'
./probe.sh                 # what adb shell can reach (run/probe.txt)
./background.sh 4          # screen off, Doze, 4 minutes (run/background.txt)
./lifecycle.sh service     # also: kill, phantoms, stop (run/lifecycle-<step>.txt)
$ADB emu kill
```
Or every check at once, about 15 minutes, the emulator shut down at the end and the outputs copied
into `evidence/`: `./build.sh extracted && ./build.sh in-apk && ./run-all.sh` (with `./camera.sh`
running).

The app's identifier is `org.usevesta.app` (the project's own domain, `usevesta.org`). The
evidence was recorded again after it changed (2026-12-01, with `main` merged in), so every log
here names it; an older build of VESTA under its former identifier, already on the AVD, was left
as it was. The scripts take `PKG=...` and the spike looks for its own library by name, not by
package. Install with `-r` only: nothing on the emulator is removed, and a
`-read-only` emulator keeps none of it.

## Results, with their evidence
Emulator `vesta_tablet`: Android 15 (API 35), `google_apis` arm64, 2 GB, SELinux enforcing,
phantom-process monitoring at Android's defaults (`settings_enable_monitor_phantom_procs` and
`max_phantom_processes` unset: on, 32). Debug builds of the app (debuggable), `org.usevesta.app`,
2026-12-01, all of it from one run of `run-all.sh` (19:41 to 19:53; a first run, before the
identifier changed, gave the same results).

**Starting it** (`evidence/spike-log.txt`):
```text
SPIKE native library folder: /data/app/~~…/org.usevesta.app-…/lib/arm64
SPIKE   libgo2rtc.so 19267744 bytes, mode 755
SPIKE W^X: a copy in the app's folder cannot start: Permission denied (os error 13)
SPIKE from the native library folder: go2rtc version 1.10.0 (e220416) linux/arm64 (exit exit status: 0)
GO2RTC … INF [api] listen addr=g.sock
GO2RTC … INF [webrtc] listen tcp addr=10.0.2.16:8555
GO2RTC … INF [webrtc] listen udp addr=10.0.2.16:8555
SPIKE folder /data/user/0/org.usevesta.app/no_backup/go2rtc mode 700; socket mode 700; config mode 600
SPIKE the camera's password in the configuration file: false
```
And with Android's default packaging (`build.sh in-apk`, `evidence/in-apk.txt`):
```text
SPIKE the app's libraries are mapped from /data/app/~~…/base.apk: not extracted; …/lib/arm64 exists: true
SPIKE native library folder: /data/app/~~…/lib/arm64
SPIKE failed: libgo2rtc.so is not in the native library folder
```
(the folder exists and is empty: the libraries are read straight from the APK).

**The lock-down, from inside the app** (`evidence/spike-log.txt`):
```text
SPIKE check no password: /api -> 401
SPIKE check with password: /api -> 200
SPIKE check with password: /api/webrtc?src=cam -> 405          (exists: a GET is not an offer)
SPIKE check with password: /api/ws?src=cam -> 400              (exists: not a WebSocket upgrade)
SPIKE check with password: /api/frame.mp4?src=cam -> 200 (85258 bytes, an MP4)
SPIKE check with password: /api/config, /api/exit, /api/streams, /api/stream.mp4,
      /api/frame.jpeg, /api/restart, /onvif/device_service -> 404
```

**From outside the app** (`adb shell`, `evidence/probe.txt`): the probe is `uid=2000(shell)`,
`context=u:r:shell:s0`; the app and go2rtc run as `u0_a208` in `untrusted_app` (go2rtc's parent is
the app's process). VESTA's listeners: `127.0.0.1:35131` (the Hub's own API, behind its session
token, as today), `10.0.2.16:8555` TCP and UDP (go2rtc's WebRTC), and UDP ports of the link and
multicast DNS; **none of go2rtc's on loopback**. `127.0.0.1:1984`, `8554`, `8443`, `8555`: refused.
The emulator has two addresses, `10.0.2.15` and `10.0.2.16`; go2rtc listens only on the one the Hub
gave it, and the probe's connection to `10.0.2.15:8555` was refused (a first run, aimed at
`10.0.2.16:8555`, got no answer to an HTTP request: the port speaks only WebRTC).
`ls` of the app's folder and of `no_backup/go2rtc`: Permission denied. `nc -U` to the socket:
Permission denied. `/proc/<go2rtc>/environ`: Permission denied (its `status` is readable: the shell
belongs to `readproc`; an app does not, and does not see other apps' processes at all).

**Running in the background** (`evidence/background.txt`, `evidence/spike-log.txt`): the panel off
screen (`HOME`), the screen off, `dumpsys deviceidle force-idle` (deep: `IDLE`), the battery
unplugged, for 4 minutes (19:42:18 to 19:46:18): go2rtc the same process (pid 3532) before and
after, no restart; the viewer at 2,999 to 3,087 kbit/s in each of the 24 ten-second windows. The
home is kept by its foreground service (`HomeService`, `evidence/lifecycle.txt`); Android counts
go2rtc as one of the app's phantom processes (`PhantomProcessRecord {… :libgo2rtc.so/u0a208}` in its
log below).

**Its lifecycle** (`evidence/lifecycle.txt`):
- `service`: `adb install -r` of the same APK (an app update) at 19:46:19; by 19:46:24 the app's new
  process ran the home with the launcher on screen and
  `org.usevesta.app/org.usevesta.panel.HomeService` running, and go2rtc with it. The old go2rtc died
  with the old process.
- `kill`: go2rtc killed as the app's own user (it exits with status 0 on `SIGTERM`); noticed within
  10 s, started again 2 s later, the viewer reconnected.
- `phantoms`: 40 more children (`/system/bin/sleep`) at 19:46:56; nothing until Android's next look
  at the app's processes, 4.5 minutes later; then (`evidence/phantoms-watch.txt`, Android's own
  log) at 19:51:28 it killed the 9 oldest of 41 with "Trimming phantom processes", **go2rtc
  included** (`Killing PhantomProcessRecord {… 4607:4504:libgo2rtc.so/u0a208}`, SIGKILL), and the
  spike started it again at 19:51:39. AOSP's code says why: phantoms are sorted by their parent's
  importance and, within one parent, the oldest go first (`PhantomProcessList.java`,
  `trimPhantomProcessesIfNecessary`, `android15-release`).
- `stop`: `am force-stop`: the app and go2rtc both gone.

**Size** (`evidence/apk-sizes.txt`; debug APKs, entry by entry, since Gradle's incremental packaging
leaves gaps in the file):

| `lib/arm64-v8a/` entry | Android's default (no go2rtc) | default, go2rtc inside | extracted at install |
|---|---|---|---|
| `libgo2rtc.so` (19,267,744 bytes) | — | stored 19.27 MB, **never extracted: cannot start** | **deflated 8.05 MB**, extracted 19.27 MB |
| `libvesta_app_lib.so` (debug: 522.7 MB with its symbols) | stored | stored | deflated 147.1 MB, extracted 522.7 MB |

For a **release** build the app's library is 28.3 MB stripped (45.0 MB as cargo leaves it; `gzip -9`
11.1 MB; measured on this branch before `main` was merged in, which grows it a little), so with extraction: the APK carries about 11 MB instead of 28.3 MB for it, plus go2rtc's
8 MB: about 9 MB smaller than today; installed, the APK plus 28.3 + 19.3 MB extracted: about
39 MB more than today. Estimated from these figures, not from a release APK (release signing is not
set up).

**Memory and processor** (`evidence/spike-log.txt`, `evidence/cpu.txt`): go2rtc idle with no
viewer: VmRSS 17,536 kB, Pss 17,872 kB, 8 threads (17,792 kB at its start under the service). With
the made-up camera (1920×1080, 15 fps, a keyframe every 2 s, 3 Mbit/s, from the computer through
`10.0.2.2`) relayed to one viewer: VmRSS 20.7 to 21.9 MB, Pss 21.0 to 22.3 MB, peak 22.2 MB,
10 threads, in 65 samples over 11 minutes (across the restarts above). Processor: 78 ticks of
1/100 s in 60 s, **1.30 % of one core**, on the emulator's virtual cores (this Mac's, through the
hypervisor): a tablet's cores are slower, not measured.

**SELinux and the system-call filter** (`evidence/spike-log.txt`, from Android's own log): no
`SIGSYS` and no seccomp line for any of go2rtc's processes. Two denials for go2rtc, logged at each
of its later starts (`untrusted_app` domain, `permissive=0`):
```text
avc: denied { ioctl } for path="pipe:[…]" ioctlcmd=0x5413 … tclass=fifo_file   (TIOCGWINSZ: is stdout a terminal?)
avc: denied { read } for name="somaxconn" … tcontext=u:object_r:proc_net:s0      (Go sizing its listen queue)
```
Both fail the way Go expects on Linux without them (not a terminal; the default listen queue), and
go2rtc served the socket, the WebRTC port and the stream regardless. The app's own process has
denials of its own from before this proof (network interfaces, `netlink`), unrelated to go2rtc.

## What adb shell proves, and what it does not
`adb shell` runs as the `shell` user in SELinux's `shell` domain, not as an installed app in
`untrusted_app`. **What it proves:** files and sockets in the app's private folder are closed to
another user (Unix permissions `0700`, and SELinux denied the shell as well); and what listens on
the tablet's loopback is what any app with the internet permission can reach, which is nothing of
go2rtc's. **What it does not prove:** the shell can do more than an app in some ways (read other
processes' `/proc/<pid>/status` through `readproc`, run `dumpsys`) and less in others; an actual
third-party app was not installed (the brief allows only VESTA's own). A real app sees less, not
more, of the first kind; for the second, the network test is the one that matters and is the same
for both.

## What it does not show
- **A real tablet.** An emulator on this Mac: no vendor kernel, no vendor seccomp policy, no 16 KB
  pages (go2rtc's segments are 64 KB-aligned, so it should load on 16 KB kernels; not tried).
- **WebRTC to the panel's WebView or to a phone.** The viewer was go2rtc's WebSocket stream, the
  away-from-home path; WebRTC media and its memory were not exercised.
- **A build of go2rtc for Android** and its cost: not needed, not tried. It would mean Go's toolchain
  and go2rtc's sources in VESTA's CI (the Syncthing app built its Go program with `-goos android`,
  cgo and the NDK's compiler); this proof cannot say how long it takes.
- **A release APK.** Debug builds only; the release figures above are estimates.
- **Other apps' phantom processes.** Only VESTA's; with another app's children counted too, those of
  less important parents would go first.
- **A real camera, two-way audio, several viewers.**

## Notes for the product
- **The packaging line** must live somewhere `tauri android init` will not drop: `gen/android` is
  CLI output that the repository commits and never hand-edits. Either the project keeps this one
  line and re-applies it after each regeneration (with a test that fails without it), or the app's
  Gradle setup gets it from a plugin. The setting applies to every library of the app.
- **`nativeLibraryDir`** comes from `ApplicationInfo` in `HomeService`, passed to the Hub with the
  data folder, not from `/proc/self/maps` as the spike does.
- **One child only.** The Hub never starts another program next to go2rtc; with phantoms killed
  oldest-first, any other child of VESTA's makes go2rtc the first to go.
- **Restart with back-off**, as the design says; the trimming kill is a `SIGKILL`, go2rtc's own exit
  on `SIGTERM` is status 0.
- **The WebRTC listener** binds the tablet's own address (here `10.0.2.16`, one of the emulator's two, not the `10.0.2.15` an
  emulator often has): the Hub must read it, not assume it, and rewrite the configuration when the
  network changes.

## If it had not worked: the fallback
D2's fallback, "go2rtc's job done in Rust inside the Hub", would have had to cover, for live video:
an RTSP client (retina: already the recorder's); a WebRTC answerer with host candidates and
DTLS-SRTP (`str0m`); H.264 passed through into RTP with the camera's parameters; one camera feeding
several viewers; waiting for the next keyframe for a new viewer (cameras ignore WebRTC's keyframe
requests); G.711 sound passed through (WebRTC carries PCMA/PCMU as they are) and the backchannel the
other way (retina sends it); a fragmented-MP4 stream for away from home (`shiguredo_mp4` writes
fMP4); and a snapshot from the camera's own address. About 3 to 4 weeks, as the design says. It is
not needed after this proof; it stays the answer if real tablets kill go2rtc too often or a future
Android closes the way it starts.
