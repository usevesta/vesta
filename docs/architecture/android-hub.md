# The hub on the Android wall tablet

How the app (`apps/tauri`, built with `--features hub`) runs the home on an Android tablet that is
both the wall panel and the Hub: started by the panel or by its own foreground service, kept
running with the screen off, back by itself after a restart or a crash, and where Android stops
it without Device Owner; and how phones reach it ([Phones](#phones)). Code:
`apps/tauri/plugins/panel/android/src/main/java/` (`HomeService.kt`, `HomeStarter.kt`,
`NativeHome.kt`, `NativeLog.kt`, `HomeScreen.kt`, `KeepRunning.kt`, `PanelPlugin.kt`),
`apps/tauri/src-tauri/src/` (`entry.rs`, `android_service.rs`, `hub.rs`, `android_home.rs`,
`kiosk/android.rs`).

## Where the hub runs

The hub (with its link to phones) runs inside the app's Rust library, in the app's process, and
there are two ways into that library:

- **Tauri's**, for the panel: Tauri starts the app's Rust side when the process's first activity is
  created (`ProcessLifecycleOwner` → `Rust.onFirstActivityCreate`), and its setup starts the hub
  before opening the panel's window.
- **The home's service** (`HomeService`), through a second entry point: Java's native methods
  `org.usevesta.panel.NativeHome.start(dataDir)`, `waitUntilStopped()`, `stop()` and
  `networkChanged()` ([below](#starting-the-home-from-the-service)). The service uses it when the
  tablet has started, when Android starts it again after the process died, and when the panel
  asks it to keep its home running.

**One home per process** (`hub.rs`, `OneHome`): whichever comes first starts it, from the app's
data folder (`/data/user/0/org.usevesta.app/`, the folder Tauri gives the panel); whoever comes
next uses the one running. A start waits for one in progress and uses it, never starts beside
one that is still stopping (its folder, port and link still held), and a start that fails keeps
nothing, so the next one tries again. The panel opened after the service started the home
attaches to it for its one-time sign-in codes, on the same origin. The home runs the same whoever
started it: the same folder, the same port (`panel-port`), the UI Tauri embedded at build time
(read from Tauri's generated context, not from the running app), the link to phones with its
away-from-home endpoint and relays, the settings PIN, the phones. Tests: `hub.rs` (the service
first, the panel first, both at once with fakes and with two real hubs racing on one folder, a
start while the last one is still stopping, a start that fails).

Measured on the Android 15 emulator (Pixel Tablet image) with `adb`, the hub's `/api/v1/health`
and a phone (the `phone` example on the computer, through the emulator's console redirect:
[Phones](#phones)); "panel only" is before the app's foreground service (#25), "service keeps
it" is #25, "now" is this design. VESTA is not the tablet's Home screen unless the row says so,
and the battery exemption was not given.

| Situation | Panel only | Service keeps it | Now |
|---|---|---|---|
| Screen off, on power | answers | answers | answers |
| Screen off, battery, Doze forced (`dumpsys deviceidle force-idle`) | **no answer**, even on loopback | answers | answers, also with no VESTA activity opened since the tablet started; a phone reaches it |
| App in the background | answers while it is the "previous app" (oom 700); first to be killed | answers (oom 50, later 200) | answers |
| `am kill` in the background | process killed; home gone | nothing killed (`am kill` only kills background processes) | nothing killed |
| Task swiped away from Recents (`am stack remove`) | process killed | process kept, window destroyed; the panel opens again with the app | the same |
| Real process death (`kill -9` as the app's user) | home gone until someone opens the app | home gone, unless VESTA is the Home screen; "Your home stopped on this screen" after 15 s | Android starts the service again in a new process **1.1 s** later; it starts the home, which answers, and a phone reaches it ([below](#when-android-kills-it)) |
| The app crashes (`am crash`: its WebView's process crashed and took the app with it) | home gone | as `kill -9` | the home is back **5.7 s** after the crash (Android's 4 s back-off for a second crash in a row); a phone reaches it |
| Tablet restarts | nothing starts | nothing starts, unless VESTA is the Home screen | the service starts the home **3 s** after Android has started (`BOOT_COMPLETED`), with nothing opened; a phone reaches it; the panel opened later attaches to it |
| Tablet restarts, VESTA as the Home screen | — | the panel and the home come back | the panel starts first (before `BOOT_COMPLETED`); its service and then the boot's start find that home running: one hub |
| `kill -9`, VESTA as the Home screen and no other Home screen running | — | the panel and the home come back | Android starts one process for the Home screen and restarts the service in it at once: the service started the home and the panel asked 12 ms later and used it (one hub, one port) |
| The app updated (`adb install -r`), nothing opened | home gone until someone opens the app | as before | Android sends the new version `MY_PACKAGE_REPLACED` and the service starts the home **0.7 s** after the install finished (the old version's process ended with the update), with nothing opened; the foreground start is allowed (`PACKAGE_REPLACED`) |
| "Stop" in Android's "Active apps" | — | everything stops | the whole process ends (`fully stop ... by user request`), home and notice with it; it starts again at the next restart (on purpose, [below](#stop-in-active-apps)), after an update, or when VESTA is opened |
| `am force-stop` | everything stops | everything stops, unless VESTA is the Home screen | everything stops until VESTA is opened, VESTA is the Home screen, or the tablet restarts (on this Android 15 image `BOOT_COMPLETED` still came after a force-stop, and the home started) |
| The home cannot start (a damaged `dashboard.json`), Android restarting the service | — | — | the log says why; the notice says "Your home stopped on this screen. Tap to start it again." and never that it runs; the service stops. With the file fixed, tapping it opened the panel, which started the home in that same process |

## What keeps it running

- **A foreground service** (`HomeService`, type `connectedDevice`: a hub watching and
  controlling devices over the home's network, no time limit). It runs whenever the home does,
  whoever started the home: it starts it itself (after the tablet started, after a restart by
  Android), or finds it running (the panel asks it right after its own home started, while the
  panel is on screen, as Android 12+ requires). It waits for the home in the library
  (`waitUntilStopped`) and stops when the home stops. It keeps the process at foreground
  priority: not frozen, not killed for memory before almost anything else, and with its network
  in Doze.
- **Its notice**: "Starting your home on this screen…" for the moment the library takes to
  answer, then "Your home is running on this screen" / "Tu casa está funcionando en esta
  pantalla", low importance (no sound, in the "Silent" group). It is shown only while the home
  runs; when the home stops, the service stops and the notice goes. If the home cannot start,
  the notice says so instead ("Your home stopped on this screen. Tap to start it again."). Android
  13+ also lists VESTA under "Active apps" in quick settings, where the person can stop it (that
  ends the app's process, home included, until VESTA is opened again or the tablet restarts:
  [below](#stop-in-active-apps)).
- **Locks while it runs**: a partial wake lock (the hub answers the panel and phones and asks
  devices for their state all night; the tablet is on mains power), Wi-Fi's multicast lock
  (devices announce themselves by broadcast or multicast, which Wi-Fi drops with the screen off
  otherwise), and a high-performance Wi-Fi lock, which keeps Wi-Fi out of power save up to
  Android 13 and is a screen-on low-latency lock from Android 14 on.
- **The network in use** (`NetworkWatch`): the service tells the home when it changes, so the
  link to phones looks at its paths again, with or without the panel (the panel tells it instead
  in the rare case Android refused the service while the panel was on screen).
- **The window can go and come back**: when Android destroys the panel's window while the hub
  runs (the task swiped away, "Don't keep activities", the panel moving between the app and the
  Home screen), the shell keeps the process (`RunEvent::ExitRequested` is prevented) and opens
  the window again, signed in with a fresh one-time code, when an activity comes back. Each
  reopened window gets a new label (`main-1`, `main-2`, ...; see `local-session.md`, "The app
  shell").
- **If Android stops the service** while the home runs, the service stops the home (it must not
  run behind a notice that is gone) and, if the panel is open, the app closes.

## What the person is asked (once)

Once the home is set up (right after the first run, which takes the whole screen and is not
interrupted), the panel offers, once per screen, two of Android's own questions, each with one
sentence on why (Settings, "This screen" keeps them afterwards). The service runs from the first
start, first run included; on Android 13+ its notice only shows once notifications are allowed.
Neither answer is needed for the home to start by itself after a restart or a crash (measured
without the battery exemption, [below](#when-android-kills-it)).

- **Notifications** (Android 13+): so the notice can show that the home is running, and that it
  stopped. If the answer is no, the home still runs; the person just doesn't see the notice or
  hear that it stopped. The row then opens the app's notification settings.
- **Battery** ("Let app always run in background?"): stock Android keeps a foreground service
  running in Doze anyway, but some makers' battery savers stop apps that are not exempt. If the
  answer is no, the row opens Android's battery list.

## Opening by itself: VESTA as the tablet's Home screen

"Open VESTA when this tablet starts" (Settings, This screen; off by default, only where Android
has a Home role) makes VESTA the tablet's Home screen. It enables an `<activity-alias>` of the
panel's activity with the `HOME` category, disabled in the manifest, and hands over to Android's
own "Set VESTA as your default home app?" dialog (the system's Home app setting after a "no").
Then:

- After a **power cut** the home starts with the tablet either way (the service, [below](#starting-the-home-from-the-service));
  with this on, Android also starts the Home screen when the tablet has started, so the panel is
  on screen about a second after boot, signed in, attached to that home (or starting it, if it
  comes first).
- **`am force-stop`**: Android restarts the Home screen at once (about a second), and the home
  with it. Without this setting a force-stopped home waits for someone to open VESTA, or for the
  tablet to restart.
- The tablet's **Home button** shows the panel. Other apps stay reachable from Android's
  Settings.
- **Turning it off** disables the alias (written to disk at once, Android 13+:
  `PackageManager.SYNCHRONOUS`; without it a restart soon after could undo the change), and
  Android gives the Home role back to the tablet's previous Home screen and closes the panel
  there. The home keeps running; the panel opens from its icon. (Android 15 refuses to reopen it
  as an app at that moment: "Background activity launch blocked".)
- The setting always reads what is true now (alias enabled **and** Android's Home role held), so
  a change made in Android's settings shows when the panel comes back.

Android opens the Home entry in a new activity of its own while the app's activity may still be
open. The plugin keeps one panel: it closes the older activity and the window moves to the new
one.

## Safe areas and the keyboard

Tauri's activity draws edge to edge: the page fills the screen under the status bar, the
navigation bar (gesture handle, three buttons, or the tablet's taskbar) and any display cutout,
and keeps its controls clear of them with CSS `env(safe-area-inset-*)` and
`viewport-fit=cover`, as on an iPad. Android's WebView fills those values from a display cutout
only, never from the system bars, so on Android they all read 0 and the first run's bottom
buttons sat on the gesture bar.

The panel plugin (`SafeArea.kt`) listens to the window's insets and hands the WebView the system
bars as the safe insets of a display cutout, which is what the WebView reads: the page's own
`env()` padding then comes out right, its backgrounds still reach the edges, and the web code is
the same on every device. The system bars themselves are not passed to the WebView, so one that
reads them itself one day does not count them twice. With the keyboard up (Android no longer
makes room for it when the app draws edge to edge) the WebView gets the space above it, and the
bottom inset drops to what the keyboard leaves of the navigation bar (none). Before Android 10 a
WebView cannot be handed a cutout this way; there the page is laid out inside the bars (and
`env()` reads 0, rightly). The window keeps the screen on from the moment it exists, so "This
screen needs an update" and the first run do not let the tablet sleep while someone reads them.

Measured on the emulator (Pixel Tablet, 2560×1600 px screen, 1280×800 CSS px, 2 px per CSS px);
`env()` as top/right/bottom/left in CSS px, and the lowest button of the first run's welcome
step:

| Navigation | Orientation | `env()` | Page | Lowest button (top–bottom) |
|---|---|---|---|---|
| gesture | landscape | 24 / 0 / 32 / 0 (was 0 / 0 / 0 / 0) | 1280×800 | 688–752, clear of the bar at 768 |
| gesture | portrait | 24 / 0 / 32 / 0 | 800×1280 | 1168–1232, clear of 1248 |
| three buttons (taskbar) | landscape | 24 / 0 / 56 / 0 | 1280×800 | 664–728, clear of 744 |
| three buttons | portrait | 24 / 0 / 56 / 0 | 800×1280 | 1144–1208, clear of 1224 |
| three buttons, keyboard up (name step) | landscape | 24 / 0 / 0 / 0 | 1280×432 | "Next" 352–416, above the keyboard |
| VESTA as the Home screen | three buttons landscape; gesture landscape and portrait; after a restart | same values as above | | |

## When Android recreates the activity

Rotation, the keyboard and the other changes in the activity's `configChanges` reach the running
page. Others (switching between gesture and three-button navigation, the font or display size,
the system's colours) make Android rebuild the activity. The window stays, but wry rebuilds its
WebView on the page it first opened: the one-time sign-in link, spent by then, so the panel
showed "Webpage not available" (`ERR_HTTP_RESPONSE_CODE_FAILURE`) until the app restarted. The
plugin now notices the rebuild (the activity was destroyed for a configuration change and its new
WebView is in place) and the shell loads a fresh sign-in link straight into that WebView. The
window's own navigation would reach the old WebView, which wry keeps until its rebuild is
done. The first run resumes where it was; nothing else is lost but what the page held in memory.
The generated manifest (`gen/android`) cannot list more `configChanges`: it is CLI output, and a
library's manifest cannot override the app's.

## When Android kills it

A real process death (a crash, Android out of memory, or a maker's battery killer) ends the hub
with the process. The service is sticky: Android starts it again in a new process, about a second
later the first time (then 4 s, 16 s, ... while it keeps dying, and back to a second once it has
run for a while), and it starts the home there itself. Measured on the emulator without the
battery exemption: after `kill -9`, the new process 1.1 s later and the home answering 0.3 s after
that; after a crash, 5.7 s (a second crash in a row). Android let the restarted service go to the
foreground each time, whether the service had first been started when the tablet started or by
the panel (after a restart, `dumpsys activity services` still showed the first start's reason,
`BOOT_COMPLETED`). Should a maker's Android refuse it after all, the service shows the "stopped"
notice instead of running a home in a process Android is about to freeze; the battery exemption
the panel asks for is one of Android's reasons to allow it.

- With VESTA as the Home screen and no other Home screen running, Android also starts the panel
  in the same process at once; the two ask for the home within milliseconds of each other and
  get one (measured: the service first, the panel 12 ms later).
- The panel itself does not come back by itself unless VESTA is the Home screen: Android 10+
  forbids starting an activity from the background (seen on Android 15: "Background activity
  launch blocked"). The home and the phones do not need it.
- If the home cannot start in the new process (a damaged file), the service shows "Your home
  stopped on this screen. Tap to start it again." and stops; tapping it opens the panel.

## Starting the home from the service

**The second entry point.** `HomeService` calls the app's library directly: `NativeHome.kt`
loads `libvesta_app_lib.so` (the library Tauri loads for the panel; loading it twice is a no-op)
and declares four native methods; `apps/tauri/src-tauri/src/entry.rs` exports them as
`Java_org_usevesta_panel_NativeHome_*`, and `android_service.rs` does the work in safe Rust.

- **The workspace's one `unsafe` exception.** The workspace denies `unsafe_code`. A native method
  Java can call must be exported under its exact JNI name, `#[unsafe(no_mangle)]`, which Rust
  counts as unsafe code (two such names could clash), and there is no safe way to give Java a
  native method. So `entry.rs` is allowed `unsafe` code, the only module in the workspace that
  is, and it holds nothing but argument conversion and one hand-over: four functions of two to
  six lines, each reading its arguments with the `jni` crate's safe API (a Java string, the data
  folder; the application context) and calling safe code, and one `unsafe` call giving Android's
  context to `ndk-context` ([below](#androids-context-for-a-home-the-service-started)). Tauri's own entry point (`#[tauri::mobile_entry_point]`, which generates
  the symbols Tauri's activity and iOS's launcher look up) moved into the same module: before,
  `lib.rs` allowed `unsafe` code in the whole crate on Android and iOS for it.
- **`jni`** (0.21, no default features) is a direct dependency of the app with `hub` on Android
  only; it is the version Tauri's own Android glue is built with, so nothing new is compiled.
- **Panics never cross into Java**: each call catches them (`android_service.rs`) and answers as
  a failure; one would otherwise end the process, and Android would start the service again into
  the same panic.
- **What the service does**: foreground first with "Starting your home on this screen…" (Android
  wants that within seconds of the start), then `NativeHome.start` on a thread of its own; on
  success the running notice, the locks, the network watch and a thread waiting in
  `waitUntilStopped`; on failure the "stopped" notice and the service stops. When Android stops
  the service while the home runs, it calls `NativeHome.stop` (and the panel, if open, closes).
- **When the tablet has started, and after an update**: `HomeStarter` receives `BOOT_COMPLETED`
  and `MY_PACKAGE_REPLACED` and starts the service (starting a `connectedDevice` foreground
  service from either is allowed, Android 15 included). It is off in the manifest, since the
  phone's build shares the panel plugin and has no home, and the service turns it on
  (`setComponentEnabledSetting`, written at once on Android 13+, kept across restarts and
  updates) the first time a home has run, so a tablet starts the home once it is one. It is not
  exported: only Android sends either broadcast (`MY_PACKAGE_REPLACED` only to the app that was
  updated), and no other app can start it. Android sends `BOOT_COMPLETED` once the person's
  storage is unlocked: at once on a tablet without a screen lock (a wall panel), after the first
  unlock otherwise (the home's folder is encrypted until then). An update ends the old version's
  process, home included; `MY_PACKAGE_REPLACED` goes to the new version once it is installed.
- **Its log**: Rust logs to stderr, which an Android app sends nowhere until Tauri redirects it to
  logcat when the first activity starts. Before that, `NativeLog.kt` does the same with
  `android.system.Os` (`pipe`, `dup2`), only if stderr still goes to `/dev/null`; when Tauri
  redirects it later, its pipe replaces this one, which ends. `adb logcat -s RustStdoutStderr:V`
  shows the home whoever started it.

### Android's context for a home the service started

Some native libraries the link uses read Android through JNI with the process's "Android context"
(`ndk-context`): iroh's DNS reader (the system's DNS servers, from `LinkProperties`) and `netdev`
(extras about network interfaces). Tauri's Android glue (tao) sets that context when the panel's
first activity is created; nothing did when the service started the home first. Then, seen on the
emulator with a debug build given a placeholder relay (`VESTA_RELAYS=https://relay.example.invalid`,
so the away endpoint runs without contacting any real relay): "android context was not
initialized" and "failed to read system DNS configuration". The away endpoint uses the system's
DNS only (`FallbackMode::Never`), so it had no DNS server and could not resolve its relays: use
away from home did not work after a restart or a crash until a panel had opened and the network
changed.

Now `NativeHome.start` also takes the **application** context (never the service itself), and
`entry.rs` hands it, with the process's Java VM, to `ndk-context` before the home starts, as
tao does (it too gives the application context). Both libraries that read it only ask it for
system services (`CONNECTIVITY_SERVICE`, `WIFI_SERVICE`) and network details; nothing in the
build needs an Activity from it (tao's and Tauri's own activity handling go through their own
records, not `ndk-context`; wry, the barcode scanner and VESTA's plugins do not read it).

tao sets the context once per process, but `ndk-context` itself asserts that nobody set it
before, so the service setting it first would end the app as the panel opens. The workspace
therefore builds a **patched copy of `ndk-context` 0.1.1** (`vendor/ndk-context`,
`[patch.crates-io]`, pinned to that exact version): the first context set stays (behind a
`OnceLock`, no data race) and setting it again does nothing, where the original panics. Its code
differs from upstream only in `src/lib.rs`, in lines marked `VESTA:`; the published crate ships
no licence files, so both come from the upstream repository at the same commit, and its README
says where the copy comes from and when it can be deleted.
Cargo only warns when a patch stops applying (say, once Tauri moves to another `ndk-context`),
and the original crate would then end the app as the panel opens after the service: a test
fails then instead (`apps/tauri/src-tauri/tests/patched_ndk_context.rs`: one `ndk-context` in
the lock file, the copy's version, no registry source, no unused patch; and the copy's source
still keeps the first context and asserts nothing, should it ever be refreshed from upstream).
A test calling the copy would need `unsafe` code in a test, so it reads the source instead.

### "Stop" in Active apps

"Stop" next to VESTA in Android's "Active apps" ends the app's whole process, home included. The
home then stays off until VESTA is opened, the app is updated, or the tablet restarts: it is **not
remembered across a restart, on purpose for now**. A wall appliance must not stay off because
someone tapped "Stop" once, so the next restart brings the home back like any other. The owner
can change that default: keeping a stopped home off would mean remembering the stop (which Android
does not tell the app about: the process just ends) and a way to turn the home on again.

## What only Device Owner can do

Without Device Owner, Android now lets VESTA run its home with nothing opened, start it when the
tablet has started and after the process died, and keep it running with the screen off. What it
still cannot do: reopen the panel from the background (unless VESTA is the Home screen), survive
a force-stop as a normal app, or stop the person from stopping it in "Active apps". Device Owner
(v2: provisioning, LockTask, silent updates) adds a locked kiosk and starting from the background.

## Phones

The app runs the home's link to its phones in the same process and from the same folder as the
hub (`apps/tauri/src-tauri/src/hub.rs`, as `vesta-hubd --home` does: `docs/architecture/pairing.md`):
the home's key, its phones, the link's port and the lookup secret in `/data/user/0/org.usevesta.app/`,
QUIC over UDP on every interface, and the home announced on the home network with multicast DNS
(port 5353). It starts and stops with the hub, so the service and its notice cover it too. If it
cannot start (the folder cannot be written, a damaged list of phones), the home runs without it,
the panel says "Phones can't be added from this screen right now" and the log says why.

**What the service's locks do for the link.**

| Traffic | What keeps it working with the screen off | Measured |
|---|---|---|
| Phones connecting and using the home (unicast UDP to the link's port) | The foreground service: the process keeps its network in Doze and is not frozen; the partial wake lock keeps the CPU on to answer | Emulator, forced Doze (deep `IDLE`, screen asleep, on battery): a phone joined before connected again and used the home as a member (`GET /api/v1/home`, `/devices`; `/phones` refused) through the link; process state `FOREGROUND_SERVICE` |
| The home answering "where is it?" (multicast DNS questions from its phones) | The Wi-Fi multicast lock: many Wi-Fi chips drop incoming multicast with the screen off without it | Held for as long as the hub runs (`dumpsys wifi`: `Multicaster{vesta:home}`), the responder's sockets open on 5353; the emulator's network is not Wi-Fi hardware and does not filter multicast, so the effect itself can only be seen on a real tablet |
| Latency of the first packets with the screen off | The high-performance Wi-Fi lock keeps Wi-Fi out of power save up to Android 13 | From Android 14 it only applies with the screen on: a phone's first request may wait for Wi-Fi to wake (a beacon interval, typically a few hundred milliseconds). Not measured |

Nothing else was needed in the manifest: `INTERNET` (Tauri's template) and
`CHANGE_WIFI_MULTICAST_STATE` (already the service's) are all the link uses. iroh reads the
tablet's addresses itself; on the emulator the code carried both of its home-network addresses
(`10.0.2.15`, `10.0.2.16`) on the link's port.

**Reaching the emulator's link from the computer.** The emulator's network is behind its own
NAT, so the code's addresses cannot be dialled from the computer. Its console can forward a UDP
port, and the phone on a computer can then join through it (the pairing rule holds: the emulator
sees the computer as `10.0.2.2`, an address of the home network):

```sh
adb emu redir add udp:47734:<the link's port>   # in link.json: adb shell run-as org.usevesta.app cat link.json
# read the code from a screenshot (adb exec-out screencap -p > code.png), point the link at the
# forwarded port, and join with the phone example; then: adb emu redir del udp:47734
```

Rewriting the link's address takes a few lines with `vesta_link::PairingPayload`
(`from_link`, `addrs`, `to_link`); there is no committed tool for it. Taking the emulator off the
network to see the "no network" state does not work without root (airplane mode leaves its
`eth0` up); a unit test covers it (`vesta-link`, `host.rs`).
