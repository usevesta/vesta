# Cameras, the doorbell's video, and recordings kept for some days

Status: **design, waiting for the owner's decisions ([Decisions](#decisions-for-the-owner)).** Nothing a household can use exists, and nothing in `main` changes but this document and a line in the roadmap. The hardest part, a recording that starts before the ring, written by the Hub in Rust without re-encoding, is proved on a branch ([the proof](#the-proof), draft pull request #70, not for merging). Statements about someone else's product or about the law say where they were verified on 2026-12-01 ([Sources](#sources-what-was-verified-and-where)); what could not be verified is [listed apart](#not-verified). **Nothing here is legal advice** ([section 6](#6-privacy-and-the-law)).

## Why
The owner: "the doorbell's calls must be able to record video, kept for X days, like Tesla's Sentry". VESTA began with a doorbell: a father who could not see who was calling. A car with Sentry has the moment on video when something happens around it, the notice leads straight to it, and it is still there days later. VESTA should be that for a home's front door: someone rings, the panel and the phones show who it is, live; the home keeps a short recording that starts a few seconds before the ring; the notice opens it; it is still there three days later, and then it is gone.

## What is already decided
Not reopened here.
- **Rule 3 (`AGENTS.md`)**: every camera and doorbell stream becomes WebRTC (with two-way audio) through an embedded `go2rtc` on the Hub; its API binds to `127.0.0.1` only (`config.rs` refuses anything else); the Hub proxies the signalling; media flows peer to peer; with no direct path, a lower-quality stream goes through the tunnel. No RTSP in the WebView.
- **Rule 1**: no brand reaches the Hub or the screens. A camera is an endpoint with the capability `camera` (features `two_way_audio`, `snapshot`; state `stream_available`), a doorbell an endpoint with `doorbell` (event `doorbell.pressed`) ([`capabilities.md`](capabilities.md), endpoint types `camera` and `doorbell`). Both exist in `vesta-core` today; no driver reports them except the simulator.
- **Rule 7**: when VESTA fails, the doorbell still rings and the door still opens with a key. A recording is an addition, never the way the house is told.
- **Rule 8**: device secrets never reach the API, logs or the WebView; cryptography in Rust; roles Admin, Member, Guest; sensitive commands need a role and a confirmation.
- **The panel's doorbell overlay** exists (`dashboard.json`: `doorbell_overlay` with `doorbell_target`, `camera_target`, `open_target`, `auto_dismiss_sec`), and a phone with VESTA on screen already shows a ring ([`notifications.md`](notifications.md), "Why now"). Push notifications with the app closed are designed in [`notifications.md`](notifications.md) (waiting for the owner); a ring is told to "everyone who lives there and guests, each phone's choice".
- **The Hub runs inside the Android app on the wall tablet** in a foreground service with a partial wake lock and a high-performance Wi-Fi lock ([`android-hub.md`](android-hub.md)), on a headless Linux box, and on macOS in development; iOS is a client only (rule 4).
- **The Hub's secrets on Android** are to move into `noBackupFilesDir`, sealed by the Keystore, out of backups ([`matter.md`](matter.md), plan step 0). The recordings' key needs the same ([section 4](#where-they-live-and-what-protects-them)).

## The design in one paragraph
A camera is any inexpensive camera that speaks **RTSP and ONVIF**, set up without a cloud account; the ring comes either from a doorbell with an open local interface or, cheapest, from **the household's existing wired doorbell with a Shelly input** wired beside the bell, so the bell keeps ringing on its own. **Live video** is rule 3 as written: the Hub runs `go2rtc` (MIT) as a helper process on every topology (on the Android tablet as a `lib*.so` extracted at install and started from the app's native library folder), configures it itself, locks it to a private Unix socket with a password because **every app on a tablet can reach loopback**, keeps its RTSP server off (it answers loopback without its password: shown in [the proof](#the-proof)) and lets the panel and phones at home reach it with WebRTC; away from home the picture travels **inside the link**, not through any STUN or TURN server. **Recordings are the Hub's own work, in Rust, in its own process**: it always holds the camera's last seconds in memory (measured: 0.08 % of one core and 10 MB on this Mac, 2.7 MB of video), and on a ring writes an ordinary MP4 of 5 s before to 20 s after, byte for byte as the camera sent it, encrypted at rest with a key the Keystore seals, kept 7 days by default and never more than 30, oldest deleted first when the space set aside is full. Recording is **off until an admin turns it on** after the panel has said what it means; it never records sound by default; recordings are watched by admins (and members if an admin allows it), never by guests, and on the panel only behind the settings PIN except the ring that just happened.

## 1. What the household does
In the glossary's words (rule 9): nothing says RTSP, ONVIF, stream, codec, go2rtc, WebRTC, clip, server, port or IP. The thing is a **camera**, a **doorbell**, a **recording** ("grabación"), **live** ("en directo"). The sentences are in [The screens still to build](#the-screens-still-to-build); this is the story.

### Adding a camera
1. The installer puts up an inexpensive camera that sees the front door and sets it up with its maker's own page or local app (a password of its own; no cloud account needed for the recommended ones, [section 3](#the-eye-an-ordinary-camera)).
2. On the panel: **"Add something"**, **"A camera"**. The panel looks for cameras on the home network and lists what it finds by the name the camera gives itself; the household picks one and types the camera's password once. It never sees it again.
3. The panel shows the picture, asks for a name and a room, and then, on its own screen, **says what a camera at a door means** ([section 6](#what-vesta-tells-the-household-and-when)): point it at your own door; the street and your neighbours should stay out of it; watching it at any time or recording it brings duties under the law, such as a sign. Recording stays off.
4. If the home has a doorbell, the panel asks **"Which doorbell is at this door?"** and links them (the overlay's `camera_target`, and the recording rule below).

### Turning recording on
An admin, in the camera's settings: **"Record when someone rings"**. Before the switch moves, one screen in plain words: what is recorded (a few seconds before the ring and some seconds after, no sound), for how long it is kept (7 days, changeable from 1 to 30), who can watch (admins; members only if allowed), that a sign is needed, and that the household is responsible for the recordings. "Turn on" asks for the settings PIN on the panel (on an admin's phone, its own confirmation).

### Someone rings
- **The bell rings in the house**, as always, with or without VESTA (rule 7).
- **The panel** wakes and shows the overlay with **live video** and the buttons it has today (open the door when there is one). The ring's still picture is there within a second; the recording starts with the 5 s before the ring.
- **Phones with VESTA on screen** show the ring at once (built today) and offer "See live". **Phones with VESTA closed** get the push notification of [`notifications.md`](notifications.md) ("Someone is at the door of {{home}}"), with no picture in it; tapping it opens VESTA on the ring.
- **The notice** of that ring, on the panel's side column and on phones, carries the still, "Recording…" while it records, then **"Watch"** ([section 5](#5-the-notice)).
- **At home** the phone's live picture is direct over the home Wi-Fi; **away** it comes inside the link, smaller when the link goes through a relay ([section 2](#a-phone-away-from-home)).
- **Talking** to the person at the door works from the panel and from phones at home when the camera has a speaker that VESTA can use ([section 2](#two-way-audio)).

### Days later
"**What happened at the door**" lists the rings of the last days, newest first, each with its still, time and length. An admin (or a member, if allowed) opens one and watches it; can **keep** it (not deleted with the others, for reporting something), **save it to this phone** or **share** it, and **delete** it or all of them. On the panel the list is behind the settings PIN. After the days chosen, recordings disappear on their own.

### When VESTA is down
The bell rings, the door opens with a key, the camera keeps doing whatever it does on its own (its own app, its own memory card if it has one). VESTA records nothing while it is down and says so afterwards in the list ("VESTA wasn't running between 03:10 and 07:45").

## 2. Live video, as rule 3 fixes it
### go2rtc
[go2rtc](https://github.com/AlexxIT/go2rtc) is a single Go program that takes camera streams (RTSP, ONVIF, many vendors' own protocols) and serves them to browsers as WebRTC, MSE (fragmented MP4 over WebSocket), HLS and MP4, **without transcoding**, with two-way audio for the sources that support it. Facts from its repository at tag `v1.10.0` (released 2026-11-29):
- **Licence: MIT.** Fine to ship inside an Apache-2.0 app, with its notice.
- **Releases** for Linux (amd64, arm64, arm, armv6, 386, mipsel, riscv64), macOS (amd64, arm64), Windows and FreeBSD; **none for Android**. The `linux_arm64` archive holds a statically linked, non-PIE ELF of 19.3 MB (7.3 MB compressed), with 64 KB-aligned segments; the bare `go2rtc_linux_arm64` asset (5.1 MB) is the same packed with UPX. Measured here.
- **It is used** by Home Assistant (2024.11+) and Frigate, which is a reasonable sign of maintenance (14,776 stars, pushed the day this was written).

### Its security model, and why the Hub must lock it down
go2rtc trusts its own machine. In its words: "go2rtc passes requests from localhost and Unix sockets without HTTP authorization, even if you have it configured" (API module), and for RTSP: "Password protection is always disabled for localhost calls". Its code agrees (`internal/api/api.go`, `isLoopback`, where a Unix socket counts as local; `internal/rtsp/rtsp.go`, "skip check auth for localhost"). [The proof](#the-proof) showed it: with a password set, `ffprobe` read the stream from `127.0.0.1:8554` **without** it.

That is fine on a server where nobody else runs code. **On an Android tablet every installed app can connect to `127.0.0.1`** (the reason the Hub's own API already needs a per-session token, rule 2). An open go2rtc API would let any app list the cameras (its `/api/streams` shows each source's URL, password included when it is in the URL), watch them, make go2rtc connect anywhere, and read or rewrite its configuration (`/api/config`). So the Hub writes this configuration, and nothing else, every time it starts go2rtc ([checked on this Mac](#the-proof), "The lock-down"):

```yaml
app:
  modules: [api, rtsp, webrtc, mp4]     # only what VESTA uses: no exec, no ffmpeg, no homekit
api:
  listen: ""                            # no TCP listener at all
  unix_listen: "<private dir>/g.sock"   # in a 0700 folder of the Hub's own
  local_auth: true                      # the password even for local callers
  username: hub
  password: "<random, new at every start>"
  allow_paths: [/api, /api/webrtc, /api/ws, /api/frame.mp4]   # every other path is never registered
rtsp:
  listen: ""                            # RTSP server off: it trusts loopback; the client still works
srtp:
  listen: ""                            # HomeKit's listener, on :8443 by default
webrtc:
  listen: ":8555"                       # media only (DTLS-SRTP), the home network
  ice_servers: []                       # go2rtc's default is a public STUN server
  filters: { candidates: [<the tablet's own address on the home network>] }
streams:
  <opaque id>: rtsp://<user>:<password>@<camera>/<path>#backchannel=0
```

`allow_paths` is exact: a path not listed is never registered (`internal/api/api.go`, `HandleFunc`), which also removes `/api/config` and `/api/exit`. The paths go2rtc serves **without** the API's password (`HandleFuncNoAuth`) belong to its ONVIF server module, which is not loaded. Checked with go2rtc 1.10.0 on this Mac: on the Unix socket, no password gives **401**, the password gives 200, `/api/config` (not in `allow_paths`) gives **404**, and the RTSP client still pulls a camera with the RTSP server off (a one-frame MP4 came through the socket). A Unix socket's path must be short (104 bytes on macOS, 108 on Linux): the Hub keeps it short and fails loudly otherwise.

The camera's password is in that file and in go2rtc's memory, nowhere else outside the Hub: the file is `0600` in a `0700` folder of the Hub's (on Android under `noBackupFilesDir`), rewritten at each start, and deleted when go2rtc stops. go2rtc's own output goes to the Hub's log with anything shaped like `scheme://user:password@` replaced. Stream names are opaque ids, never a brand or an address (rule 1).

### On each topology
**A headless Linux box.** go2rtc ships next to `vesta-hubd` in the package or image (the `linux_*` release for the box's architecture, its SHA-256 checked at build time), runs as the Hub's own user, its configuration and socket in the Hub's data folder. Nothing else differs.

**macOS (development).** A script downloads the `darwin` release into a git-ignored folder (`.gitignore` already reserves `apps/tauri/binaries/` for it) after checking the digest GitHub publishes for the asset, as [the proof's](#the-proof) `run.sh` does. `vesta-hubd --dev` runs a made-up camera through it ([section 8](#8-without-hardware)).

**The Android wall tablet, without root.** An Android app may not run a program it wrote to its own storage: since Android 10, "Untrusted apps that target Android 10 cannot invoke `execve()` directly on files within the app's home directory" and "Apps should load only the binary code that's embedded within an app's APK file" (Android 10 behaviour changes). The way an app ships and starts a helper program is therefore:
1. Put the program in the APK as a native library: `lib/arm64-v8a/libgo2rtc.so` (the name must look like a library; whether the installer extracts other names was not established).
2. Have the installer extract it: `packaging { jniLibs { useLegacyPackaging = true } }` in the app's Gradle file ("Whether to use the legacy convention of compressing all .so files in the APK. If null, .so files will be uncompressed and page-aligned when minSdk >= 23", AGP's `JniLibsPackaging`); without it, libraries stay inside the APK and there is no file to start. The setting applies to every library of the app, so all of them are then compressed in the APK and extracted at install.
3. Start it from `ApplicationInfo.nativeLibraryDir` (a folder the system installed, not the app's home), from the Hub's process: `HomeService` already starts the Hub with a folder (`NativeHome.start(dataDir)`); it passes `nativeLibraryDir` too, and the Hub's go2rtc supervisor (Rust, `std::process::Command`) starts the program.

This is what the Syncthing app for Android did for years with its Go program (`useLegacyPackaging = true`, "Otherwise libsyncthing.so doesn't appear where it should in installs", in `app/build.gradle.kts`; the original repository is archived since December 2024, a maintained fork keeps the same setting). The roadmap's risks table already says "ship as `lib*.so` in `jniLibs`".

What can still go wrong on Android, plainly:
- **Phantom processes.** Since Android 12 the system counts processes that apps fork ("phantom processes") and **kills the surplus beyond a system-wide limit, in the order of their parent's priority** (AOSP `PhantomProcessList.java`). The Hub's process holds a foreground service, so its go2rtc is among the last to go, but it is not exempt. The Hub restarts go2rtc with a back-off when it dies, the panel says "Reconnecting…", and **recordings never depend on it** (they are written by the Hub's own process, [section 4](#who-writes-it)). The limit's value and any CPU-based killing were not confirmed ([Not verified](#not-verified)).
- **A static, non-PIE Go program on Android.** Android's dynamic linker refuses non-PIE executables; a statically linked program does not go through it. Whether go2rtc's `linux_arm64` release runs as it is, or must be built from its source for `android/arm64` (as PIE, with Go's own toolchain, at a pinned tag, in VESTA's CI), is the first thing the spike checks. The UPX-packed asset is never used: a program that unpacks itself into executable memory is the kind of thing Android's policies forbid.
- **No name lookups.** A Go program built for Linux looks names up through `/etc/resolv.conf`, which Android does not have. VESTA gives go2rtc cameras by address only and no STUN server, so it never needs to look a name up.
- **Size.** About 7 MB more to download and about 19 MB more installed (from the release archive; not measured in an APK). Android's 16 KB page-size rules concern `.so` libraries' segments; go2rtc's are 64 KB-aligned.

**Verdict.** Rule 3's shape **can be built as written on Android**, on documented mechanisms with a long-lived precedent; it is not proven on a device here (the emulator may only run `com.usevesta.app`, and building an APK with go2rtc means touching `apps/tauri`, which the interface's redesign has open). The plan's first step is that spike ([section 9](#9-the-plan), step 1). **If it fails** (a future Android forbids it, or phantom-process kills make it unusable on real tablets), the alternative on Android only is to do go2rtc's job inside the Hub's own process in Rust: `retina` for RTSP (already the recorder's), [`str0m`](https://github.com/algesten/str0m) (MIT or Apache-2.0, a WebRTC library with no I/O of its own) for WebRTC, H.264 passed through as go2rtc does, and retina's ONVIF backchannel for talking. That changes rule 3's letter ("the embedded `go2rtc` binary"), not its shape; about 3 to 4 weeks; listed as [D2](#decisions-for-the-owner)'s fallback, not proposed now.

### Its life inside `vesta-hub`
A supervisor in `vesta-hub` (behind `--features hub`, like everything here):
- **Starts go2rtc** when the home has its first camera, and at each Hub start after that (so live video opens fast); **stops it** when the last camera is removed and when the Hub stops (the process is the Hub's child: on Android it dies with the app; on Linux the Hub kills its process group).
- **Writes the configuration** above from the cameras the drivers report ([section 3](#the-drivers)), with a fresh API password, then starts the program, then waits for `GET /api` on the socket to answer.
- **Restarts it** with a back-off (1 s doubling to 1 min) when it exits, and reports the cameras' `stream_available` as false meanwhile; after a camera is added or removed it restarts go2rtc with the new configuration (a second of no live video; recordings unaffected).
- **Checks the program** before starting it: the version the Hub was built for (`go2rtc --version` prints "go2rtc version 1.10.0 …"), and on Linux and macOS the SHA-256 recorded at build time.

### The panel on the tablet itself
The panel's WebView asks the Hub (its own local API, with the session token) for the camera's picture; the Hub forwards the WebRTC offer to go2rtc's `/api/webrtc` on the socket and returns the answer (rule 3: the Hub proxies the signalling). The media goes between the WebView and go2rtc on the tablet's own address. Nothing leaves the tablet.

### A phone at home
The same signalling, through the link's local proxy as every request today (rule 2). go2rtc's answer offers only the tablet's address on the home network (`filters.candidates`), so the media goes straight over the home Wi-Fi from the tablet to the phone, encrypted by WebRTC (DTLS-SRTP), with no server anywhere.

### A phone away from home
The phone cannot reach the tablet's home address, and WebRTC's usual answers both need a server outside the home: a STUN server to learn public addresses (go2rtc's default is a public one; it fails behind the carrier-grade NAT that `away-from-home.md` already worries about) and a TURN server to relay. VESTA already has a path to the home: **the link**, direct when iroh could open one, through a relay when not. So away, **the picture travels inside the link**:
- **First (recommended):** the phone's WebView opens go2rtc's MSE stream (fragmented MP4 over a WebSocket, `/api/ws`) **through the link's local proxy**, as it opens the Hub's own WebSocket today. No new port, no ICE, no server. When the link is direct, it is peer to peer and the main picture; when the link goes through a relay (plan B, rate-limited by amounts n0 does not publish), the Hub serves the camera's **smaller picture** (its second stream, which every ONVIF camera offers), which is rule 3's "lower-quality stream through the tunnel". About a second of delay instead of WebRTC's fraction; iPhones need iOS 17.1 or later for MSE (go2rtc's codec table; older ones get HLS, which go2rtc also serves); no talking.
- **Later:** WebRTC **inside** the link, for talking from away: the phone's proxy listens on a loopback TCP port and forwards to go2rtc's WebRTC TCP port through an iroh stream, and the Hub adds that loopback address as a candidate in the answer it relays. Media stays WebRTC end to end, inside the link. Whether WebViews accept a loopback candidate needs a spike ([Not verified](#not-verified)).
- **Never by default:** a public STUN server, or a TURN server of the project's. A household may later configure its own (rule: optional external services only).

This reads rule 3's "media flows peer-to-peer over WebRTC" as "over WebRTC at home, inside the link away, peer to peer whenever the link is". [D3](#decisions-for-the-owner) asks the owner to confirm, and `pairing.md`'s open question ("Remote video when no direct path exists") is answered by it.

### Two-way audio
go2rtc sends the microphone's sound to the camera's speaker over WebRTC for the sources it supports (its README: RTSP cameras with the ONVIF backchannel, DoorBird, Hikvision ISAPI, Tapo and others); for ONVIF cameras, "A camera is considered to support two-way audio if it supports the ONVIF Profile T protocol … But in reality, this isn't always the case". So:
- the driver reports `two_way_audio: true` only for a camera that offered a backchannel when asked (ONVIF Streaming Specification, 5.3: the `Require: www.onvif.org/ver20/backchannel` header, answered with an extra `sendonly` audio section, or `551 Option not supported`);
- the "Talk" button exists only then; on the panel it uses the tablet's microphone (Android's microphone permission, asked once, explained first); on phones at home, the phone's;
- **only live video asks for the backchannel**, never the recorder: go2rtc warns that some doorbells lose their call button while a backchannel is open ("with an active stream, you won't have a working call button", about one doorbell maker), so the recorder connects with `#backchannel=0`'s equivalent (retina's default);
- the cheapest pack ([section 3](#3-which-cameras-and-doorbells)) may have no camera speaker at all: then the household talks through the door, as today.

## 3. Which cameras and doorbells
Cheapest and most universal first, in keeping with the owner's goal of inexpensive packs. A doorbell is two things: **the eye** (a camera) and **the press** (knowing someone rang). They need not be one device.

### The eye: an ordinary camera
**Any camera that speaks RTSP and ONVIF**, with:
- **ONVIF Profile S or T.** ONVIF's own pages: Profile S is "for basic video streaming" ("Profile deprecation in process; last date of product conformance submissions is March 31, 2027"); Profile T adds H.264/H.265, "Motion alarm and tampering events", "Bi-directional audio" (optional for devices) and a **JPEG snapshot, mandatory** ("Device shall provide a JPEG snapshot URI in response to the GetSnapshotUri operation", Profile T 7.19). ONVIF gives VESTA what a household must never type: the stream's address (`GetStreamUri`), the snapshot's address, the second, smaller stream, and later motion events.
- **An H.264 main stream.** Many cameras send H.265 by default. Browsers play H.264 everywhere; H.265 in WebRTC needs Chrome 136+ or Safari 18+ (go2rtc's table), and Firefox not at all. The driver reports what the camera sends; the panel's camera screen says "Set this camera to H.264 in its own settings" when it is H.265 (later VESTA can set it through ONVIF, `SetVideoEncoderConfiguration`).
- **Set up without a cloud account** (the project's rule: no third-party accounts for end users). Some popular cameras need their maker's app and account even to turn RTSP on; go2rtc's notes for one brand say to use "the cloud password, this is not the RTSP password". Which models can be set up from their own web page or a local app without an account was **not verified** for any brand here; it is the first thing to check before a model goes into a pack.
- **A wired connection where possible** (PoE): a door camera on Wi-Fi competes with the tablet for the same air all day ([section 4](#the-seconds-before-the-ring)).
- **A speaker** if the household wants to talk from the panel ([two-way audio](#two-way-audio)).

Reolink: go2rtc says "Reolink users may want NOT to use RTSP protocol at all, some camera models have a very awful, unusable stream implementation", and the roadmap already rules out Reolink doorbells for talking. Not recommended until a model is tried.

### The press
**(a) The household's existing wired doorbell, with a Shelly input. Cheapest, and the best for rule 7.**
- A Shelly with inputs (the Plus i4 and the i4 Gen3, each also sold as a DC version, "a four inputs device" in Shelly's API documentation; or the Plus Uni, whose inputs it documents as "0-15VDC (default)" or "0-30VDC") is wired **beside the bell**, so the input sees the bell's own voltage while the button is pressed. **The bell keeps ringing exactly as before, with or without the Shelly, with or without VESTA.** It is never wired in series with the bell. Which device and how to wire it for a given bell (230 V AC, or a 8 to 12 V transformer) is the installer's job on site; Shelly's wiring diagrams and voltage ranges were not read here ([Not verified](#not-verified)).
- The input is set to `button`; Shelly then sends `NotifyEvent` with `btn_down`, `btn_up`, `single_push`, `double_push`, `triple_push`, `long_push` over the device's WebSocket ("Instances of the Input component can send notifications for the following events", Input component; at most "80 notifications for a period of 60 seconds").
- **What the Shelly driver does today:** it holds that WebSocket (`push.rs`) but reads only status; "`NotifyEvent` is about inputs and settings and is not used here", and inputs are "out of scope" (its README). So the brief's "the Shelly driver already knows how to hear" is half true: the channel is there, the input is not. Adding it is small ([section 9](#9-the-plan), step 6): the driver reports an input whose installer-set role is `doorbell` as an endpoint of type `doorbell` with the `doorbell` capability, and turns `btn_down` (the earliest) into `doorbell.pressed`. The role is a driver setting like a meter's `role`, which the installer sets ("where a clamp sits is the installer's to say", the Shelly README), because a button input cannot know it is a doorbell. `Input.Trigger` ("Emit input events on demand without actual change on the physical inputs", Plus i4 and i4 Gen3) lets the panel offer "Ring it once to test" without touching the bell.
- A finger held on the button is one ring: the driver passes on at most one press per second, and [`notifications.md`](notifications.md) already caps a ring's push at one per 30 s per phone.

**(b) A doorbell with an open local interface.** One device that is both the eye and the press, with a published local API:
- **DoorBird** publishes a "LAN-2-LAN API" (revision 0.36, November 2023): `monitor.cgi?ring=doorbell,motionsensor` "Returns the state of motionsensor and doorbell as a continuous multipart stream" ("up to 8 concurrent Streams"), events also as UDP broadcasts, RTSP at `/mpeg/media.amp`, and two-way audio (`audio-transmit.cgi`), which go2rtc supports ("supports Doorbird devices including MJPEG stream, audio stream as well as two-way audio"). Expensive, but documented: a candidate for a premium pack.
- **Dahua and Amcrest video doorbells**: go2rtc documents their two-way audio over RTSP with the backchannel and its quirks; their local event for a press was not verified.
- **Hikvision video intercoms**: go2rtc's `isapi` source does their two-way audio; their call event was not verified.
- **ONVIF has no standard doorbell event** in what was read (Profile T lists motion and tampering); each doorbell's press is its maker's own, so each is a driver of its own.

**(c) Flats with a building intercom.** Many households in Spain live in flats whose door is a building intercom (a handset in the hall, often on a bus of the intercom's maker). Wiring into it is the building's business, and a camera at a flat's door sees a shared landing ([section 6](#6-privacy-and-the-law)). Out of scope for now; the panel says so plainly when a household asks.

**Recommendation:** (a) for the first pack: a camera from the list's criteria plus a Shelly input on the existing bell, both inexpensive, both with drivers VESTA has or will have, and the home's bell untouched. (b) later, one driver per maker, DoorBird first.

### The drivers
Under rule 1, and the workspace's rule that drivers depend on no other driver:
- **`crates/drivers/vesta-driver-onvif`** (new): finds cameras on the home network (ONVIF's WS-Discovery), asks each for its profiles, stream and snapshot addresses (`GetProfiles`, `GetStreamUri`, `GetSnapshotUri`), whether it has audio outputs, and later subscribes to motion events (`tns1:VideoSource/MotionAlarm`, Profile T). It reports one endpoint of type `camera` with the capability `camera` (`snapshot: true` when there is a snapshot address, `two_way_audio` as above, `stream_available` while the camera answers). Tests with recorded SOAP answers as fixtures (`AGENTS.md`: mocked payloads).
- **The camera's password is a device secret**: kept in the driver's configuration like the Shelly driver's `Password` ("A secret: it is never" shown), never in the API, logs, driver state (`DriverState` refuses fields named like secrets) or the WebView.
- **What the Hub needs from a camera driver, brand-free:** a new, Hub-internal answer, "how do I get this camera's media": the main stream's and the small stream's RTSP addresses with their credentials, the snapshot's address, and whether a backchannel exists. It never leaves the Hub and is never serialised into an API type. Today `DeviceDriver` has no such method; adding one optional method is [step 2](#9-the-plan).
- **`vesta-driver-shelly`**: inputs with the role `doorbell` ([above](#the-press)).
- **Later: `vesta-driver-doorbird`**, one endpoint of type `doorbell` with `doorbell` and `camera`.
- **The doorbell and its camera are linked by the household, not by a brand**: a recording rule names the doorbell's endpoint and the camera's ([section 4](#what-starts-one)).

## 4. Recordings
### What starts one
A **rule**, kept in `config.json` (the household never sees it as JSON; the panel writes it):

```json
"recordings": {
  "rules": [
    { "when": { "event": "doorbell.pressed", "target": "front_door_bell/main" },
      "cameras": ["front_door_camera/main"] }
  ],
  "before_s": 5, "after_s": 20, "keep_days": 7, "sound": false,
  "watch": "admins", "space_mb": 2048
}
```

- **Built first: a ring** (`doorbell.pressed`), the only trigger the owner asked for.
- **Designed for, not built:** a door opening (`contact` becoming open) or movement (`occupancy.detected`, which an ONVIF camera's motion alarm can feed), each with an optional condition `only_when: "nobody_home"`. "Nobody home" needs something VESTA does not have yet (an "Away" switch on the panel, or every member's phone away from home, which the link knows and which is itself sensitive), so it waits for its own decision. Movement recordings are also where the law bites hardest ([section 6](#6-privacy-and-the-law)): a camera at a door sees passers-by all day.
- **A second ring during a recording extends it** (to 20 s after the last ring), up to **2 minutes** in all; a finger held on the button is one ring.
- A camera that is not answering at the ring records nothing, and the ring's notice says so.

### The seconds before the ring
A player can only start a video at a keyframe, and a recording must start before the ring, so the Hub **always holds the camera's last seconds in memory** while recording is on: every frame from the last keyframe at least `before_s` old (`proofs/doorbell-clip/src/preroll.rs`). What it holds is `before_s` plus at most one keyframe interval (cameras send one every 1 to 4 s; some stretch it when nothing moves).

**What it costs, measured** ([the proof](#the-proof); a 1080p camera at 3 Mbit/s, a keyframe every 2 s, this Mac):

| | |
|---|---|
| Memory for the 5 s plus one interval | **2.7 MB** of video; the whole recorder 10 MB resident |
| Processor while waiting | **0.08 % of one core** (receiving and keeping frames; nothing is decoded) |
| Processor around a ring | 0.17 % of one core; the file's writing took 21 to 27 ms in all |

A modest tablet's cores are several times slower than this Mac's; even ten times would stay near one per cent of one core. Not measured on a tablet.

**What it really costs** is elsewhere:
- **The stream never stops.** At 3 Mbit/s that is about 32 GB a day over the home network (never the internet). Wired cameras cross the home's Wi-Fi only once, to the tablet; a Wi-Fi camera twice. The tablet's Wi-Fi never rests (the Hub already holds a Wi-Fi lock).
- **A connection of the camera's.** The recorder keeps one RTSP session open; live video opens another while someone watches. Cameras limit how many they accept; how many was not verified for any model. When a camera allows only one, the recorder reads from go2rtc instead (its fragmented MP4 over the socket), at the cost of recordings depending on go2rtc.
- **Only while recording is on.** With recording off, nothing is held and the camera is only asked for video when someone watches.

**Without the seconds before** (the alternative), the Hub would connect at the ring and the recording would begin 1 to 3 s **after** it (connecting, then waiting for a keyframe): the person may already be at the door, or gone. [D5](#decisions-for-the-owner).

### How long
**5 s before and 20 s after** by default, **2 minutes at most** with repeated rings ([D6](#decisions-for-the-owner)). At 3 Mbit/s a 25-second recording is about 10 MB; the proof's 16.4 s were 6.2 MB.

### The format, without transcoding
An **ordinary MP4** (ISO base media), the camera's **H.264 frames byte for byte**: the tablet decodes and encodes nothing. Written **as it goes** (the frames before the ring at once, each new frame as it arrives), with **the index at the front** ("fast start", so a phone can start playing before it has all of it), to a `.part` file renamed only when complete, so a crash never leaves a half recording that looks whole. All shown in [the proof](#the-proof): `ffprobe`, a full `ffmpeg` decode and Apple's AVFoundation accept the files. H.265 cameras: the same writer writes `hvc1`; but many browsers will not play it, hence the H.264 advice above.

### Who writes it
Compared from their repositories on 2026-12-01:

| | go2rtc itself | A helper: ffmpeg | Pure Rust: an RTSP client and an MP4 writer |
|---|---|---|---|
| What | `/api/stream.mp4?src=…&duration=N` | `ffmpeg -i rtsp://… -c copy` (stream copy) | [`retina`](https://github.com/scottlamb/retina) 0.4.22 (RTSP, H.264/H.265 depacketizing, ONVIF backchannel; Moonfire NVR's) + [`shiguredo_mp4`](https://github.com/shiguredo/mp4-rs) 2026.5.0 (MP4 and fragmented MP4, no dependencies, no `unsafe`, no I/O of its own) |
| Seconds before the ring | **No**: "Record from service call to the future"; in the proof it returned 3.4 s of 5 asked, from the next keyframe | Only by writing to disk all the time (its segment muxer, a ring of files): the tablet's storage written all day | **Yes**, from memory ([the proof](#the-proof)) |
| Where it runs | In go2rtc, a helper process (phantom-process risk on Android) | Another helper process, another ~tens of MB per architecture, C parsers of untrusted camera data | **In the Hub's own process**: no helper, no Android packaging, no phantom-process risk |
| Licence | MIT | LGPL 2.1 or GPL, depending on the build | MIT or Apache-2.0 (retina), Apache-2.0 (shiguredo_mp4) |
| Android | As go2rtc | Must be built per ABI with the NDK, or a third-party build | **Built and linked for `aarch64-linux-android`**, 2.2 MB stripped, no C code |
| Maintenance | Active | Very active | retina: one main author, pushed 2026-11-23, in production in Moonfire NVR, fuzzed in CI; shiguredo_mp4: a company's, pushed daily, but "We will not respond to PRs or issues that have not been discussed on Discord" (in Japanese) |

**Recommendation: pure Rust, in `vesta-hub`.** It is the only one that gives the seconds before the ring without writing the tablet's storage all day, it keeps recordings independent of go2rtc's life on Android, and it parses untrusted camera data in memory-safe code. retina has 5 lines of `unsafe` in 3 files; shiguredo_mp4 none; VESTA's own code none. Both are pinned to exact versions and updated on purpose (retina 0.4.22 needed `pretty-hex` held at 0.4.1 to build, a sign of a young API). **What would change my mind:** retina failing with the cameras of the pack (cheap cameras' RTSP is quirky; retina was written against them), or shiguredo_mp4's maintainers going away: the MP4 writer is the smaller part to replace (Moonfire NVR and retina's own history show a hand-written one is a few hundred lines).

### Sound
**No sound by default** ([D7](#decisions-for-the-owner)). Reasons: what is said at a door is more intrusive than who stood there ([section 6](#6-privacy-and-the-law)); and the cameras' audio is often G.711 (PCMA/PCMU), which MP4 in browsers does not play. If the owner wants sound: AAC goes into the MP4 as it is; G.711 is repackaged as FLAC, as go2rtc does ("automatic repackaging of `PCMA/PCMU/PCM` codecs into `FLAC` for MSE/MP4/HLS"): decoding G.711 is a table lookup, not video work, and `shiguredo_mp4` writes `fLaC`. A FLAC encoder in Rust would be one more dependency.

### A still picture for the notice
At the ring the Hub asks the camera for **its own JPEG** (`GetSnapshotUri`, mandatory in Profile T) and keeps it with the recording, encrypted the same way. No decoding on the Hub. A camera without one: the recording's first keyframe written as a one-frame MP4 (what go2rtc's `/api/frame.mp4` does), which the screens show as the video's first frame. A push notification never carries it ([`notifications.md`](notifications.md): a fixed sentence, padded to 512 bytes); the phone fetches it through the link when the notice opens.

### Where they live, and what protects them
- **Where:** on the Android tablet in `noBackupFilesDir/recordings` (out of cloud backup and device transfer, with the manifest rules of [`matter.md`](matter.md)'s step 0); on Linux and macOS in the Hub's data folder, `0700`.
- **Encrypted at rest, in Rust** (rule 8): each recording (video, still, and its facts: camera, ring time, length) is encrypted with **a key of its own**, in chunks of 64 KiB with AES-256-GCM (the "STREAM" construction of RustCrypto's `aead` crate), so it can be written as it goes and read from any point (a player asks for byte ranges). Each recording's key is wrapped by **the home's recordings key**, which on Android is sealed by a Keystore key (not exportable, in secure hardware where the tablet has it), as the phone's app already seals its keys (`KeySeal.kt`). On Linux and macOS the recordings key is a `0600` file beside the others; honest: it protects nothing a disk thief cannot also read, unless the box's disk is encrypted, which the headless hub's setup should recommend.
- **What that buys:** a copy of the files (a backup that escaped, a device transfer, a tablet's storage read off the board) is unreadable. **What it does not:** code running as VESTA on the tablet, or a person at the panel who knows the settings PIN ([section 7](#7-threats)). The Hub needs the key with nobody present (a ring at 3 a.m.), so it cannot wait for anyone to unlock it.
- **"Delete all recordings" replaces the recordings key**, so anything the storage kept of deleted files (flash does not erase on delete) is unreadable for good.
- **Never in the home's copy** (the backup that [`pairing.md`](pairing.md) and [`matter.md`](matter.md) plan): recordings are not the home's configuration, they are large, and the law wants them gone within a month. The recordings key is not in it either; a new panel starts with no recordings.
- **Never in logs, driver state, notices' text or push messages**; a notice holds a recording's id only.

### Kept for X days, a cap on space, and a full tablet
- **Kept for `keep_days`:** 7 by default; 1, 3, 7, 14 or 30 to choose; **never more than 30** (one month: [section 6](#6-privacy-and-the-law)). The Hub deletes expired recordings every hour and at start.
- **"Keep this one"** takes a recording out of the daily deletion, for reporting something; the screen says what it is for ([section 6](#keeping-one-and-the-police)). Kept recordings count against the space; the list shows them first, with their age.
- **Space set aside:** 2 GB by default (about 200 rings of 25 s at 3 Mbit/s), changeable, and **never more than what leaves 2 GB free** on the tablet for the system and the app.
- **When the space is full: the oldest recording that is not kept is deleted first; the newest ring is always recorded.** If only kept recordings remain and there is no room, the Hub records nothing and tells admins once ("No room for new recordings. Delete some kept recordings.").
- **When the tablet itself is full** (another app filled it): the same, and the list says so.

### Watching one
- **The Hub serves a recording** at its own API (`GET`, with byte ranges), decrypting the chunks a range covers; `Cache-Control: no-store`. The panel's `<video>` plays it from there.
- **A phone at home**: the same request through the link's local proxy (rule 2): the household's own Wi-Fi.
- **A phone away**: the same through the link; direct, it is as fast as the home's upload; through a relay, a 10 MB recording may take long enough to stutter. So when the camera has a smaller stream, the Hub **also records the smaller stream** (about a tenth of the size) and a phone on a relayed link plays that one first, with "Watch in full quality" ([D8](#decisions-for-the-owner)). Not in the first step.
- **While the ring is still being recorded**, the notice offers live video instead, and "Watch" once the file is complete (a recording in progress is not served: its index is not written yet).

### Saving it to a phone, sharing it
"**Save to this phone**" (the system's own save or share sheet; on iOS and Android the photos or files app) and "**Share**" (the system's share sheet: any messenger). Both are **for admins only by default** ([D9](#decisions-for-the-owner)), and both say before they act: "Once it's on this phone, VESTA can't delete it, and anyone who can open this phone's photos can see it." Saved and shared recordings are outside VESTA for good; that is stated, not hidden.

### Deleting
"**Delete**" on one recording (admins only; a member allowed to watch cannot delete), "**Delete all recordings**" (admins, with the settings PIN on the panel or the phone's confirmation). Deleting removes the file and its key at once; "Delete all" also replaces the recordings key ([above](#where-they-live-and-what-protects-them)). Turning recording off asks whether to delete the existing ones.

### Who may watch
| Who | Live video | Recordings |
|---|---|---|
| Admin | Always | Watch, keep, save, share, delete |
| Member | Always | **Only if an admin allows it** ("Everyone who lives here can watch recordings"; off by default): watch only |
| Guest | **Only during a ring** (from the ring until the overlay's time ends, at most 2 minutes), as a door viewer | **Never** |
| Someone at the panel | Always (the panel is the door viewer) | **The ring that just happened**, in the overlay, until it closes; anything older **behind the settings PIN** |

The AEPD's own sheet for home cameras says "El acceso a las imágenes será exclusivamente del responsable del sistema" (access only by whoever is responsible) and that recordings are reached only "con un código de usuario y una contraseña" ([section 6](#6-privacy-and-the-law)), hence admins by default, members by choice, the PIN on a wall anyone walks past. [D10](#decisions-for-the-owner).

## 5. The notice
The panel's side column is being made interactive on the redesigned interface, in parallel; this section writes down what a ring's notice and the list need, built on that design later. **Nothing here is built.**

### What it carries
A ring makes one notice in the home's notices ([`invitations.md`](invitations.md), "What the others are told"): the doorbell's endpoint, the time, and the recording's id when there is one. The notice is the same object on the panel and on phones; the recording is fetched separately, by id, with the viewer's role checked each time. A guest's phone gets the notice without the recording's id.

### The ring's sheet (opening the notice)
States, in order of life:
1. **Ringing / recording**: the still (or a blank frame while it arrives), "Someone rang at {{door}}" and the time; "Recording…" with the seconds; buttons **See live**, **Open the door** (when the overlay has one: the sensitive command's rules as today), **Talk** (when the camera can).
2. **Recorded**: the still with a play mark, the length; **Watch**; then **Keep**, **Save to this phone**, **Share**, **Delete** for those allowed.
3. **Nothing recorded**, and why: recording off (to admins: "Turn on recording"), the camera not answering, no room, VESTA not running at the time.
4. **Deleted**: by someone, or after the days; the notice stays as a line ("Someone rang at 14:05. The recording was deleted.").
5. **Not allowed**: a member without permission sees the ring and live video, and one sentence instead of the recording.

### "What happened at the door"
A list per home, newest first, grouped by day ("Today", "Yesterday", then the date), each row the still, the time, the door, the length, "Kept" when kept. Filters later (rings, movement). Empty: one sentence. On the panel behind the settings PIN; on phones for those allowed. Calls: list recordings (paged), fetch a still, fetch a recording, keep, delete, delete all.

The sentences are in [The screens still to build](#the-screens-still-to-build).

## 6. Privacy and the law
**This is not legal advice.** It reports what the Spanish data-protection authority (AEPD) and the law say, read on 2026-12-01 at the places in [Sources](#sources-what-was-verified-and-where), so that the owner can decide VESTA's defaults. The choices are the owner's; a household's own situation is the household's.

### What the sources say
- **A door camera that only shows who rang is outside data-protection law; one that records is not.** The AEPD's guide on cameras (*Guía sobre el uso de videocámaras para seguridad y otras finalidades*, February 2025), 3.7.5: "En aquellos casos en los que la utilización de videoporteros se limite a su función de verificar la identidad de la persona que llamó al timbre así como facilitar el acceso a la vivienda, no será de aplicación la normativa sobre protección de datos" (p. 38). For digital video doorbells and digital peepholes the law applies "cuando los dispositivos realicen un tratamiento de datos personales vinculado a usos distintos de los que permiten los dispositivos analógicos tradicionales" (p. 39), and the household exemption covers them "siempre y cuando no reproduzca y/o graben imágenes" (6.1, p. 48).
- **The household exemption is narrow for cameras outside the home.** Article 22.5 of the Spanish data-protection law (LOPDGDD) excludes only "el tratamiento por una persona física de imágenes que solamente capten el interior de su propio domicilio". The guide, for detached houses (3.7.2, p. 37): cameras outside that "pueden captar imágenes de personas en entradas, fachadas o medianerías" fall under the GDPR. The AEPD's sheet *Cámaras para vigilar mi vivienda*: the law applies "cuando las cámaras puedan captar imágenes de personas en el exterior de la vivienda (entradas, espacios comunitarios, medianerías,…)". The GDPR's recital 18 also says the Regulation applies to "los responsables o encargados del tratamiento que proporcionen los medios" for household processing.
- **What a household that records must then do** (the same sheet):
  - capture only its own home: "No podrán captarse imágenes de la vía pública a excepción de una franja mínima de los accesos a la vivienda y siempre que resulte imprescindible", nor "terrenos y viviendas colindantes o de cualquier otro espacio ajeno"; cameras that turn or zoom need privacy masks;
  - **a sign** "suficientemente visible en los accesos a las zonas vigiladas", naming who is responsible and where to exercise one's rights (the AEPD offers a model in its guide); LOPDGDD 22.4 says the same;
  - **a record of processing activities**, an internal document (the AEPD's FACILITA_RGPD tool);
  - **access only by whoever is responsible**: "El acceso a las imágenes será exclusivamente del responsable del sistema sin que puedan ser accesibles por personas distintas"; over the internet "con un código de usuario y una contraseña (o cualquier otro medio que garantice la identificación y autenticación unívoca)"; the recorder "en un lugar vigilado o de acceso restringido";
  - **at most a month**: "Las imágenes serán conservadas durante un plazo máximo de un mes desde su captación, transcurrido el cual se procederá al borrado"; LOPDGDD 22.3: "Los datos serán suprimidos en el plazo máximo de un mes desde su captación";
  - **for reporting something**, the images go with the report and are kept for the police or the courts, "No podrán utilizarse para otro fin"; LOPDGDD 22.3 asks that they be put at the authority's disposal "en un plazo máximo de setenta y dos horas desde que se tuviera conocimiento de la existencia de la grabación".
- **The street is the police's**: "es una función reservada a las Fuerzas y Cuerpos de Seguridad"; only the part "que resulte imprescindible … o resulte imposible evitarlo por razón de la ubicación de las cámaras" (AEPD FAQ 0804; LOPDGDD 22.2).
- **Flats**: cameras in a building's common areas need the owners' meeting's agreement (guide 3.7.1, p. 35; FAQ 0810). In one case the AEPD closed a complaint about a recording digital peephole facing a shared landing because, there, it was proportionate (threats proven in court, the owners' meeting had approved it, the area "limitado … como es la zona de descansillo"; resolution EXP202307756): a case-by-case judgement, not a rule.
- **Watching live is not exempt either, outside the door viewer's function**: the AEPD's FAQ 0808, on a security camera that does not record but "sí se permite la reproducción en tiempo real", says it "también supone un sometimiento a lo dispuesto en el RGPD, debido a que existe un tratamiento de datos personales". What the guide exempts is the door viewer's job: seeing who rang and letting them in.
- **Sound**: the readable sources say nothing specific about households recording sound; article 22.6 mentions "imágenes y sonidos" only for police and other public bodies. The guide's index lists a legal report on "Grabación de imágenes y voz", not read. Recording sound is the more intrusive choice either way.

### What that means for VESTA's defaults
Recommended, all of them the owner's decisions ([D4](#decisions-for-the-owner), [D6](#decisions-for-the-owner), [D7](#decisions-for-the-owner), [D10](#decisions-for-the-owner), [D11](#decisions-for-the-owner)):
- **Live video on a ring is a door viewer**: on by default, for everyone the overlay shows it to, guests during a ring included. It records nothing.
- **Live video at other times** (checking the door for a parcel) is what a security camera does, under the law even without recording (FAQ 0808, above): offered to admins and members, never guests, and the camera-added screen says it brings the same duties (the sign) when the camera sees outside the home.
- **Recording is off until an admin turns it on**, after a screen that says what it implies; VESTA never turns it on by itself, in a sample home, a first run or "make my screen for me".
- **Only on a ring** (an event a visitor causes), **5 s before and 20 s after**: the least that answers "who was at the door". Movement and door triggers later, each with its own warning.
- **Kept 7 days by default, never more than 30**, deleted on their own; "Keep this one" only with the sentence about reporting.
- **No sound** by default.
- **Admins watch; members only if an admin allows; guests never; the panel behind the settings PIN** except the ring that just happened.
- **VESTA's own recordings never leave the home** except when an admin saves or shares one; nothing goes to any cloud.

### What VESTA tells the household, and when
- **When a camera is added**: "This camera may see the street, your neighbours or people who come to your door. Point it at your own door and entrance only. If it sees more, use the camera's own settings to hide those parts. If it sees outside your home, watching it at any time or recording it means the law asks you to put up a sign." With "Learn more" opening the AEPD's page on cameras at home.
- **When recording is turned on**: what is recorded and for how long; that the law asks for a sign at the entrance saying the door is recorded and who to ask; that the household is responsible for the recordings; that recordings for reporting something go to the police and nowhere else.
- **Where VESTA cannot help**: it cannot see what the camera sees and judge it; it cannot hang the sign. It can later offer a printable sign filled in with what the household types (who is responsible, how to reach them), following the AEPD's model. Not proposed for the first steps.

### Keeping one, and the police
"Keep this one" is for something to report. The screen says: "Keep recordings only to report something to the police. Hand them over and then delete them." A kept recording shows its age in the list; after 30 days an admin is reminded once.

## 7. Threats
| Who or what | What they want | What stops them |
|---|---|---|
| **A thief who takes the tablet off the wall** | Watch the recordings, learn when the household comes and goes | Recordings behind the settings PIN on the panel (Argon2id, its rate limit); files encrypted with keys sealed by the Keystore, so copying the storage gives nothing. A thief who gets code running as VESTA (a rooted tablet) can decrypt: the Keystore protects against copying, not against the app itself. A phone of the home can delete all recordings from away only while the tablet is still reachable; after that, the days run out only while the Hub runs. [`matter.md`](matter.md)'s stolen-panel advice applies (change the Wi-Fi's password) |
| **Android's backup, device transfer, a repair shop** | A copy of the recordings | `noBackupFilesDir`, excluded in the manifest; encrypted; the key never leaves the Keystore |
| **Another app on the tablet** | Watch the cameras through go2rtc, read the cameras' passwords, make go2rtc connect anywhere | No TCP API (Unix socket in a `0700` folder of VESTA's), `local_auth` with a password new at each start, `allow_paths`, RTSP server off, `exec` and `ffmpeg` modules not loaded ([section 2](#its-security-model-and-why-the-hub-must-lock-it-down)). The Hub's own API needs its session token (rule 2) |
| **Someone on the home network** | Watch live video | go2rtc's WebRTC port answers only peers that got credentials through the Hub's signalling (ICE, DTLS fingerprints exchanged over the authenticated link); no RTSP, no API on the network. Media at home is encrypted (DTLS-SRTP) |
| **The camera's password** | Whoever has it watches the camera directly on the home network, or changes it | A device secret: driver configuration only, never the API, logs, driver state or WebView; in go2rtc's configuration file (`0600`, `0700` folder, deleted at stop) and memory. The household's own password on the camera is typed once. Later: VESTA gives the camera a user and password of its own (ONVIF), as `new-devices.md` does for Shelly |
| **A cheap camera as an untrusted thing on the home network** | Phone home to its maker's cloud, be taken over, attack the tablet with malformed video | VESTA cannot firewall it. It parses its video in memory-safe code (retina, go2rtc), never in C (no ffmpeg on the Hub); never gives it a VESTA secret; never lets a camera's event open anything (a camera's events can only start a recording). Advice for installers: turn off the camera's cloud and "P2P" features in its settings; a separate network for cameras is possible where the router allows it (the tablet must still reach it) |
| **A phone that was removed and saved a recording** | Keep it | Nothing can take back what was saved; the save screen says so. Only admins save by default; recordings are served `no-store`. A removed phone gets no more recordings or notices ([`pairing.md`](pairing.md)) |
| **A guest** | Watch recordings or the camera at any time | Never recordings; live video only during a ring; the Hub checks the role on every request, not the screen |
| **A member** | Watch recordings the admins did not mean them to | Off unless an admin allows it; watch only, never save or delete |
| **Someone at the panel** (a visitor, a cleaner, a child) | Browse the door's history | The overlay's ring only; everything older behind the settings PIN |
| **The relay** (plan B away) | See the video | It sees only the link's encrypted traffic (iroh), as for everything else; timing and volume tell it that something is being watched |
| **A forged ring** (someone on the home network faking a Shelly's event) | Fill the storage, or make noise | The Shelly driver talks to its own device over its own connection, with the device's password when set; a ring is at most one per second; the space cap deletes the oldest |
| **A neighbour or passer-by** (the people recorded) | Not to be recorded, or to know they were | Defaults that record little and briefly (above); the household's sign; the "Learn more" page. VESTA cannot answer a person's request for their images: the household can, by watching and deleting |

**What VESTA gives up, plainly:** a tablet in a thief's hands with root can be made to give up its recordings; a saved or shared recording is outside VESTA for good; a cheap camera is only as trustworthy as its maker; the household must hang its own sign.

## 8. Without hardware
### What a developer and CI run against a made-up camera
- **The proof's way** ([the proof](#the-proof), `run.sh`): go2rtc's official release (digest checked) plays ffmpeg's test picture over RTSP on loopback. Real and complete, but it needs ffmpeg and a download; good for a developer's machine and a manual or nightly job, not for every pull request.
- **For every pull request, recommended:** a **made-up camera in Rust inside the tests**: a small RTSP server for tests only (`OPTIONS`, `DESCRIBE`, `SETUP` over TCP, `PLAY`, then the frames of a **committed H.264 fixture** packetised as RTP, a few hundred KB made once with ffmpeg and checked in, with a fixed keyframe interval and a clock drawn into the picture). It loops the fixture with rewritten timestamps for as long as a test needs, can drop the connection, change parameters mid-stream, or ask for a password. No downloads, no ffmpeg, deterministic, seconds per test. With it CI checks: the buffer always starts at a keyframe and covers `before_s`; a recording starts before the ring and ends after it; a second ring extends it; the space cap and the days; a crash leaves no recording that looks whole; encryption round-trips with byte ranges; the files parse back with `shiguredo_mp4`'s own reader (sample count, keyframes, durations) without ffmpeg.
- **ONVIF**: recorded SOAP answers as fixtures (`GetProfiles`, `GetStreamUri`, `GetSnapshotUri`, a camera with and without audio outputs), and WS-Discovery answers, as every driver does.
- **The Shelly doorbell**: recorded `NotifyEvent` frames in the Shelly driver's tests (`btn_down`, a held finger, an input of another role).
- **go2rtc's supervisor and lock-down**: on Linux in CI with go2rtc's release (digest checked): the configuration it writes, the socket refusing without the password, no TCP listener but the WebRTC port, a restart after a kill.
- **`vesta-hubd --dev`**: the simulated home gets a made-up camera (the Rust one, served on loopback) and its simulated doorbell rings every few minutes when asked, so the screens can be built on the redesign without hardware.

### Real devices: a short shopping list
1. **One inexpensive camera** that meets [the eye's criteria](#the-eye-an-ordinary-camera): RTSP and ONVIF (Profile T if possible), an H.264 main stream, a second smaller stream, set up from its own web page or a local app without an account, PoE if the door has a cable, a speaker if talking matters. Check each point on the maker's own pages before buying; no model was verified here.
2. **The cheapest way to hear the doorbell:** one Shelly with inputs that suit the bell's voltage (the i4 Gen3 or Plus i4, in their AC or DC version, or a Plus Uni; check the voltage ranges on Shelly's product pages, not read here), wired by the installer beside the bell, never in series. The panel's "Ring it once to test" uses `Input.Trigger`.
3. Later, for a premium pack: a **DoorBird** (documented local API and two-way audio).
4. The Android wall tablet already planned; a second, modest one helps measure the processor and memory figures above on real hardware.

## 9. The plan
Each step is one pull request unless said otherwise; sizes are honest guesses for one person who knows the codebase. Steps marked (screens) wait for the redesign to land.

0. **The Hub's secrets on Android** ([`matter.md`](matter.md), step 0; shared, a few days): the recordings key needs `noBackupFilesDir`, the Keystore seal and the manifest's backup rules. Touches `HomeService.kt` and the plugin's manifest, which the redesign has open.
1. **Spike: go2rtc inside the Android app** (3 to 5 days, emulator and a real tablet): `libgo2rtc.so` with `useLegacyPackaging`, started from `nativeLibraryDir` by the Hub, the lock-down configuration, WebRTC to the panel's WebView, a phone at home; the release binary or one built for `android/arm64`; the APK's size; what happens under phantom-process trimming. Its result decides [D2](#decisions-for-the-owner)'s fallback. Touches `apps/tauri` (open in the redesign).
2. **`vesta-core`** (2 to 3 days): the Hub-internal media answer of a camera driver (never serialised), the `recordings` settings and rules in `config.json` (`schema_version` unchanged, optional), the API types for a recording (id, camera, trigger, times, length, still, kept, state) exported with `ts-rs`, the messages "recording ready" and "recording failed".
3. **`vesta-driver-onvif`** (1.5 to 2 weeks): discovery, profiles, stream and snapshot addresses, audio outputs and the backchannel check, the password as a secret, mocked SOAP tests; added from the panel through `new-devices.md`'s brand-neutral contract.
4. **go2rtc's supervisor in `vesta-hub`** (1 to 1.5 weeks): the configuration writer and lock-down, the Unix-socket client, restarts, log redaction, the digest check; Linux and macOS, then Android with the spike's packaging.
5. **Live video** (1 week, plus screens): the signalling route through the Hub, WebRTC at home, roles (a guest only during a ring); the camera tile and the overlay on the redesign (screens).
6. **The Shelly doorbell** (3 to 5 days): inputs with the role `doorbell`, `btn_down` to `doorbell.pressed`, "Ring it once to test", mocked tests. Meets the Shelly driver's owner.
7. **Recordings** (2 to 3 weeks): the recorder in `vesta-hub` (the buffer, the writer, rules on rings, a second ring, 2 minutes at most), the still, the encrypted store and its key, the days and the space, the API (list, ranges, still, keep, delete, delete all), the made-up Rust camera in CI.
8. **The notice and the list** (1 to 1.5 weeks, screens): the ring's sheet in every state, "What happened at the door", the PIN on the panel, the settings, the camera-added and recording-on explanations. Meets [`notifications.md`](notifications.md) (the push with the app closed opens this notice) and the notices of [`invitations.md`](invitations.md).
9. **Away from home** (1 week): MSE through the link, the smaller stream on a relayed link, the smaller recording ([D8](#decisions-for-the-owner)).
10. **Talking** (1 week): the backchannel at home from the panel and phones; then a spike for WebRTC inside the link (1 to 2 weeks).
11. **Saving and sharing to a phone** (3 to 4 days): the system sheets, admins only, the sentences.
12. **Later, each with its own decision:** movement and door triggers with "nobody home"; a printable sign; VESTA's own user on the camera; DoorBird.

**Where it meets other work:** the Shelly driver (step 6); notices and push ([`notifications.md`](notifications.md): a ring's push exists there as "Someone is at the door", not built; step 8 is what it opens); the copy of the home (backup), which other designs also wait for: recordings and their key are left out of it on purpose; `new-devices.md` (adding a camera from the panel, step 3); the interface's redesign (every step marked "screens"); [`matter.md`](matter.md)'s step 0 (shared).

Steps 0 to 8 are what the owner asked for, a ring that is recorded and kept for days with a notice that leads to it: about **9 to 12 weeks**. Steps 9 to 11 make it complete away from home and for talking.

## The proof
Draft pull request #70 (branch `Edgarborras94/cameras-proof`, folder `proofs/doorbell-clip`, its own Cargo workspace outside the repository's members), **proof, not for merging**. Everything on this Mac, loopback only:
- go2rtc 1.10.0 (the official release, its SHA-256 checked against the digest GitHub publishes) plays a made-up camera: ffmpeg's test picture with noise, H.264 Main 1920×1080, 15 fps, a keyframe every 2 s, about 3 Mbit/s, on `127.0.0.1:8554`. The picture shows the seconds since it started.
- `doorbell-clip` (Rust: retina and shiguredo_mp4, `#![forbid(unsafe_code)]`) holds the last 5 s and, on simulated rings at 60 s and 100 s, writes two recordings that **start 6.40 s before each ring** (at a keyframe) and end 10 s after, byte for byte, written as they go, fast start, renamed when complete.
- **Valid**: `ffprobe` (MP4, H.264 Main, 1920×1080, 15 fps, 247 frames, 16.47 s), `ffmpeg` decoding every frame with no error, AVFoundation `playable=true`. **The time before the ring is in it**: the recording's first frame shows the camera's clock at **54** and its frame at 6.40 s shows **60**, for a ring at 60.4.
- **Cost**: 0.08 % of one core and 9.7 MB resident while waiting; 0.17 % and 10.2 MB around a ring; the buffer's peak 2.74 MB; 21 to 27 ms of the writer's work per recording; 6.2 MB per recording.
- **Android**: builds and links for `aarch64-linux-android` (NDK 30, API 24): an ELF for `/system/bin/linker64`, 2.2 MB stripped, no C code. Not run on a device.
- **go2rtc, observed**: every listener on loopback; its RTSP server answered `ffprobe` **without the password**; its API with `local_auth: true` refused it (401); its own `/api/stream.mp4?duration=5` gave 3.4 s, from after the request.
- **The lock-down** (run separately on this Mac with the same release): the API only on a Unix socket, `local_auth` on: **401** without the password, 200 with it; `/api/config` outside `allow_paths`: **404**; with the RTSP server off, its RTSP client still pulled the camera (a one-frame MP4 through the socket). An `exec:` source through the API was refused (that module was not loaded); a new `rtsp:` source through the API was accepted, which is why only the Hub may hold the API's password.

What it does not show: a real camera, sound, H.265, a tablet's figures, protection at rest, a camera that drops the stream.

## The screens still to build
Not built (the interface is being redesigned). Each state and its sentences, for the panel and phones unless said otherwise; **all proposed, waiting for the owner**. `{{door}}` is the doorbell's name ("Front door"), `{{camera}}` the camera's, `{{days}}` a number, `{{home}}` the home's name.

| Where / state | (en) | (es) | Calls |
|---|---|---|---|
| Add something: the way in | "A camera" | "Una cámara" | start adding (ONVIF discovery through `new-devices.md`'s contract) |
| Looking | "Looking for cameras on your Wi-Fi…" | "Buscando cámaras en tu wifi…" | — |
| None found | "No cameras found. Check the camera is on and connected to the same Wi-Fi or cable as this panel." | "No se encuentra ninguna cámara. Comprueba que esté encendida y conectada a la misma wifi o cable que esta pantalla." | — |
| The camera's password | "Type this camera's password. It's the one you set in the camera's own settings." field, "Add" | "Escribe la contraseña de esta cámara. Es la que pusiste en los ajustes de la propia cámara." "Añadir" | answer (secret) |
| Wrong password | "That password didn't work. Try again." | "Esa contraseña no ha funcionado. Vuelve a intentarlo." | — |
| H.265 camera | "This camera sends a kind of video some phones can't show. In the camera's own settings, choose “H.264”." (the camera's own label, quoted as rule 9 allows) | "Esta cámara envía un tipo de vídeo que algunos móviles no pueden mostrar. En los ajustes de la propia cámara, elige «H.264»." | — |
| After adding: privacy | "This camera may see the street, your neighbours or people who come to your door. Point it at your own door and entrance only. If it sees more, use the camera's own settings to hide those parts. If it sees outside your home, watching it at any time or recording it means the law asks you to put up a sign." "Learn more" / "OK" | "Esta cámara puede ver la calle, a tus vecinos o a quien venga a tu puerta. Oriéntala solo a tu puerta y tu entrada. Si ve más, usa los ajustes de la propia cámara para tapar esas zonas. Si ve fuera de tu casa, verla en cualquier momento o grabarla supone que la ley te pide poner un cartel." "Saber más" / "Entendido" | open the AEPD's page |
| Link a doorbell | "Which doorbell is at this door?" list, "None" | "¿Qué timbre hay en esta puerta?" "Ninguno" | save the rule's doorbell |
| Recording switch | "Record when someone rings" | "Grabar cuando alguien llame" | — |
| Before turning on (admin, PIN on the panel) | "When someone rings, VESTA will record {{camera}} from 5 seconds before until 20 seconds after, without sound. Recordings are kept for {{days}} days and then deleted. Only the home's admins can watch them. The law asks you to put a sign at your entrance saying it's recorded and who to ask. You're responsible for these recordings." "Turn on" / "Not now" | "Cuando alguien llame, VESTA grabará {{camera}} desde 5 segundos antes hasta 20 segundos después, sin sonido. Las grabaciones se guardan {{days}} días y luego se borran. Solo los administradores de la casa pueden verlas. La ley pide que pongas un cartel en tu entrada que diga que se graba y a quién dirigirse. Tú eres responsable de estas grabaciones." "Activar" / "Ahora no" | save settings |
| Settings: days | "Keep recordings for" 1, 3, 7, 14, 30 days | "Guardar las grabaciones durante" 1, 3, 7, 14, 30 días | save settings |
| Settings: who watches | "Who can watch recordings" "Admins only" / "Everyone who lives here" | "Quién puede ver las grabaciones" "Solo administradores" / "Todos los que viven aquí" | save settings |
| Settings: sound (D7) | "Record sound" | "Grabar sonido" | save settings |
| Settings: space | "Recordings use {{size}} of {{limit}} on this panel." | "Las grabaciones ocupan {{size}} de {{limit}} en esta pantalla." | — |
| Turning recording off | "Recording is off. Delete the recordings already kept?" "Delete them" / "Keep them until they expire" | "La grabación está desactivada. ¿Borrar las grabaciones guardadas?" "Borrarlas" / "Mantenerlas hasta que caduquen" | delete all / — |
| Ring sheet: recording | "Someone rang at {{door}}" · time · "Recording…" · "See live" · "Talk" | "Han llamado a {{door}}" · hora · "Grabando…" · "Ver en directo" · "Hablar" | live video, talk |
| Ring sheet: recorded | "Watch" · "{{seconds}} s" | "Ver" · "{{seconds}} s" | fetch the recording |
| Ring sheet: recording off (admins) | "Nothing was recorded: recording is off." "Turn on recording" | "No se ha grabado nada: la grabación está desactivada." "Activar la grabación" | — |
| Ring sheet: camera not answering | "{{camera}} wasn't available, so nothing was recorded." | "{{camera}} no estaba disponible, así que no se ha grabado nada." | — |
| Ring sheet: no room | "Nothing was recorded: there's no room left for recordings." | "No se ha grabado nada: no queda espacio para grabaciones." | — |
| Ring sheet: deleted | "The recording was deleted." | "La grabación se ha borrado." | — |
| Ring sheet: member not allowed | "Only the home's admins can watch recordings." | "Solo los administradores de la casa pueden ver las grabaciones." | — |
| Live video, connecting / lost | "Connecting to {{camera}}…" · "Reconnecting…" · "{{camera}} isn't answering." | "Conectando con {{camera}}…" · "Reconectando…" · "{{camera}} no responde." | — |
| Live video away, through a relay | "Showing a lighter picture because you're away." | "Mostrando una imagen más ligera porque estás fuera de casa." | — |
| Talk: microphone (first time) | "To talk to whoever is at the door, VESTA needs the microphone." "Continue" | "Para hablar con quien esté en la puerta, VESTA necesita el micrófono." "Continuar" | the system's permission |
| The list | "What happened at the door" · "Today" · "Yesterday" · "Rang at {{time}}" · "Kept" | "Lo que pasó en la puerta" · "Hoy" · "Ayer" · "Llamaron a las {{time}}" · "Guardada" | list recordings |
| The list: empty | "Nothing yet. When someone rings, the recording appears here." | "Aún nada. Cuando alguien llame, la grabación aparecerá aquí." | — |
| The list on the panel: PIN | "Type the settings PIN to see recordings." | "Escribe el PIN de ajustes para ver las grabaciones." | check the PIN |
| VESTA was not running | "VESTA wasn't running between {{from}} and {{to}}. Nothing was recorded then." | "VESTA no estuvo en marcha entre las {{from}} y las {{to}}. No se grabó nada en ese tiempo." | — |
| Keep | "Keep this one" → "Kept. It won't be deleted after {{days}} days. Keep recordings only to report something to the police. Hand them over and then delete them." | "Guardar esta" → "Guardada. No se borrará a los {{days}} días. Guarda grabaciones solo para denunciar algo a la policía. Entrégalas y luego bórralas." | keep |
| Kept for a month (admins, once) | "A recording has been kept for 30 days. If you no longer need it, delete it." | "Hay una grabación guardada desde hace 30 días. Si ya no la necesitas, bórrala." | — |
| Save to this phone (admins) | "Save to this phone" → "Once it's on this phone, VESTA can't delete it, and anyone who can open this phone's photos can see it." "Save" / "Cancel" | "Guardar en este móvil" → "Una vez en este móvil, VESTA no podrá borrarla y cualquiera que pueda abrir las fotos de este móvil podrá verla." "Guardar" / "Cancelar" | fetch, then the system's save |
| Share (admins) | "Share" with the same warning | "Compartir" | fetch, then the system's share sheet |
| Delete | "Delete this recording? This can't be undone." "Delete" / "Cancel" | "¿Borrar esta grabación? No se puede deshacer." "Borrar" / "Cancelar" | delete |
| Delete all (admins; PIN on the panel) | "Delete all recordings? This can't be undone." | "¿Borrar todas las grabaciones? No se puede deshacer." | delete all |
| No room (to admins, once) | "No room for new recordings. Delete some kept recordings." | "No hay espacio para nuevas grabaciones. Borra algunas grabaciones guardadas." | — |
| A flat's intercom (asked when adding a doorbell) | "VESTA can't connect to a building's intercom yet." | "VESTA todavía no puede conectarse al portero automático de un edificio." | — |
| Doorbell test (Shelly) | "Ring it once to test" → "{{door}} rang. It works." | "Probar el timbre" → "Ha sonado {{door}}. Funciona." | trigger the input |

## Decisions for the owner
Each in one sentence with the recommendation; the costs follow.

- **D1. The first pack's doorbell.** Use the household's existing wired doorbell with a Shelly input beside it, plus an inexpensive RTSP/ONVIF camera, before any all-in-one video doorbell. **Recommended: yes.** *Cost:* two devices to install instead of one; talking only if the camera has a speaker VESTA can use. *Not chosen first:* DoorBird (documented, expensive), others (no verified local press event).
- **D2. go2rtc on the Android tablet as a helper program** (a `lib*.so` extracted at install, started by the Hub, locked to a private socket with a password). **Recommended: yes, after the spike of step 1.** *Cost:* about 7 MB more to download and 19 MB installed; every library of the app extracted at install; a process the system may kill (the Hub restarts it). *Fallback if the spike fails:* go2rtc's job in Rust inside the Hub on Android (retina and str0m), 3 to 4 weeks, changing rule 3's letter.
- **D3. Live video away from home inside the link**, MSE first and WebRTC inside the link later, never a public STUN or TURN server. **Recommended: yes**, and rule 3's sentence on media read as "WebRTC at home, inside the link away, peer to peer whenever the link is". *Cost:* about a second of delay away; no talking from away until the later step.
- **D4. Recording off until an admin turns it on**, after the screen that explains it. **Recommended: yes.** *Cost:* a household that wants recordings must find the switch once.
- **D5. Always hold the camera's last seconds while recording is on.** **Recommended: yes.** *Cost:* the camera streams to the tablet all day (about 32 GB a day on the home network at 3 Mbit/s, never the internet), one of the camera's connections always used, 3 MB of memory. *Not chosen:* starting at the ring, 1 to 3 s late.
- **D6. How long.** 5 s before and 20 s after, extended by a second ring, 2 minutes at most; kept 7 days by default, 1 to 30 to choose, **never more than 30**. **Recommended: yes.** *Cost:* a household that wants longer than a month cannot have it in VESTA.
- **D7. Sound in recordings.** **Recommended: off by default, and no switch in the first steps.** *Cost:* recordings are silent; live talking is unaffected.
- **D8. A smaller copy for watching from away** (the camera's second stream recorded too). **Recommended: yes, in step 9, not first.** *Cost:* about 10 % more space and one more camera connection.
- **D9. Saving and sharing recordings to a phone.** **Recommended: admins only, with the warning.** *Cost:* a member who wants to send a recording asks an admin. *Not chosen:* anyone who can watch (a saved recording is outside VESTA for good).
- **D10. Who watches recordings.** **Recommended:** admins; members only if an admin turns it on; guests never; on the panel behind the settings PIN except the ring that just happened. *Cost:* the PIN on the panel for anything older than the last ring.
- **D11. Live video outside a ring.** **Recommended:** during a ring for everyone the overlay shows it to, guests included (a door viewer); at other times for admins and members only, never guests. *Cost:* a camera that sees outside the home and is watched at other times is a security camera under the law even without recording (the AEPD's FAQ 0808), so the household has the sign's duty from the first day; the camera-added screen says so. *Not chosen:* live only during rings (safer in law, but no "is the parcel there?").
- **D12. Encrypting recordings at rest** with keys sealed by the Keystore, and "Delete all" replacing the key. **Recommended: yes.** *Cost:* a little code and processor (AES with the tablet's hardware instructions); no effect on the household.
- **D13. Who writes recordings.** Pure Rust in the Hub's own process (retina and shiguredo_mp4), not go2rtc, not ffmpeg. **Recommended: yes.** *Cost:* two young dependencies pinned and watched; the MP4 writer replaceable if needed.

Decided in this design, not asked (the owner may overturn any): go2rtc's configuration is written by the Hub at every start and locked down as in section 2; its RTSP server, `exec` and `ffmpeg` modules are never used; the recorder connects to the camera itself and never asks for the backchannel; recordings never go into the home's copy; no ffmpeg on the Hub; a flat's building intercom is out of scope; H.264 is what the screens ask cameras for.

## Adversarial review
*(to be filled in after the review)*

## Sources: what was verified and where
Read on 2026-12-01. go2rtc is read from its repository at tag `v1.10.0` (GitHub's API) and run from its official release; retina and shiguredo_mp4 from the crates in the cargo registry; Android, Shelly, ONVIF, DoorBird and the AEPD from their own pages and documents.

| Statement | Where |
|---|---|
| go2rtc: MIT, release 1.10.0 on 2026-11-29, platforms, no Android asset, digests | GitHub API `repos/AlexxIT/go2rtc`, `releases/latest` (assets and their `digest`) |
| `linux_arm64` archive: static, non-PIE ELF, 19.3 MB, 64 KB-aligned segments; the bare asset is UPX-packed | Measured here (`file`, `llvm-readelf -l`, `strings`) |
| "go2rtc passes requests from localhost and Unix sockets without HTTP authorization…"; `local_auth`, `unix_listen`, `allow_paths`, `listen: ""` | `internal/api/README.md`; `internal/api/api.go` (`isLoopback`, `middlewareAuth`); main `README.md` (security section: `app: modules`, `api: allow_paths`, `exec: allow_paths`) |
| RTSP server: "Password protection is always disabled for localhost calls" | `internal/rtsp/README.md`; `internal/rtsp/rtsp.go` ("skip check auth for localhost") |
| `exec` sources refused from the API ("source from insecure producer"); `MarkInsecure` | `internal/exec/exec.go`, `internal/streams/handlers.go` (`Validate`) |
| SRTP on `:8443` by default; WebRTC `listen`, `ice_servers` (default a public STUN server; `[]` removes it), `filters.candidates` | `internal/srtp/README.md`; `internal/webrtc/README.md` |
| `/api/stream.mp4` with `duration` ("Record from service call to the future"), `/api/frame.mp4` | `internal/mp4/README.md` |
| Codec support by browser (H.265 in WebRTC: Chrome 136+, Safari 18+; MSE on iPhone from 17.1); PCMA/PCMU repackaged into FLAC | main `README.md`, "Codecs madness", "Audio" |
| Two-way audio sources; "A camera is considered to support two-way audio if it supports the ONVIF Profile T protocol… But in reality, this isn't always the case"; the doorbell call-button warning; "Reolink users may want NOT to use RTSP protocol at all"; Tapo's "cloud password" | main `README.md` ("Two-way audio"); `internal/rtsp/README.md` ("Recommendations", "Two-way audio"); `internal/tapo/README.md` |
| go2rtc's DoorBird and ISAPI sources | `internal/doorbird/README.md`, `internal/isapi/README.md` |
| Home Assistant and Frigate use go2rtc | main `README.md`, "Projects using go2rtc" |
| Android 10: no `execve()` on files in the app's home directory; load only code embedded in the APK | developer.android.com, "Behavior changes: apps targeting Android 10", "Removed execute permission for app home directory" |
| `useLegacyPackaging` and `extractNativeLibs` | developer.android.com, AGP DSL `JniLibsPackaging` (8.10); manifest `<application>` reference |
| Phantom processes trimmed beyond a limit "in the order of the oom adjs of their parent process", behind the `SETTINGS_ENABLE_MONITOR_PHANTOM_PROCS` flag | AOSP `services/core/java/com/android/server/am/PhantomProcessList.java` (main) |
| Syncthing for Android: `useLegacyPackaging = true` "Otherwise libsyncthing.so doesn't appear where it should in installs"; archived December 2024; the fork keeps it | `github.com/syncthing/syncthing-android` (`app/build.gradle.kts`, archive notice); `github.com/researchxxl/syncthing-android` (`app/build.gradle.kts`) |
| 16 KB page sizes concern `.so` ELF segments; a device compatibility mode | developer.android.com, "Support 16 KB page sizes" |
| Foreground service types since Android 14; `connectedDevice` covers network-connected external devices | developer.android.com, "Foreground service types" |
| retina: features (RTSP over TCP, H.264/H.265, AAC/Opus/G.711, ONVIF backchannel), "In production use in Moonfire NVR", fuzzing; its `unsafe` lines | retina 0.4.22 `README.md` and sources (`grep`); GitHub API (pushed 2026-11-23) |
| shiguredo_mp4: no dependencies, `no_std`, Sans I/O, MP4 and fMP4 mux and demux, AVC, HEVC, AAC, Opus, FLAC; no `unsafe`; its issue policy | shiguredo_mp4 2026.5.0 `README.md`, `Cargo.toml`, sources (`grep`); GitHub API |
| str0m: MIT or Apache-2.0, active | GitHub API `repos/algesten/str0m`; `cargo info str0m` |
| Shelly Input: types, events (`btn_down` … `long_push`), the example `NotifyEvent`, "80 notifications for a period of 60 seconds", `Input.Trigger` on Plus i4 and i4 Gen3; Switch `in_mode: detached`; Plus i4 and i4/i4DC Gen3 "a four inputs device"; Plus Uni inputs "0-15VDC (default)", "0-30VDC"; notifications on `ws://<device>/rpc` after one request with `src` | shelly-api-docs.shelly.cloud: `gen2/ComponentsAndServices/Input`, `…/Switch`, `gen2/Devices/Gen2/ShellyPlusI4`, `gen2/Devices/Gen3/ShellyI4G3`, `gen2/Devices/Gen2/ShellyPlusUni`, `gen2/General/RPCChannels`, `gen2/General/Notifications` |
| The Shelly driver ignores `NotifyEvent`; inputs out of scope; meter roles set by the installer | `crates/drivers/vesta-driver-shelly/src/push.rs`; its `README.md` |
| ONVIF Profile S ("For basic video streaming", deprecation date) and T (features; "Bi-directional audio") | onvif.org `profiles/profile-s/`, `profiles/profile-t/` |
| JPEG snapshot mandatory in Profile T ("Device shall provide a JPEG snapshot URI in response to the GetSnapshotUri operation"); motion alarm `tns1:VideoSource/MotionAlarm` | ONVIF Profile T Specification v1.0 (2018), 7.19 and 7.20 |
| The backchannel: `Require: www.onvif.org/ver20/backchannel`, `sendonly`, `551 Option not supported` | ONVIF Streaming Specification 26.06, 5.3 |
| `GetSnapshotUri` in the Media service | ONVIF Media Service Specification 24.12, 5.16.1 |
| DoorBird LAN-2-LAN API 0.36: `monitor.cgi`, 8 streams, UDP broadcasts, RTSP path, `audio-transmit.cgi` | doorbird.com `downloads/api_lan.pdf?rev=0.36` (linked from `doorbird.com/en/api`) |
| AEPD guide (February 2025): 3.7.1 (p. 35), 3.7.2 (p. 37), 3.7.5 and digital video doorbells (pp. 38–39), 3.7.6, 6.1 (p. 48), the month (p. 24) | aepd.es `documento/guia-videovigilancia.pdf` |
| AEPD sheet "Cámaras para vigilar mi vivienda": exemption only inside, the strip of access, masks, sign, record of activities, access only by the responsible, month, police | aepd.es `documento/fichas-videovigilancia-2-camaras-vivienda.pdf` |
| AEPD FAQ 0804 (the public way), 0808 (cameras that only show are processing), 0810 (communities) | aepd.es `preguntas-frecuentes/8-videovigilancia/…` |
| Resolution EXP202307756 (a recording digital peephole on a landing; closed as proportionate) | aepd.es `documento/pa-00032-2023.pdf` (the file at that address holds EXP202307756) |
| LOPDGDD article 22 (22.2 the public way, 22.3 one month and 72 hours, 22.4 the sign, 22.5 only the inside of one's home, 22.6 images and sounds by public bodies) | boe.es, Ley Orgánica 3/2018, consolidated text |
| GDPR recital 18 (household activity; the Regulation applies to those who provide the means) | boe.es, DOUE-L-2016-80807 (the Regulation's Spanish text) |
| Measurements, validity and the lock-down | [the proof](#the-proof): `proofs/doorbell-clip/README.md`, `evidence/run-summary.txt` on its branch, and the lock-down run described there |

## Not verified
- **go2rtc on an Android device**: that `libgo2rtc.so` is extracted and runs from `nativeLibraryDir` under targetSdk 37; whether the static, non-PIE release runs or a PIE build for `android/arm64` is needed; WebRTC from the panel's WebView to it; how phantom-process trimming treats it on real tablets (the default limit's value, any CPU-based killing, any exemption for a foreground service's children); the APK's real size. Step 1's spike.
- **Whether Android's installer extracts files not named `lib*.so`** from `lib/<abi>/` (the copy is in native code that was not read).
- **Whether WebViews (Android System WebView, WKWebView) accept a loopback ICE candidate**, for WebRTC inside the link; whether WKWebView offers MSE (ManagedMediaSource) as Safari does from iOS 17.1.
- **Cameras**: which inexpensive models can be set up without a cloud account (Tapo's camera account and TP-Link ID, Reolink's local setup were not confirmed on their makers' pages); how many RTSP sessions any model accepts; their keyframe intervals; the quality of their RTSP; whether their snapshot works with digest authentication.
- **Doorbells**: the Dahua and Amcrest local event for a press (`eventManager.cgi` codes), Hikvision's ISAPI call event, Reolink doorbells' local press event and RTSP or ONVIF support.
- **Shelly**: input voltage ranges and dry-contact support of the Plus i4, i4 DC Gen3 and Plus Uni from their product pages; whether a detached switch input still sends events; wiring diagrams for a doorbell (no Shelly page about doorbells was found).
- **The law**: the GDPR's article 2(2)(c) in its official text (the AEPD guide applies it, p. 43, and quotes its substance, p. 48); the CJEU's judgment C-212/13 *Ryneš* (2014), commonly cited for home cameras that see the street, not read; the AEPD's reports on recording sound ("Grabación de imágenes y voz"); other AEPD resolutions on digital peepholes (A/00273/2017, E/03836/2017, E/10919/2019), not read. **None of this is legal advice.**
- **A tablet's figures**: processor, memory, storage speed and Wi-Fi with a camera streaming all day; Doze with the stream held.
- **iroh's relays' rate limits** for watching away (n0 publishes "variable"; already in `away-from-home.md`).
